//! Git ref import onto `git/<remote>/<ref>` tracking branches with F09 merges
//! (F25 Phase 3, roadmap item 460).
//!
//! Imports a canonical tree ([`crate::git::profile`]) from a Git commit or ref into a
//! Sparkles tracking branch named `git/<remote>/<ref>` as a net-change commit, without
//! touching the Git repository's working tree or index. Optionally merges the tracking
//! branch into a target Sparkles branch using [F09](crate::branch) with a fast-forward or
//! three-way merge policy.
//!
//! Tracking branches have an empty Git base even on populated clones and
//! restores. Imports validate the listing first, then compare individual
//! graphs and their connected blank-node partitions against a pinned head.

use crate::Dataset;
use crate::branch::{
    BranchOptions, ConflictScope, MAIN, MergeOptions, MergeOutcome, Take,
    valid_name as valid_branch_name,
};
use crate::git::profile::{self, ReadOptions, validate_relative_path};
use crate::git::{GitError, GitResult};
use crate::guard::{Precondition, WriteOptions};
use crate::history::At;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
#[cfg(test)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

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
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_SSH_COMMAND",
    "GIT_PROXY_COMMAND",
    "GIT_EXEC_PATH",
];

/// Default deadline of one `git` subprocess of an import.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Default largest number of entries under `.sparkles-git/` and `graphs/` of an imported tree.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 100_000;
/// Default time between two preparation calls of an import's hook.
pub const DEFAULT_RENEW_EVERY: Duration = Duration::from_secs(60);
/// The most bytes of a `git` subprocess's standard error that an import keeps.
const MAX_STDERR_BYTES: usize = 64 << 10;
/// The most bytes of commit metadata an import reads.
const MAX_META_BYTES: usize = 64 << 10;
/// The longest tree path an import reads, in bytes.
const MAX_TREE_PATH_BYTES: usize = 4096;
/// The private ref namespace that fetches write to (one ref per attempt).
const FETCH_REF_PREFIX: &str = "refs/sparkles/fetch/";

/// Merge policy applied to the target Sparkles branch after updating `git/<remote>/<ref>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitMergePolicy {
    /// Update `git/<remote>/<ref>` only and leave the target branch alone.
    #[default]
    None,
    /// Merge `git/<remote>/<ref>` into `target_branch` only when the target has no change
    /// of its own since the merge base. Fails with [`GitError::NotFastForward`] otherwise.
    FastForward,
    /// Perform an F09 three-way merge from `git/<remote>/<ref>` into `target_branch`.
    Merge,
}

impl GitMergePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            GitMergePolicy::None => "none",
            GitMergePolicy::FastForward => "fast-forward",
            GitMergePolicy::Merge => "merge",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(GitMergePolicy::None),
            "fast-forward" | "fast_forward" | "ff" | "ff-only" => Some(GitMergePolicy::FastForward),
            "merge" => Some(GitMergePolicy::Merge),
            _ => None,
        }
    }
}

/// The dataset change an import is about to make, passed to [`GitEffectHook`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitImportStage {
    /// Between the git phases of an import (after the fetch and after the tree is read),
    /// and from a second thread whenever [`GitImportOptions::renew_every`] has passed
    /// since the last call while the import probes the repository, fetches, extracts and
    /// reads the tree, before anything in the dataset changes. A failure of a call from
    /// that thread stops the running git command, and the import returns the failure.
    Prepare,
    /// The creation of a new tracking branch.
    TrackingBranch,
    /// The net-change commit and prefix updates of the tracking branch.
    TrackingCommit,
    /// The F09 merge into the target branch.
    Merge,
    /// Right before the tracking commit or the merge publishes, inside its commit and
    /// under the writer of the branch it changes, which may be `main`, and right before
    /// each prefix operation of the tracking branch. A check at this stage must only
    /// read: a write to the same dataset there would wait for itself.
    Publish,
}

/// A check run right before each dataset change of an import and while it prepares. An
/// error aborts the import before that change. Calls never overlap, but a
/// [`GitImportStage::Prepare`] call can come from a thread other than the import's. A durable job uses it to renew its lease
/// and, at [`GitImportStage::Publish`], to check without writing that the lease is live.
#[derive(Clone)]
pub struct GitEffectHook(pub Arc<dyn Fn(GitImportStage) -> GitResult<()> + Send + Sync>);

impl std::fmt::Debug for GitEffectHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitEffectHook")
    }
}

/// Options for [`import_git_ref`] and [`Dataset::import_git_ref`].
#[derive(Clone, Debug)]
pub struct GitImportOptions {
    /// Logical remote name used in `git/<remote>/<ref>` (default: `"origin"`).
    pub remote: String,
    /// Git ref or 40-hex commit SHA to import. A short name such as `main` means
    /// `refs/heads/main`, and only `refs/heads/…` and `refs/tags/…` full refs are read.
    pub git_ref: String,
    /// Optional override for the ref that names `git/<remote>/<ref>`, given like `git_ref`.
    pub tracking_ref_name: Option<String>,
    /// Optional Git remote name or URL to fetch `git_ref` from before resolving it. The
    /// fetch writes a private ref for this import only.
    pub fetch_remote: Option<String>,
    /// Target Sparkles branch for the F09 merge (default: `Some("main")`). A new tracking
    /// branch starts with an empty Git base, even on a restored dataset.
    pub target_branch: Option<String>,
    /// Merge policy after updating the tracking branch (default: [`GitMergePolicy::None`]).
    pub merge_policy: GitMergePolicy,
    /// Conflict granularity for [`GitMergePolicy::Merge`] (default: [`ConflictScope::Cell`]).
    pub conflict_scope: ConflictScope,
    /// Automatic conflict resolution rule for [`GitMergePolicy::Merge`] (`None`: fail on conflicts).
    pub on_conflict: Option<Take>,
    /// Strict canonical tree reader options (format version, checksums, size and quad limits).
    pub read_options: ReadOptions,
    /// Largest number of entries under `.sparkles-git/` and `graphs/`.
    pub max_tree_entries: usize,
    /// Deadline of each `git` subprocess.
    pub git_timeout: Duration,
    /// Require `fetch_remote` to name a remote configured in the repository, so that it
    /// cannot be read as a path or URL (default false; the server sets it).
    pub require_configured_remote: bool,
    /// Run right before each dataset change.
    pub before_effect: Option<GitEffectHook>,
    /// Order the hook's live job lease check and each local publication
    /// against revocation and takeover in the main dataset's ledger.
    pub fence_job_lease: bool,
    /// The longest time between two calls of `before_effect` while the import probes the
    /// repository, fetches, extracts and reads the tree (default 60 s). Past it a
    /// [`GitImportStage::Prepare`] call is made from a second thread.
    pub renew_every: Duration,
    /// Optional commit author override (default: derived from the Git commit author).
    pub author: Option<String>,
    /// Optional commit message override (default: derived from the Git commit subject).
    pub message: Option<String>,
}

impl Default for GitImportOptions {
    fn default() -> Self {
        Self {
            remote: "origin".to_string(),
            git_ref: MAIN.to_string(),
            tracking_ref_name: None,
            fetch_remote: None,
            target_branch: Some(MAIN.to_string()),
            merge_policy: GitMergePolicy::None,
            conflict_scope: ConflictScope::Cell,
            on_conflict: None,
            read_options: ReadOptions::default(),
            max_tree_entries: DEFAULT_MAX_TREE_ENTRIES,
            git_timeout: DEFAULT_GIT_TIMEOUT,
            require_configured_remote: false,
            before_effect: None,
            fence_job_lease: false,
            renew_every: DEFAULT_RENEW_EVERY,
            author: None,
            message: None,
        }
    }
}

/// Summary of the F09 merge step performed after updating `git/<remote>/<ref>`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitImportMergeSummary {
    pub target_branch: String,
    pub merged: bool,
    pub up_to_date: bool,
    pub fast_forward: bool,
    pub target_head_seq: u64,
    pub inserted: u64,
    pub deleted: u64,
    pub conflicts_found: u64,
    pub conflicts_resolved: u64,
}

/// Report returned by [`import_git_ref`] and [`Dataset::import_git_ref`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitImportReport {
    pub remote: String,
    pub git_ref: String,
    pub git_sha: String,
    pub tracking_branch: String,
    pub tracking_branch_id: Uuid,
    pub branch_created: bool,
    pub already_imported: bool,
    pub tracking_head_seq: u64,
    pub quads_inserted: u64,
    pub quads_deleted: u64,
    pub prefixes_updated: usize,
    pub merge_policy: GitMergePolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<GitImportMergeSummary>,
}

/// Metadata extracted from a Git commit object.
#[derive(Clone, Debug)]
struct GitCommitMeta {
    sha: String,
    author_name: String,
    author_email: String,
    subject: String,
}

fn is_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The full ref `git_ref` names: `refs/heads/<name>` for a short name, the ref itself for
/// `refs/heads/…` and `refs/tags/…`, and the SHA itself for a 40-hex commit. Other ref
/// namespaces are refused.
pub fn canonical_git_ref(git_ref: &str) -> GitResult<String> {
    validate_git_ref(git_ref)?;
    if is_commit_sha(git_ref) {
        return Ok(git_ref.to_ascii_lowercase());
    }
    let full = if git_ref.starts_with("refs/") {
        git_ref.to_string()
    } else {
        format!("refs/heads/{git_ref}")
    };
    let rest = full
        .strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/tags/"))
        .ok_or_else(|| {
            GitError::InvalidConfig(format!(
                "git ref {git_ref:?} is outside refs/heads/ and refs/tags/"
            ))
        })?;
    if rest.is_empty() || rest.starts_with('/') || rest.ends_with('/') || rest.contains("//") {
        return Err(GitError::InvalidConfig(format!(
            "git ref {git_ref:?} has an empty segment"
        )));
    }
    Ok(full)
}

/// Normalize a Git ref and remote name into the tracking branch name `git/<remote>/<ref>`.
/// Distinct refs map to distinct names. `refs/heads/<name>` maps to `<name>`, or to
/// `heads/<name>` when its first segment is `heads`, `tags` or `commits`.
/// `refs/tags/<name>` maps to `tags/<name>`, and a commit SHA to `commits/<sha>`.
pub fn tracking_branch_name(remote: &str, git_ref: &str) -> GitResult<String> {
    if !sparkles_core::history::valid_name(remote) {
        return Err(GitError::InvalidConfig(format!(
            "invalid remote name {remote:?}: expected [A-Za-z0-9][A-Za-z0-9._-]{{0,63}}"
        )));
    }
    let full = canonical_git_ref(git_ref)?;
    let suffix = if is_commit_sha(&full) {
        format!("commits/{full}")
    } else if let Some(tag) = full.strip_prefix("refs/tags/") {
        format!("tags/{tag}")
    } else {
        let head = full.strip_prefix("refs/heads/").expect("canonical ref");
        let first = head.split('/').next().unwrap_or("");
        if matches!(first, "heads" | "tags" | "commits") {
            format!("heads/{head}")
        } else {
            head.to_string()
        }
    };
    let branch = format!("git/{remote}/{suffix}");
    if !valid_branch_name(&branch) {
        return Err(GitError::InvalidConfig(format!(
            "tracking branch name {branch:?} is not a valid Sparkles branch name (segments of [A-Za-z0-9][A-Za-z0-9._-]*, at most {} bytes)",
            sparkles_core::branch::MAX_GIT_TRACKING_BRANCH_BYTES
        )));
    }
    Ok(branch)
}

/// Validate a raw Git ref or commit SHA before passing it to `git`.
pub fn validate_git_ref(git_ref: &str) -> GitResult<()> {
    if git_ref.is_empty() || git_ref.len() > 256 {
        return Err(GitError::InvalidConfig(
            "git ref must be between 1 and 256 bytes".into(),
        ));
    }
    if git_ref.starts_with('-') {
        return Err(GitError::InvalidConfig(format!(
            "git ref {git_ref:?} must not start with '-'"
        )));
    }
    if git_ref.bytes().any(|b| {
        b < 0x20
            || b == 0x7f
            || b == b' '
            || b == b'~'
            || b == b'^'
            || b == b':'
            || b == b'?'
            || b == b'*'
            || b == b'['
            || b == b'\\'
    }) {
        return Err(GitError::InvalidConfig(format!(
            "git ref {git_ref:?} contains forbidden characters"
        )));
    }
    if git_ref.contains("..") || git_ref.contains("@{") || git_ref.ends_with(".lock") {
        return Err(GitError::InvalidConfig(format!(
            "git ref {git_ref:?} contains forbidden ref syntax"
        )));
    }
    Ok(())
}

type ImportLocks = Mutex<HashMap<(Uuid, String), Arc<Mutex<()>>>>;

/// The locks that serialize imports of one tracking branch within this process.
static IMPORT_LOCKS: LazyLock<ImportLocks> = LazyLock::new(Default::default);

fn import_lock(dataset_id: Uuid, branch: &str) -> Arc<Mutex<()>> {
    let mut locks = IMPORT_LOCKS.lock();
    locks.retain(|_, l| Arc::strong_count(l) > 1);
    locks
        .entry((dataset_id, branch.to_string()))
        .or_default()
        .clone()
}

/// Stored quad IDs are valid only for the vocabulary of the compared
/// generation. Compaction can replace it without advancing the commit.
fn compared_head(snap: &crate::store::Snapshot) -> Precondition {
    let generation = Arc::clone(&snap.generation);
    let seq = snap.commit;
    Precondition::new(move |head| {
        if head.commit == seq && Arc::ptr_eq(&head.generation, &generation) {
            Ok(())
        } else {
            Err(crate::Error::PreconditionFailed(format!(
                "the tracking head moved or was compacted since commit {seq}"
            )))
        }
    })
}

/// Import a Git ref from `repo_dir` onto `git/<remote>/<ref>` as a net-change commit,
/// and optionally merge it into `options.target_branch` via F09.
pub fn import_git_ref(
    dataset: &Dataset,
    repo_dir: &Path,
    options: &GitImportOptions,
) -> GitResult<GitImportReport> {
    if dataset.store().branch_name() != MAIN {
        return Err(GitError::InvalidConfig(
            "import_git_ref must be invoked on the dataset's main handle".into(),
        ));
    }
    let full_ref = canonical_git_ref(&options.git_ref)?;
    let tracking_ref = options
        .tracking_ref_name
        .as_deref()
        .unwrap_or(&options.git_ref);
    let tracking_branch = tracking_branch_name(&options.remote, tracking_ref)?;

    let target_branch = options.target_branch.as_deref().unwrap_or(MAIN);
    if target_branch != MAIN && !valid_branch_name(target_branch) {
        return Err(GitError::InvalidConfig(format!(
            "invalid target branch {target_branch:?}"
        )));
    }
    if target_branch == tracking_branch {
        return Err(GitError::InvalidConfig(
            "target_branch cannot equal the tracking branch".into(),
        ));
    }

    let repo = GitRepo::unverified(repo_dir, options.git_timeout)?;
    let lease = Lease::new(options);

    // The repository probes, the fetch, the extraction and the tree read run under the
    // lease's ticker, which calls the hook whenever `renew_every` passes without a call.
    let (meta, tree) = lease.during(&repo.stop, || {
        repo.verify_top_level(repo_dir)?;
        // Fetch into a private ref of this import, so concurrent fetches into the same
        // repository cannot hand one import another's commit.
        let mut fetched: Option<FetchRef<'_>> = None;
        let resolve_ref = if let Some(fetch_from) = options.fetch_remote.as_deref() {
            let private = format!("{FETCH_REF_PREFIX}{}", Uuid::new_v4().simple());
            // the guard comes first, so a fetch stopped after it wrote the ref leaves none
            fetched = Some(FetchRef {
                repo: &repo,
                name: private.clone(),
            });
            fetch_ref(&repo, fetch_from, &full_ref, &private, options)?;
            private
        } else {
            full_ref.clone()
        };
        let meta = resolve_commit_meta(&repo, &resolve_ref)?;
        drop(fetched);
        lease.call(GitImportStage::Prepare)?;

        let tree = list_tree(&repo, &meta.sha, options)?;
        Ok((meta, tree))
    })?;
    lease.call(GitImportStage::Prepare)?;

    let lock = import_lock(dataset.store().dataset_id(), &tracking_branch);
    let _held = lock.lock();

    let mut initial = None;
    let (tracking_info, branch_created) = match dataset.branch_info(&tracking_branch) {
        Ok(info) => (info, false),
        Err(crate::Error::Branch(ref b)) if b.code == "no-such-branch" => {
            // Validate every blob before creating a branch. Reuse the
            // resulting inserts once its empty base is established.
            initial = Some(lease.during(&repo.stop, || {
                tree.compare(&repo, &Dataset::memory().snapshot(), &options.read_options)
            })?);
            // Prefer the empty genesis when retained. A populated or
            // unavailable genesis needs a private empty commit on the fork.
            let at = match dataset.store().branch_snapshot_at(
                target_branch,
                &At::Commit(0),
                &Default::default(),
            ) {
                Ok((snap, _)) if snap.is_empty() => At::Commit(0),
                Ok(_) | Err(crate::Error::HistoryGone(_)) => At::Head,
                Err(e) => return Err(GitError::Store(e)),
            };
            hook(options, GitImportStage::TrackingBranch)?;
            let _effect = effect_gate(dataset, options);
            if _effect.is_some() {
                hook(options, GitImportStage::Publish)?;
            }
            let info = dataset
                .create_git_tracking_branch(
                    &tracking_branch,
                    &BranchOptions {
                        from: target_branch.to_string(),
                        at,
                        note: Some(format!(
                            "Git tracking branch for {} {full_ref}",
                            options.remote
                        )),
                        ..BranchOptions::default()
                    },
                )
                .map_err(|e| match e {
                    crate::Error::Branch(_) => GitError::Store(e),
                    other => GitError::HistoryUnavailable(format!(
                        "the fork of {target_branch} cannot be read to start {tracking_branch}: {other}"
                    )),
                })?;
            (info, true)
        }
        Err(e) => return Err(GitError::Store(e)),
    };

    let tracking_ds = dataset.branch_with_id(&tracking_branch, tracking_info.id)?;
    // A stop immediately after branch creation is recoverable. Only clear
    // inherited quads, never an independent tracking write.
    if let Some(from) = &tracking_info.from {
        for attempt in 0..3 {
            let inherited = tracking_ds.snapshot();
            if inherited.commit != from.seq || inherited.is_empty() {
                break;
            }
            hook(options, GitImportStage::TrackingCommit)?;
            let refusal = PublishCheck::new(options);
            let opts = WriteOptions {
                before_publish: refusal.hook(),
                precondition: Some(compared_head(&inherited)),
                message: Some("Initialize empty Git tracking base".into()),
                ..Default::default()
            };
            let _effect = effect_gate(dataset, options);
            let result = tracking_ds.transaction_receipt_with(opts, |tx| {
                inherited.for_each_quad(|q| tx.remove_ids(*q).map(|_| ()))
            });
            refusal.take()?;
            match result {
                Ok(_) => break,
                Err(crate::Error::PreconditionFailed(_)) if attempt < 2 => continue,
                Err(e) => return Err(GitError::Store(e)),
            }
        }
    }
    let author = Some(
        options
            .author
            .clone()
            .unwrap_or_else(|| {
                let raw = if meta.author_email.is_empty() {
                    meta.author_name.clone()
                } else {
                    format!("{} <{}>", meta.author_name, meta.author_email)
                };
                single_line(&raw)
            })
            .into(),
    );
    let message = Some(
        options
            .message
            .clone()
            .unwrap_or_else(|| {
                let subj = if meta.subject.is_empty() {
                    format!("Import {}/{}", options.remote, full_ref)
                } else {
                    single_line(&meta.subject)
                };
                let short_sha = &meta.sha[..12];
                format!(
                    "{subj} [git-remote={} git-ref={full_ref} git-commit={short_sha}]",
                    options.remote
                )
            })
            .into(),
    );
    let write_opts = WriteOptions {
        author,
        message,
        ..WriteOptions::default()
    };

    // Bind the net change to the tracking head it was computed from. A write to the
    // tracking branch in between makes the commit fail its precondition, and the
    // import computes the change again.
    let mut outcome = None;
    for _attempt in 0..3 {
        let snap = tracking_ds.snapshot();
        let head = snap.commit;
        let change = match initial.take() {
            Some(change) if snap.is_empty() => change,
            _ => lease.during(&repo.stop, || {
                tree.compare(&repo, &snap, &options.read_options)
            })?,
        };
        let NetChange {
            to_delete,
            to_insert,
            mut verified,
        } = change;
        if to_delete.is_empty() && to_insert.is_empty() {
            verified.remember(&snap);
            outcome = Some((true, head, 0, 0));
            break;
        }
        let generation = Arc::downgrade(&snap.generation);
        let compared = compared_head(&snap);
        drop(snap);
        hook(options, GitImportStage::TrackingCommit)?;
        let mut opts = write_opts.clone();
        let refusal = PublishCheck::new(options);
        opts.before_publish = refusal.hook();
        opts.precondition = Some(compared);
        let (del, ins) = (to_delete.len() as u64, to_insert.len() as u64);
        let _effect = effect_gate(dataset, options);
        match tracking_ds.transaction_receipt_with(opts, |tx| {
            for q in &to_delete {
                tx.remove_ids(*q)?;
            }
            for q in &to_insert {
                tx.insert(q.as_ref())?;
            }
            verified.inserted(&tx.labels);
            Ok(())
        }) {
            Ok((_, receipt)) => {
                let current = tracking_ds.snapshot();
                if current.commit == receipt.commit.seq
                    && generation.ptr_eq(&Arc::downgrade(&current.generation))
                {
                    verified.remember(&current);
                }
                outcome = Some((false, receipt.commit.seq, ins, del));
                break;
            }
            Err(e) => {
                refusal.take()?;
                match e {
                    crate::Error::PreconditionFailed(_) => continue,
                    e => return Err(GitError::Store(e)),
                }
            }
        }
    }
    let Some((same_quads, tracking_head_seq, quads_inserted, quads_deleted)) = outcome else {
        return Err(GitError::Store(crate::Error::Conflict(format!(
            "{tracking_branch} kept changing during the import; try again"
        ))));
    };

    // Prefixes are replaced, not merged: removals and rebinds reach the tracking branch.
    // They are written after the quads, and a repeat import finishes an interrupted update.
    // Each prefix operation publishes on its own, so each is preceded by a `Publish`
    // check, and a stop between two of them leaves the rest for the next import.
    let current_prefixes = tracking_ds.prefixes();
    let same_prefixes = current_prefixes == tree.manifest.prefixes;
    let mut prefixes_updated = 0usize;
    if !same_prefixes {
        if same_quads {
            hook(options, GitImportStage::TrackingCommit)?;
        }
        prefixes_updated = replace_prefixes(
            &tracking_ds,
            &current_prefixes,
            &tree.manifest.prefixes,
            || {
                let effect = effect_gate(dataset, options);
                hook(options, GitImportStage::Publish)?;
                Ok(effect)
            },
        )?;
    }
    let already_imported = same_quads && same_prefixes;

    let merge_summary = match options.merge_policy {
        GitMergePolicy::None => None,
        policy => Some(merge_tracking(
            dataset,
            &MergeStep {
                tracking: &tracking_branch,
                target: target_branch,
                // the head this import read or wrote, so a later write is not merged
                source_seq: tracking_head_seq,
                policy,
                sha: &meta.sha,
            },
            options,
        )?),
    };

    Ok(GitImportReport {
        remote: options.remote.clone(),
        git_ref: full_ref,
        git_sha: meta.sha,
        tracking_branch,
        tracking_branch_id: tracking_info.id,
        branch_created,
        already_imported,
        tracking_head_seq,
        quads_inserted,
        quads_deleted,
        prefixes_updated,
        merge_policy: options.merge_policy,
        merge: merge_summary,
    })
}

// Lock before any branch or main writer. The last Publish check remains
// inside the commit, so time spent waiting or preparing cannot revive a
// lease. Once that check succeeds the effect precedes any later takeover.
// No repository work or network call runs under this gate.
fn effect_gate<'a>(
    dataset: &'a Dataset,
    options: &GitImportOptions,
) -> Option<parking_lot::RwLockWriteGuard<'a, ()>> {
    options
        .fence_job_lease
        .then(|| dataset.state().jobs.effect_gate.write())
}

fn hook(options: &GitImportOptions, stage: GitImportStage) -> GitResult<()> {
    match &options.before_effect {
        Some(h) => (h.0)(stage),
        None => Ok(()),
    }
}

/// The hook calls of an import's preparation. Calls are serialized, and `during` runs a
/// ticker that calls [`GitImportStage::Prepare`] once
/// `renew_every` has passed since the last call.
struct Lease<'a> {
    options: &'a GitImportOptions,
    /// When the hook last ran, held across each call so that calls never overlap.
    last: Mutex<Instant>,
}

impl<'a> Lease<'a> {
    fn new(options: &'a GitImportOptions) -> Lease<'a> {
        Lease {
            options,
            last: Mutex::new(Instant::now()),
        }
    }

    fn call(&self, stage: GitImportStage) -> GitResult<()> {
        let mut last = self.last.lock();
        hook(self.options, stage)?;
        *last = Instant::now();
        Ok(())
    }

    fn renew_if_due(&self) -> GitResult<()> {
        let mut last = self.last.lock();
        if last.elapsed() < self.options.renew_every {
            return Ok(());
        }
        hook(self.options, GitImportStage::Prepare)?;
        *last = Instant::now();
        Ok(())
    }

    /// Run `f` while a second thread renews the lease. A failed renewal sets `stop`,
    /// which stops the running git command, and is returned in place of `f`'s result.
    /// Work between git commands, such as reading the extracted tree, runs to its end
    /// first.
    fn during<T>(&self, stop: &AtomicBool, f: impl FnOnce() -> GitResult<T>) -> GitResult<T> {
        if self.options.before_effect.is_none() {
            return f();
        }
        let tick = (self.options.renew_every / 4)
            .clamp(Duration::from_millis(1), Duration::from_millis(50));
        /// Stops the ticker when `f` returns or unwinds, so the scope can join it.
        struct Stop<'s>(&'s AtomicBool, std::thread::Thread);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                self.1.unpark();
            }
        }
        let done = AtomicBool::new(false);
        let failed: Mutex<Option<GitError>> = Mutex::new(None);
        let result = std::thread::scope(|s| {
            let ticker = s.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    std::thread::park_timeout(tick);
                    if done.load(Ordering::Acquire) {
                        return;
                    }
                    if let Err(e) = self.renew_if_due() {
                        *failed.lock() = Some(e);
                        stop.store(true, Ordering::Release);
                        return;
                    }
                }
            });
            let _stop = Stop(&done, ticker.thread().clone());
            f()
        });
        match failed.into_inner() {
            Some(e) => Err(e),
            None => result,
        }
    }
}

fn single_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replace the prefixes `current` of `ds` with `target`, calling `check` before each
/// operation, since each one publishes on its own. A rebind is two operations.
fn replace_prefixes<G>(
    ds: &Dataset,
    current: &BTreeMap<String, String>,
    target: &BTreeMap<String, String>,
    check: impl Fn() -> GitResult<G>,
) -> GitResult<usize> {
    let mut changed = 0usize;
    for k in current.keys() {
        if !target.contains_key(k) {
            let _effect = check()?;
            if ds.remove_prefix(k)? {
                changed += 1;
            }
        }
    }
    for (k, v) in target {
        match current.get(k) {
            Some(old) if old == v => {}
            Some(_) => {
                // adding keeps an existing binding, so a rebind removes it first
                let _effect = check()?;
                ds.remove_prefix(k)?;
                drop(_effect);
                let _effect = check()?;
                ds.set_prefix(k, v)?;
                changed += 1;
            }
            None => {
                let _effect = check()?;
                ds.set_prefix(k, v)?;
                changed += 1;
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
type RemoteSeam = Option<Box<dyn FnOnce(&Path)>>;

#[cfg(test)]
thread_local! {
    static CANONICALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static GRAPH_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// A test seam that runs between the lookup of a configured remote and its fetch.
    static REMOTE_LOOKED_UP: std::cell::RefCell<RemoteSeam> =
        const { std::cell::RefCell::new(None) };
    /// Optional replacement `git` executable path used by tests to simulate slow probes.
    static TEST_GIT_PROGRAM: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn git_command() -> Command {
    #[cfg(test)]
    if let Some(program) = TEST_GIT_PROGRAM.with(|p| p.borrow().clone()) {
        return Command::new(program);
    }
    Command::new("git")
}

/// The branches, commit and policy of one [`merge_tracking`].
struct MergeStep<'a> {
    tracking: &'a str,
    target: &'a str,
    source_seq: u64,
    policy: GitMergePolicy,
    sha: &'a str,
}

/// Merge the tracking branch at commit `source_seq` into `target`.
///
/// F09 records a fast-forward as a merge commit on the target, so the next import's
/// merge base is the previous tracking head while the target's head is that merge
/// commit, and F09 refuses an `ff_only` merge. Under [`GitMergePolicy::FastForward`] the
/// merge therefore runs with [`MergeOptions::require_unchanged_target`]: F09 checks,
/// under the target's writer and by stored quad identity, that the target holds the
/// merge base's quads, and then runs the three-way merge, which equals the tracking
/// branch.
fn merge_tracking(
    dataset: &Dataset,
    step: &MergeStep<'_>,
    options: &GitImportOptions,
) -> GitResult<GitImportMergeSummary> {
    let MergeStep {
        tracking,
        target,
        source_seq,
        policy,
        sha,
    } = *step;
    let mut merge_opts = MergeOptions {
        require_unchanged_target: policy == GitMergePolicy::FastForward,
        scope: options.conflict_scope,
        on_conflict: options.on_conflict.clone(),
        expect_source: Some(source_seq),
        ..MergeOptions::default()
    };
    merge_opts.write.message =
        Some(format!("Merge {tracking} ({}) into {target}", &sha[..12]).into());
    let refusal = PublishCheck::new(options);
    merge_opts.write.before_publish = refusal.hook();
    hook(options, GitImportStage::Merge)?;
    let _effect = effect_gate(dataset, options);
    let outcome = match dataset.merge(tracking, target, &merge_opts) {
        Ok(outcome) => outcome,
        Err(e) => {
            refusal.take()?;
            return Err(match e {
                crate::Error::Branch(ref b) if b.code == "not-fast-forward" => {
                    GitError::NotFastForward(b.message.clone())
                }
                // a head that kept moving is a transient failure that a retry settles
                crate::Error::Branch(ref b) if b.code == "head-moved" => {
                    GitError::Store(crate::Error::Conflict(format!(
                        "the merge of {tracking} into {target} lost a race: {}",
                        b.message
                    )))
                }
                e => GitError::Store(e),
            });
        }
    };
    match outcome {
        MergeOutcome::UpToDate(r) => Ok(GitImportMergeSummary {
            target_branch: target.to_string(),
            merged: false,
            up_to_date: true,
            fast_forward: r.fast_forward,
            target_head_seq: r.target.seq,
            inserted: 0,
            deleted: 0,
            conflicts_found: 0,
            conflicts_resolved: 0,
        }),
        MergeOutcome::Merged(r) => Ok(GitImportMergeSummary {
            target_branch: target.to_string(),
            merged: true,
            up_to_date: false,
            fast_forward: r.fast_forward || policy == GitMergePolicy::FastForward,
            target_head_seq: r
                .commit
                .as_ref()
                .map(|c| c.commit.seq)
                .unwrap_or(r.target.seq),
            inserted: r.inserted,
            deleted: r.deleted,
            conflicts_found: r.conflicts_found,
            conflicts_resolved: r.conflicts_resolved,
        }),
        MergeOutcome::Conflicts(report) => Err(GitError::MergeConflict(report)),
    }
}

/// The [`GitImportStage::Publish`] check of one dataset write, run right before the write
/// publishes. A refusal abandons the write and is kept, so that the import answers with
/// it rather than with the store's error.
struct PublishCheck {
    hook: Option<GitEffectHook>,
    refused: Arc<Mutex<Option<GitError>>>,
}

impl PublishCheck {
    fn new(options: &GitImportOptions) -> PublishCheck {
        PublishCheck {
            hook: options.before_effect.clone(),
            refused: Arc::default(),
        }
    }

    fn hook(&self) -> Option<crate::guard::PublishHook> {
        let hook = self.hook.clone()?;
        let refused = Arc::clone(&self.refused);
        Some(crate::guard::PublishHook::new(move || {
            (hook.0)(GitImportStage::Publish).map_err(|e| {
                let reason = e.to_string();
                *refused.lock() = Some(e);
                crate::Error::PreconditionFailed(format!("the import was stopped: {reason}"))
            })
        }))
    }

    /// The refusal of the last write, if the check refused it.
    fn take(&self) -> GitResult<()> {
        match self.refused.lock().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn validate_fetch_remote(remote: &str) -> GitResult<()> {
    validate_fetch_remote_bytes(remote.as_bytes(), Some(remote))
}

fn validate_fetch_remote_bytes(remote: &[u8], display: Option<&str>) -> GitResult<()> {
    if remote.is_empty() || remote.len() > 2048 {
        return Err(GitError::InvalidConfig(
            "fetch_remote must be between 1 and 2048 bytes".into(),
        ));
    }
    if remote.starts_with(b"-") || remote.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(GitError::InvalidConfig(match display {
            Some(s) => format!("fetch_remote {s:?} contains forbidden syntax"),
            None => "fetch_remote contains forbidden syntax".into(),
        }));
    }
    let lower: Vec<u8> = remote.iter().map(u8::to_ascii_lowercase).collect();
    if lower.starts_with(b"ext::") || lower.windows(7).any(|w| w == b"::ext::") {
        return Err(GitError::InvalidConfig(
            "git ext:: transport is forbidden".into(),
        ));
    }
    Ok(())
}

/// A repository that is its own top level (or a bare repository), with the deadline of
/// each `git` subprocess.
struct GitRepo {
    dir: PathBuf,
    ceiling: Option<PathBuf>,
    timeout: Duration,
    /// Set when the import is stopped. It kills the running command and refuses the next.
    stop: AtomicBool,
}

impl GitRepo {
    /// Canonicalize `repo_dir` without running `git` probes yet, so [`Self::verify_top_level`]
    /// can run inside a lease renewal scope.
    fn unverified(repo_dir: &Path, timeout: Duration) -> GitResult<GitRepo> {
        let dir = fs::canonicalize(repo_dir).map_err(|e| {
            GitError::InvalidConfig(format!(
                "git repository {} cannot be opened: {e}",
                repo_dir.display()
            ))
        })?;
        Ok(GitRepo {
            ceiling: dir.parent().map(Path::to_path_buf),
            dir,
            timeout,
            stop: AtomicBool::new(false),
        })
    }

    /// Verify that `self.dir` is its own top-level (or bare) Git repository, refusing a
    /// directory that is only inside an enclosing repository.
    fn verify_top_level(&self, repo_dir: &Path) -> GitResult<()> {
        let not_repo = || {
            GitError::InvalidConfig(format!(
                "{} is not the top level of a git repository",
                repo_dir.display()
            ))
        };
        // A probe that git refuses means no repository here. A deadline, abort or I/O
        // failure stays itself, so that a caller can retry or observe cancellation.
        let refused = |e: GitError| match e {
            GitError::GitCommand { .. } => not_repo(),
            other => other,
        };
        let bare = self
            .run_text(&["rev-parse", "--is-bare-repository"])
            .map_err(refused)?;
        let probe = if bare.trim() == "true" {
            self.run_text(&["rev-parse", "--absolute-git-dir"])
        } else {
            self.run_text(&["rev-parse", "--show-toplevel"])
        }
        .map_err(refused)?;
        let found = fs::canonicalize(probe.trim()).map_err(|_| not_repo())?;
        if found != self.dir {
            return Err(not_repo());
        }
        Ok(())
    }

    /// Open `repo_dir`, refusing a directory that is only inside an enclosing repository.
    #[cfg(test)]
    fn open(repo_dir: &Path, timeout: Duration) -> GitResult<GitRepo> {
        let repo = Self::unverified(repo_dir, timeout)?;
        repo.verify_top_level(repo_dir)?;
        Ok(repo)
    }

    fn run_text(&self, args: &[&str]) -> GitResult<String> {
        let bytes = self.run(args, MAX_META_BYTES)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Run `git args` in the repository with a deadline, keeping at most `max_out` bytes
    /// of its output: a longer output fails the command.
    fn run(&self, args: &[&str], max_out: usize) -> GitResult<Vec<u8>> {
        self.run_shown(args, args, max_out)
    }

    /// [`run`](Self::run), with errors that show `shown` in place of `args`.
    fn run_shown(&self, args: &[&str], shown: &[&str], max_out: usize) -> GitResult<Vec<u8>> {
        self.run_with_sink(
            args,
            shown,
            &[],
            ByteLimitSink::new(max_out),
            max_out,
            Some(&self.stop),
        )
    }

    /// [`run_shown`](Self::run_shown), with extra Git config entries injected through
    /// `GIT_CONFIG_COUNT` rather than command-line `-c` arguments.
    fn run_shown_with_config(
        &self,
        args: &[&str],
        shown: &[&str],
        config_env: &[(OsString, OsString)],
        max_out: usize,
    ) -> GitResult<Vec<u8>> {
        self.run_with_sink(
            args,
            shown,
            config_env,
            ByteLimitSink::new(max_out),
            max_out,
            Some(&self.stop),
        )
    }

    /// [`run`](Self::run) for cleanup, which a stop of the import does not interrupt.
    fn run_cleanup(&self, args: &[&str], max_out: usize) -> GitResult<Vec<u8>> {
        self.run_with_sink(args, args, &[], ByteLimitSink::new(max_out), max_out, None)
    }

    fn run_with_sink<S: OutputSink + 'static>(
        &self,
        args: &[&str],
        shown: &[&str],
        config_env: &[(OsString, OsString)],
        sink: S,
        max_out_label: usize,
        stop: Option<&AtomicBool>,
    ) -> GitResult<Vec<u8>> {
        let mut cmd = git_command();
        for var in GIT_ENV_SCRUB {
            cmd.env_remove(var);
        }
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(|k| {
                k.starts_with("GIT_CONFIG_KEY_") || k.starts_with("GIT_CONFIG_VALUE_")
            }) {
                cmd.env_remove(key);
            }
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        // Cached checksums refer to the listed objects themselves.
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
        if let Some(c) = &self.ceiling {
            cmd.env("GIT_CEILING_DIRECTORIES", c);
        }
        if !config_env.is_empty() {
            cmd.env("GIT_CONFIG_COUNT", config_env.len().to_string());
            for (i, (key, value)) in config_env.iter().enumerate() {
                cmd.env(format!("GIT_CONFIG_KEY_{i}"), key);
                cmd.env(format!("GIT_CONFIG_VALUE_{i}"), value);
            }
        }
        cmd.current_dir(&self.dir).args(args);
        run_bounded_sink(cmd, shown, sink, max_out_label, self.timeout, stop)
    }
}

/// The variables of a configured remote that its fetch is run with. Every other
/// variable, such as its refspecs, is left out, and the fetch gives its own refspec.
const REMOTE_FETCH_VARS: &[&[u8]] = &[
    b"url",
    b"proxy",
    b"proxyauthmethod",
    b"uploadpack",
    b"vcs",
    b"serveroption",
];

/// The most bytes of relevant `git config --list` entries an import keeps.
const MAX_CONFIG_BYTES: usize = 1 << 20;

/// The resolved fetch configuration of one configured remote, captured from a single
/// `git config -z --list` snapshot.
#[derive(Debug, PartialEq, Eq)]
struct ConfiguredRemote {
    /// Effective primary fetch URL after applying the snapshot's `url.<base>.insteadOf`.
    effective_url: Vec<u8>,
    proxy: Option<Vec<u8>>,
    proxy_auth_method: Option<Vec<u8>>,
    uploadpack: Option<Vec<u8>>,
    vcs: Option<Vec<u8>>,
    server_options: Vec<Vec<u8>>,
}

/// The command-line arguments, display arguments and private `GIT_CONFIG_COUNT` entries
/// for one pinned configured fetch.
#[derive(Debug)]
struct FetchInvocation {
    args: Vec<String>,
    shown: Vec<String>,
    config_env: Vec<(OsString, OsString)>,
}

fn bytes_to_os_string(bytes: &[u8], what: &str) -> GitResult<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let _ = what;
        Ok(std::ffi::OsStr::from_bytes(bytes).to_os_string())
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(OsString::from)
            .map_err(|_| GitError::InvalidConfig(format!("{what} is not valid UTF-8")))
    }
}

/// Apply Git's `url.<base>.insteadOf` longest-prefix rewrite rule to `url` in raw byte
/// space.
///
/// Git groups `insteadOf` prefixes by `<base>` in order of first appearance (via
/// `make_rewrite` in `remote.c`) and walks those groups in order, selecting the strictly
/// longest matching prefix. Equal-length ties therefore go to the `<base>` that appeared
/// first in any `url.<base>.insteadOf` entry, even when its matching prefix was declared
/// later in the config stream.
fn resolve_instead_of(url: &[u8], rewrites: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut base_rank: HashMap<&[u8], usize> = HashMap::new();
    let mut next_rank = 0usize;
    let mut best: Option<(&[u8], usize, usize)> = None;
    for (base, instead_of) in rewrites {
        let rank = *base_rank.entry(base.as_slice()).or_insert_with(|| {
            let r = next_rank;
            next_rank += 1;
            r
        });
        if url.starts_with(instead_of)
            && best.is_none_or(|(_, best_len, best_rank)| {
                instead_of.len() > best_len || (instead_of.len() == best_len && rank < best_rank)
            })
        {
            best = Some((base.as_slice(), instead_of.len(), rank));
        }
    }
    match best {
        Some((base, len, _)) => {
            let mut out = Vec::with_capacity(base.len() + (url.len() - len));
            out.extend_from_slice(base);
            out.extend_from_slice(&url[len..]);
            out
        }
        None => url.to_vec(),
    }
}

/// Build the argv and private `GIT_CONFIG_COUNT` entries for a pinned configured fetch.
///
/// The remote's URL is set to a fresh random token and mapped once to `effective_url` via
/// `url.<effective_url>.insteadOf=<token>`. Because Git applies `insteadOf` once using the
/// longest matching prefix and `<token>` is never written to disk or argv, no live
/// `url.<base>.insteadOf` rule in repository, global or system configuration can redirect
/// the fetch after lookup. All transport settings travel in the child environment rather
/// than `git fetch` command-line arguments, so Sparkles omits the primary URL, proxy
/// settings and secondary URLs from the `git fetch` process's `argv` (Git itself may still
/// pass the effective primary URL to a transport helper it spawns).
fn build_configured_fetch(
    remote: &ConfiguredRemote,
    fetch_from: &str,
    refspec: &str,
) -> GitResult<FetchInvocation> {
    let tail = [
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--",
    ];
    let pinned = format!("sparkles-fetch-{}", Uuid::new_v4().simple());
    let pin_token = format!("sparkles-pin-{}:", Uuid::new_v4().simple());
    let mut url_instead_of_key = Vec::with_capacity(4 + remote.effective_url.len() + 10);
    url_instead_of_key.extend_from_slice(b"url.");
    url_instead_of_key.extend_from_slice(&remote.effective_url);
    url_instead_of_key.extend_from_slice(b".insteadOf");

    let mut config_env: Vec<(OsString, OsString)> = vec![
        (
            OsString::from("protocol.ext.allow"),
            OsString::from("never"),
        ),
        (
            OsString::from(format!("remote.{pinned}.url")),
            OsString::from(&pin_token),
        ),
        (
            bytes_to_os_string(
                &url_instead_of_key,
                &format!("a configured URL of remote {fetch_from:?}"),
            )?,
            OsString::from(&pin_token),
        ),
        (
            OsString::from(format!("remote.{pinned}.followRemoteHEAD")),
            OsString::from("never"),
        ),
    ];
    for (var, val) in [
        ("proxy", remote.proxy.as_deref()),
        ("proxyauthmethod", remote.proxy_auth_method.as_deref()),
        ("uploadpack", remote.uploadpack.as_deref()),
        ("vcs", remote.vcs.as_deref()),
    ] {
        if let Some(bytes) = val {
            config_env.push((
                OsString::from(format!("remote.{pinned}.{var}")),
                bytes_to_os_string(bytes, &format!("remote {fetch_from:?} {var}"))?,
            ));
        }
    }
    for opt in &remote.server_options {
        config_env.push((
            OsString::from(format!("remote.{pinned}.serveroption")),
            bytes_to_os_string(opt, &format!("remote {fetch_from:?} serveroption"))?,
        ));
    }

    let args: Vec<String> = tail
        .into_iter()
        .chain([pinned.as_str(), refspec])
        .map(str::to_string)
        .collect();
    let shown: Vec<String> = tail
        .into_iter()
        .chain([fetch_from, refspec])
        .map(str::to_string)
        .collect();
    Ok(FetchInvocation {
        args,
        shown,
        config_env,
    })
}

/// Fetch `full_ref` from `fetch_from` into the private ref `private`.
///
/// With [`GitImportOptions::require_configured_remote`], `fetch_from` must name a remote
/// configured in the repository. Its effective fetch URL (after `url.<base>.insteadOf`
/// resolution) and transport variables are read once from a single configuration snapshot,
/// and the fetch goes to a private remote defined only via `GIT_CONFIG_COUNT` environment
/// variables, with a per-fetch random `insteadOf` pin. Git therefore never looks the URL
/// up again as a remote name, Sparkles omits the primary URL, proxy settings and secondary
/// URLs from the `git fetch` command's process arguments (Git itself may still pass the
/// effective primary URL to a transport helper it launches), and a later change of the
/// repository or `insteadOf` configuration cannot send the fetch elsewhere. A failure keeps
/// git's exit status and withholds its standard error, which can name the configured URL.
fn fetch_ref(
    repo: &GitRepo,
    fetch_from: &str,
    full_ref: &str,
    private: &str,
    options: &GitImportOptions,
) -> GitResult<()> {
    validate_fetch_remote(fetch_from)?;
    let refspec = format!("+{full_ref}:{private}");
    let tail = [
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--",
    ];
    if !options.require_configured_remote {
        let args: Vec<&str> = ["-c", "protocol.ext.allow=never"]
            .into_iter()
            .chain(tail)
            .chain([fetch_from, refspec.as_str()])
            .collect();
        repo.run_shown(&args, &args, MAX_STDERR_BYTES)?;
        return Ok(());
    }
    let remote_cfg = configured_remote(repo, fetch_from)?;
    #[cfg(test)]
    if let Some(f) = REMOTE_LOOKED_UP.with(|f| f.borrow_mut().take()) {
        f(&repo.dir);
    }
    let inv = build_configured_fetch(&remote_cfg, fetch_from, &refspec)?;
    let args: Vec<&str> = inv.args.iter().map(String::as_str).collect();
    // Errors name the remote rather than its URL, which can carry credentials.
    let shown: Vec<&str> = inv.shown.iter().map(String::as_str).collect();
    repo.run_shown_with_config(&args, &shown, &inv.config_env, MAX_STDERR_BYTES)
        .map(|_| ())
        .map_err(redact_configured_url_stderr)
}

/// Replace git's raw standard error on a `GitCommand` failure when the invoked command
/// reads repository remote or URL-rewrite configuration whose diagnostics can name a
/// credential-bearing URL.
fn redact_configured_url_stderr(err: GitError) -> GitError {
    match err {
        GitError::GitCommand { args, status, .. } => GitError::GitCommand {
            args,
            status,
            stderr: "withheld, since it can name a configured repository URL".into(),
        },
        other => other,
    }
}

/// Return whether `raw` (a filtered `git config -z --list` snapshot) contains any empty
/// `remote.<remote>.url` entry.
fn snapshot_has_empty_remote_url(raw: &[u8], remote: &str) -> bool {
    let mut url_key = format!("remote.{remote}.url").into_bytes();
    url_key.push(b'\n');
    raw.split(|&b| b == 0)
        .any(|entry| entry == url_key.as_slice())
}

/// Probe whether the running `git` binary resets `remote.<name>.url` on an empty value
/// (Git >= 2.47) or appends every value including the empty string (Git < 2.47, such as
/// Git 2.43.0).
///
/// Uses a fresh private remote name and self-pinned `insteadOf` tokens via
/// `GIT_CONFIG_COUNT` so repository, global and system configuration cannot rewrite the
/// probe tokens and no network transport is opened. Raw git stderr is withheld on failure
/// because malformed repository configuration (such as a valueless `insteadOf`) can name a
/// credential-bearing URL in diagnostics.
fn probe_empty_url_resets(repo: &GitRepo, remote: &str) -> GitResult<bool> {
    let probe_remote = format!("sparkles-url-probe-{}", Uuid::new_v4().simple());
    let first_token = format!("sparkles-first-{}:", Uuid::new_v4().simple());
    let last_token = format!("sparkles-last-{}:", Uuid::new_v4().simple());
    let remote_url_key = OsString::from(format!("remote.{probe_remote}.url"));
    let config_env = vec![
        (remote_url_key.clone(), OsString::from(&first_token)),
        (remote_url_key.clone(), OsString::new()),
        (remote_url_key, OsString::from(&last_token)),
        (
            OsString::from(format!("url.{first_token}.insteadOf")),
            OsString::from(&first_token),
        ),
        (
            OsString::from(format!("url.{last_token}.insteadOf")),
            OsString::from(&last_token),
        ),
    ];
    let raw = repo
        .run_shown_with_config(
            &["ls-remote", "--get-url", "--", &probe_remote],
            &["ls-remote", "--get-url"],
            &config_env,
            1024,
        )
        .map_err(redact_configured_url_stderr)?;
    let selected = raw.trim_ascii_end();
    if selected == first_token.as_bytes() {
        Ok(false)
    } else if selected == last_token.as_bytes() {
        Ok(true)
    } else {
        Err(GitError::InvalidConfig(format!(
            "cannot determine git empty-URL semantics for remote {remote:?}"
        )))
    }
}

/// The resolved fetch configuration of `remote`, read from one `git config -z --list`
/// snapshot while streaming past unrelated settings. A name with no configured URL is
/// refused, and so is a raw or rewritten URL that is not an allowed fetch destination.
fn configured_remote(repo: &GitRepo, remote: &str) -> GitResult<ConfiguredRemote> {
    let raw = repo
        .run_with_sink(
            &["config", "-z", "--list"],
            &["config", "-z", "--list"],
            &[],
            ConfigFilterSink::new(remote, MAX_CONFIG_BYTES),
            MAX_CONFIG_BYTES,
            Some(&repo.stop),
        )
        .map_err(redact_configured_url_stderr)?;
    let empty_url_resets = if snapshot_has_empty_remote_url(&raw, remote) {
        probe_empty_url_resets(repo, remote)?
    } else {
        false
    };
    parse_configured_remote(&raw, remote, empty_url_resets)
}

fn parse_configured_remote(
    raw: &[u8],
    remote: &str,
    empty_url_resets: bool,
) -> GitResult<ConfiguredRemote> {
    let not_configured = || {
        GitError::InvalidConfig(format!(
            "{remote:?} is not a remote configured in the repository"
        ))
    };
    let bad_url = || {
        GitError::InvalidConfig(format!(
            "a configured URL of remote {remote:?} is not an allowed fetch destination"
        ))
    };
    let remote_prefix = format!("remote.{remote}.").into_bytes();
    let mut urls: Vec<Vec<u8>> = Vec::new();
    let mut rewrites: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut proxy = None;
    let mut proxy_auth_method = None;
    let mut uploadpack = None;
    let mut vcs = None;
    let mut server_options: Vec<Vec<u8>> = Vec::new();

    // Each NUL-terminated entry is `key\nvalue` (or bare `key` when valueless).
    for entry in raw.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let nl = entry.iter().position(|&b| b == b'\n');
        let (key, value) = match nl {
            Some(i) => (&entry[..i], Some(&entry[i + 1..])),
            None => (entry, None),
        };
        if let Some(var) = key.strip_prefix(remote_prefix.as_slice()) {
            if !REMOTE_FETCH_VARS.contains(&var) {
                continue;
            }
            let var_name = String::from_utf8_lossy(var);
            let Some(value) = value else {
                return Err(GitError::InvalidConfig(format!(
                    "remote {remote:?} configures a valueless {var_name}"
                )));
            };
            if value.contains(&b'\n') {
                return Err(GitError::InvalidConfig(format!(
                    "remote {remote:?} configures a {var_name} that spans lines"
                )));
            }
            match var {
                b"url" => {
                    if value.is_empty() && empty_url_resets {
                        urls.clear();
                    } else {
                        urls.push(value.to_vec());
                    }
                }
                b"proxy" => proxy = Some(value.to_vec()),
                b"proxyauthmethod" => proxy_auth_method = Some(value.to_vec()),
                b"uploadpack" => {
                    // Git retains the first `remote.<name>.uploadpack` entry and diagnoses
                    // subsequent duplicates rather than overwriting the first value.
                    if uploadpack.is_none() {
                        uploadpack = Some(value.to_vec());
                    }
                }
                b"vcs" => vcs = Some(value.to_vec()),
                b"serveroption" => {
                    if value.is_empty() {
                        server_options.clear();
                    } else {
                        server_options.push(value.to_vec());
                    }
                }
                _ => {}
            }
        } else if let Some(base) = key
            .strip_prefix(b"url.")
            .and_then(|rest| rest.strip_suffix(b".insteadof"))
        {
            let Some(value) = value else {
                return Err(GitError::InvalidConfig(
                    "a url.<base>.insteadOf setting is missing its value".into(),
                ));
            };
            rewrites.push((base.to_vec(), value.to_vec()));
        }
    }

    let raw_url = urls.into_iter().next().ok_or_else(not_configured)?;
    validate_fetch_remote_bytes(&raw_url, None).map_err(|_| bad_url())?;
    let effective_url = resolve_instead_of(&raw_url, &rewrites);
    validate_fetch_remote_bytes(&effective_url, None).map_err(|_| bad_url())?;
    Ok(ConfiguredRemote {
        effective_url,
        proxy,
        proxy_auth_method,
        uploadpack,
        vcs,
        server_options,
    })
}

/// Sink for bounded subprocess stdout collection.
trait OutputSink: Send {
    /// Accept `chunk`, returning `false` if the output passed its cap.
    fn push(&mut self, chunk: &[u8]) -> bool;
    fn into_bytes(self) -> Vec<u8>;
}

struct ByteLimitSink {
    buf: Vec<u8>,
    max: usize,
}

impl ByteLimitSink {
    fn new(max: usize) -> Self {
        Self {
            buf: Vec::new(),
            max,
        }
    }
}

impl OutputSink for ByteLimitSink {
    fn push(&mut self, chunk: &[u8]) -> bool {
        let room = self.max.saturating_sub(self.buf.len());
        self.buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        chunk.len() <= room
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

const URL_INSTEAD_OF_SUFFIX: &[u8] = b".insteadof";
const URL_INSTEAD_OF_MIN_LEN: usize = b"url..insteadof".len();
const MAX_REMOTE_FETCH_VAR_LEN: usize = 15; // "proxyauthmethod".len()

const _: () = {
    assert!(URL_INSTEAD_OF_SUFFIX.len() == 10);
    let mut i = 0;
    while i < REMOTE_FETCH_VARS.len() {
        assert!(REMOTE_FETCH_VARS[i].len() <= MAX_REMOTE_FETCH_VAR_LEN);
        i += 1;
    }
};

fn push_tail<const N: usize>(tail: &mut [u8; N], tail_len: &mut usize, bytes: &[u8]) {
    if bytes.len() >= N {
        tail.copy_from_slice(&bytes[bytes.len() - N..]);
        *tail_len = N;
    } else if *tail_len + bytes.len() <= N {
        tail[*tail_len..*tail_len + bytes.len()].copy_from_slice(bytes);
        *tail_len += bytes.len();
    } else {
        let keep = N - bytes.len();
        let drop_n = *tail_len - keep;
        tail.copy_within(drop_n..*tail_len, 0);
        tail[keep..N].copy_from_slice(bytes);
        *tail_len = N;
    }
}

enum ConfigRecordState {
    Key,
    OverflowUrlKey {
        tail: [u8; 10],
        tail_len: usize,
        total_len: usize,
    },
    KeepValue,
    Skip,
}

/// Streaming filter for `git config -z --list` that keeps only entries for one remote and
/// `url.<base>.insteadof`, discarding unrelated keys and values without buffering them.
struct ConfigFilterSink {
    remote_prefix: Vec<u8>,
    max: usize,
    state: ConfigRecordState,
    key_buf: Vec<u8>,
    out: Vec<u8>,
    over: bool,
}

impl ConfigFilterSink {
    fn new(remote: &str, max: usize) -> Self {
        Self {
            remote_prefix: format!("remote.{remote}.").into_bytes(),
            max,
            state: ConfigRecordState::Key,
            key_buf: Vec::new(),
            out: Vec::new(),
            over: false,
        }
    }
}

fn may_be_relevant_prefix(buf: &[u8], remote_prefix: &[u8]) -> bool {
    let matches_remote = if buf.len() <= remote_prefix.len() {
        remote_prefix.starts_with(buf)
    } else {
        buf.starts_with(remote_prefix)
    };
    let matches_url = if buf.len() <= 4 {
        b"url.".starts_with(buf)
    } else {
        buf.starts_with(b"url.")
    };
    matches_remote || matches_url
}

fn is_relevant_config_key(key: &[u8], remote_prefix: &[u8]) -> bool {
    if let Some(var) = key.strip_prefix(remote_prefix) {
        return REMOTE_FETCH_VARS.contains(&var);
    }
    key.starts_with(b"url.")
        && key.ends_with(URL_INSTEAD_OF_SUFFIX)
        && key.len() >= URL_INSTEAD_OF_MIN_LEN
}

impl OutputSink for ConfigFilterSink {
    fn push(&mut self, mut chunk: &[u8]) -> bool {
        if self.over {
            return false;
        }
        let min_check = self.remote_prefix.len().max(4);
        let max_remote_key = self
            .remote_prefix
            .len()
            .saturating_add(MAX_REMOTE_FETCH_VAR_LEN);
        while !chunk.is_empty() {
            match &mut self.state {
                ConfigRecordState::Skip => {
                    if let Some(nul) = chunk.iter().position(|&b| b == 0) {
                        chunk = &chunk[nul + 1..];
                        self.state = ConfigRecordState::Key;
                    } else {
                        break;
                    }
                }
                ConfigRecordState::KeepValue => {
                    let (take, done) = match chunk.iter().position(|&b| b == 0) {
                        Some(i) => (&chunk[..=i], true),
                        None => (chunk, false),
                    };
                    if self.out.len().saturating_add(take.len()) > self.max {
                        self.over = true;
                        return false;
                    }
                    self.out.extend_from_slice(take);
                    if done {
                        chunk = &chunk[take.len()..];
                        self.state = ConfigRecordState::Key;
                    } else {
                        break;
                    }
                }
                ConfigRecordState::OverflowUrlKey {
                    tail,
                    tail_len,
                    total_len,
                } => {
                    let term = chunk.iter().position(|&b| b == b'\n' || b == 0);
                    let prefix = match term {
                        Some(i) => &chunk[..i],
                        None => chunk,
                    };
                    if !prefix.is_empty() {
                        *total_len = total_len.saturating_add(prefix.len());
                        push_tail(tail, tail_len, prefix);
                        chunk = &chunk[prefix.len()..];
                        if term.is_none() {
                            break;
                        }
                    }
                    let delim = chunk[0];
                    chunk = &chunk[1..];
                    let is_relevant = *total_len >= URL_INSTEAD_OF_MIN_LEN
                        && *tail_len == URL_INSTEAD_OF_SUFFIX.len()
                        && tail.as_slice() == URL_INSTEAD_OF_SUFFIX;
                    if is_relevant {
                        self.over = true;
                        return false;
                    }
                    self.state = if delim == b'\n' {
                        ConfigRecordState::Skip
                    } else {
                        ConfigRecordState::Key
                    };
                }
                ConfigRecordState::Key => {
                    let term = chunk.iter().position(|&b| b == b'\n' || b == 0);
                    let prefix = match term {
                        Some(i) => &chunk[..i],
                        None => chunk,
                    };
                    if !prefix.is_empty() && self.key_buf.len() < min_check {
                        let n = prefix.len().min(min_check - self.key_buf.len());
                        self.key_buf.extend_from_slice(&prefix[..n]);
                        chunk = &chunk[n..];
                        if !may_be_relevant_prefix(&self.key_buf, &self.remote_prefix) {
                            self.key_buf.clear();
                            self.state = ConfigRecordState::Skip;
                        }
                        continue;
                    }
                    if !prefix.is_empty() {
                        let new_len = self.key_buf.len().saturating_add(prefix.len());
                        if self.key_buf.starts_with(b"url.") {
                            let url_cap = self.max.saturating_sub(self.out.len());
                            if new_len >= url_cap {
                                // Keep only the bounded suffix until the delimiter arrives so
                                // an oversized unrelated `url.<base>.<other>` key is skipped.
                                let mut tail = [0u8; 10];
                                let mut tail_len = 0;
                                push_tail(&mut tail, &mut tail_len, &self.key_buf);
                                let total_len = self.key_buf.len();
                                self.key_buf.clear();
                                self.state = ConfigRecordState::OverflowUrlKey {
                                    tail,
                                    tail_len,
                                    total_len,
                                };
                                continue;
                            }
                        } else if new_len > max_remote_key {
                            self.key_buf.clear();
                            self.state = ConfigRecordState::Skip;
                            continue;
                        }
                        self.key_buf.extend_from_slice(prefix);
                        chunk = &chunk[prefix.len()..];
                        if term.is_none() {
                            break;
                        }
                    }
                    let delim = chunk[0];
                    chunk = &chunk[1..];
                    if is_relevant_config_key(&self.key_buf, &self.remote_prefix) {
                        if self
                            .out
                            .len()
                            .saturating_add(self.key_buf.len())
                            .saturating_add(1)
                            > self.max
                        {
                            self.over = true;
                            return false;
                        }
                        self.out.extend_from_slice(&self.key_buf);
                        self.out.push(delim);
                        self.key_buf.clear();
                        self.state = if delim == b'\n' {
                            ConfigRecordState::KeepValue
                        } else {
                            ConfigRecordState::Key
                        };
                    } else {
                        self.key_buf.clear();
                        self.state = if delim == b'\n' {
                            ConfigRecordState::Skip
                        } else {
                            ConfigRecordState::Key
                        };
                    }
                }
            }
        }
        true
    }

    fn into_bytes(self) -> Vec<u8> {
        self.out
    }
}

/// How long the output of a stopped subprocess may take to close after its group was
/// killed, before it is closed on the process that still holds it.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// What waiting on a subprocess found.
struct Waited {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// stdout passed its cap
    over: bool,
    /// the group was killed at the deadline
    stopped: bool,
    /// the group was killed because the import was stopped
    aborted: bool,
    /// a process outside the group still held the output when it was closed
    held_open: bool,
    /// the failure of reading an output, with its name
    read_error: Option<(&'static str, std::io::Error)>,
}

/// Run `cmd` (a `git` invocation with `args`) with a deadline that bounds the return,
/// keeping at most `max_out` bytes of its output. The child runs in its own process
/// group, so that a transport helper it starts is stopped with it. A child that exits
/// while a helper still holds its output open is stopped at the deadline too, and on
/// Unix the output is then closed, so nothing of the run outlives the return.
#[cfg(all(test, unix))]
fn run_bounded(
    cmd: Command,
    args: &[&str],
    max_out: usize,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> GitResult<Vec<u8>> {
    run_bounded_sink(
        cmd,
        args,
        ByteLimitSink::new(max_out),
        max_out,
        timeout,
        stop,
    )
}

fn run_bounded_sink<S: OutputSink + 'static>(
    mut cmd: Command,
    args: &[&str],
    sink: S,
    max_out: usize,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> GitResult<Vec<u8>> {
    let failed = |status: Option<i32>, stderr: String| GitError::GitCommand {
        args: args.iter().map(|s| (*s).to_string()).collect(),
        status,
        stderr,
    };
    let aborted = || {
        GitError::Aborted(format!(
            "git {} was stopped with the import",
            subcommand(args)
        ))
    };
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return Err(aborted());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| failed(None, e.to_string()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // A timeout too large to add to the clock means no deadline.
    let deadline = Instant::now().checked_add(timeout);
    let group = ProcessGroup::of(&child);
    let waited = match wait_bounded(&mut child, &group, stdout, stderr, sink, deadline, stop) {
        Ok(w) => w,
        Err(e) => {
            group.kill(&mut child);
            let _ = child.wait();
            return Err(failed(None, e.to_string()));
        }
    };
    // Stop whatever else of the group still runs, then reap the child.
    group.kill(&mut child);
    let status = child.wait().map_err(|e| failed(None, e.to_string()))?;
    if waited.aborted {
        return Err(aborted());
    }
    if waited.over {
        return Err(GitError::InvalidManifest(format!(
            "git {} wrote more than {max_out} bytes",
            subcommand(args)
        )));
    }
    if waited.held_open {
        return Err(GitError::Timeout(format!(
            "git {} kept its output open past its {} s deadline",
            subcommand(args),
            timeout.as_secs()
        )));
    }
    if waited.stopped {
        return Err(GitError::Timeout(format!(
            "git {} took longer than {} s",
            subcommand(args),
            timeout.as_secs()
        )));
    }
    if let Some((which, e)) = waited.read_error {
        return Err(failed(status.code(), format!("reading {which}: {e}")));
    }
    if !status.success() {
        return Err(failed(
            status.code(),
            String::from_utf8_lossy(&waited.stderr).into_owned(),
        ));
    }
    Ok(waited.stdout)
}

/// Read what is ready on `r` without blocking into `sink`, setting `over` when the sink
/// reports its cap was exceeded. `Ok(true)` at the end of the output. It returns after at
/// most [`READS_PER_TURN`] reads or as soon as the cap is passed, so a writer that keeps
/// the pipe full cannot hold off the caller's deadline.
#[cfg(unix)]
fn read_ready(
    r: &mut impl Read,
    sink: &mut impl OutputSink,
    over: &mut bool,
) -> std::io::Result<bool> {
    let mut buf = [0u8; 64 << 10];
    for _ in 0..READS_PER_TURN {
        match r.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                if !sink.push(&buf[..n]) {
                    *over = true;
                    return Ok(false);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// The most reads of one output per turn of [`wait_bounded`]'s loop.
#[cfg(unix)]
const READS_PER_TURN: usize = 16;

#[cfg(unix)]
fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is an open descriptor this process owns; `F_GETFL` only reads its flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: `fd` is an open descriptor this process owns; `F_SETFL` sets `O_NONBLOCK` on it.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Wait for the child and read both outputs in this thread, with nonblocking reads under
/// `poll`. The child's exit is awaited without reaping it. After it exits the outputs
/// are read to their end. At the deadline the group is killed, and an output that a
/// process outside the group still holds after [`PIPE_GRACE`] is closed by dropping it.
#[cfg(unix)]
fn wait_bounded<S: OutputSink + 'static>(
    child: &mut std::process::Child,
    group: &ProcessGroup,
    stdout: std::process::ChildStdout,
    stderr: std::process::ChildStderr,
    mut stdout_sink: S,
    deadline: Option<Instant>,
    stop: Option<&AtomicBool>,
) -> std::io::Result<Waited> {
    use std::os::fd::AsRawFd;
    set_nonblocking(stdout.as_raw_fd())?;
    set_nonblocking(stderr.as_raw_fd())?;
    let (mut out, mut err) = (Some(stdout), Some(stderr));
    let mut stderr_sink = ByteLimitSink::new(MAX_STDERR_BYTES);
    let mut w = Waited {
        stdout: Vec::new(),
        stderr: Vec::new(),
        over: false,
        stopped: false,
        aborted: false,
        held_open: false,
        read_error: None,
    };
    let mut err_over = false;
    let mut exited = false;
    let mut grace: Option<Instant> = None;
    loop {
        if let Some(r) = out.as_mut() {
            match read_ready(r, &mut stdout_sink, &mut w.over) {
                Ok(true) => out = None,
                Ok(false) => {}
                Err(e) => {
                    w.read_error = Some(("stdout", e));
                    break;
                }
            }
        }
        if let Some(r) = err.as_mut() {
            match read_ready(r, &mut stderr_sink, &mut err_over) {
                Ok(true) => err = None,
                Ok(false) => {}
                Err(e) => {
                    w.read_error = Some(("stderr", e));
                    break;
                }
            }
        }
        if w.over {
            break;
        }
        if !exited {
            exited = group.exited(child)?;
        }
        if exited && out.is_none() && err.is_none() {
            break;
        }
        let now = Instant::now();
        match grace {
            Some(until) if now >= until => {
                w.held_open = true;
                break;
            }
            Some(_) => {}
            None if stop.is_some_and(|s| s.load(Ordering::Acquire)) => {
                group.kill(child);
                w.aborted = true;
                grace = Some(now + PIPE_GRACE);
            }
            None if deadline.is_some_and(|d| now >= d) => {
                group.kill(child);
                w.stopped = true;
                grace = Some(now + PIPE_GRACE);
            }
            None => {}
        }
        let mut fds: Vec<libc::pollfd> = [
            out.as_ref().map(|r| r.as_raw_fd()),
            err.as_ref().map(|r| r.as_raw_fd()),
        ]
        .into_iter()
        .flatten()
        .map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
        if fds.is_empty() {
            std::thread::sleep(Duration::from_millis(2));
        } else {
            // SAFETY: `fds` is a live array of `fds.len()` initialized entries. A short
            // timeout lets the loop notice the child's exit and the deadline.
            unsafe {
                libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 10);
            }
        }
    }
    // dropping the outputs closes them, so a writer outside the group gets EPIPE
    drop(out);
    drop(err);
    w.stdout = stdout_sink.into_bytes();
    w.stderr = stderr_sink.into_bytes();
    Ok(w)
}

/// Poll slice for the non-Unix pipe-draining phase so cancellation, cap overflow and
/// deadlines are observed promptly even after the direct child has exited.
#[cfg(any(not(unix), test))]
const NON_UNIX_DRAIN_POLL: Duration = Duration::from_millis(10);

/// Result of draining the two non-Unix pipe reader channels.
#[cfg(any(not(unix), test))]
struct DrainedPipes {
    out: Option<std::io::Result<Vec<u8>>>,
    err: Option<std::io::Result<Vec<u8>>>,
    stopped: bool,
    aborted: bool,
}

#[cfg(any(not(unix), test))]
struct PipeDrainConfig<'a> {
    over: &'a AtomicBool,
    deadline: Option<Instant>,
    stop: Option<&'a AtomicBool>,
    grace: Duration,
    stopped: bool,
    aborted: bool,
}

/// Drain the two reader-thread channels on non-Unix while observing `stop`, `over`, and
/// `deadline`, entering a bounded `grace` period once killed.
#[cfg(any(not(unix), test))]
fn drain_pipe_channels(
    rx: &std::sync::mpsc::Receiver<(bool, std::io::Result<Vec<u8>>)>,
    cfg: PipeDrainConfig<'_>,
    mut on_kill: impl FnMut(),
) -> DrainedPipes {
    let PipeDrainConfig {
        over,
        deadline,
        stop,
        grace,
        mut stopped,
        mut aborted,
    } = cfg;
    let mut out: Option<std::io::Result<Vec<u8>>> = None;
    let mut err: Option<std::io::Result<Vec<u8>>> = None;
    let mut grace_until: Option<Instant> = (stopped || aborted).then(|| Instant::now() + grace);
    while out.is_none() || err.is_none() {
        let now = Instant::now();
        if grace_until.is_none() {
            if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                on_kill();
                aborted = true;
                grace_until = Some(now + grace);
            } else if over.load(Ordering::Acquire) || deadline.is_some_and(|d| now >= d) {
                on_kill();
                stopped = true;
                grace_until = Some(now + grace);
            }
        } else if grace_until.is_some_and(|g| now >= g) {
            break;
        }
        let until = grace_until.or(deadline);
        let remaining = until.map_or(NON_UNIX_DRAIN_POLL, |u| u.saturating_duration_since(now));
        let wait = if grace_until.is_none() {
            remaining.min(NON_UNIX_DRAIN_POLL)
        } else {
            remaining
        };
        match rx.recv_timeout(wait) {
            Ok((true, r)) => out = Some(r),
            Ok((false, r)) => err = Some(r),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if grace_until.is_some_and(|g| Instant::now() >= g) {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    DrainedPipes {
        out,
        err,
        stopped,
        aborted,
    }
}

/// Wait for the child with one reader thread per output. Without `poll` the readers of
/// an output that a process outside the group still holds after [`PIPE_GRACE`] are
/// abandoned to that process.
#[cfg(not(unix))]
fn wait_bounded<S: OutputSink + 'static>(
    child: &mut std::process::Child,
    group: &ProcessGroup,
    mut stdout: std::process::ChildStdout,
    mut stderr: std::process::ChildStderr,
    stdout_sink: S,
    deadline: Option<Instant>,
    stop: Option<&AtomicBool>,
) -> std::io::Result<Waited> {
    let over = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<(bool, std::io::Result<Vec<u8>>)>();
    let out_over = over.clone();
    let out_tx = tx.clone();
    std::thread::spawn(move || {
        let _ = out_tx.send((true, bounded_read(&mut stdout, stdout_sink, &out_over)));
    });
    std::thread::spawn(move || {
        let never = AtomicBool::new(false);
        let _ = tx.send((
            false,
            bounded_read(&mut stderr, ByteLimitSink::new(MAX_STDERR_BYTES), &never),
        ));
    });
    let past = |d: Option<Instant>| d.is_some_and(|d| Instant::now() >= d);
    let mut stopped = false;
    let mut aborted = false;
    loop {
        if group.exited(child)? {
            break;
        }
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            group.kill(child);
            aborted = true;
            break;
        }
        if over.load(Ordering::Acquire) || past(deadline) {
            group.kill(child);
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let DrainedPipes {
        out,
        err,
        stopped,
        aborted,
    } = drain_pipe_channels(
        &rx,
        PipeDrainConfig {
            over: &over,
            deadline,
            stop,
            grace: PIPE_GRACE,
            stopped,
            aborted,
        },
        || group.kill(child),
    );
    let held_open = out.is_none() || err.is_none();
    let mut read_error = None;
    let stdout = match out {
        Some(Ok(b)) => b,
        Some(Err(e)) => {
            read_error = Some(("stdout", e));
            Vec::new()
        }
        None => Vec::new(),
    };
    let stderr = match err {
        Some(Ok(b)) => b,
        Some(Err(e)) => {
            read_error.get_or_insert(("stderr", e));
            Vec::new()
        }
        None => Vec::new(),
    };
    Ok(Waited {
        stdout,
        stderr,
        over: over.load(Ordering::Acquire),
        stopped,
        aborted,
        held_open,
        read_error,
    })
}

/// The process group of a child started with `process_group(0)`.
struct ProcessGroup {
    #[cfg(unix)]
    pid: libc::pid_t,
    /// Set once the child is reaped, after which its id is never signalled.
    reaped: std::cell::Cell<bool>,
}

impl ProcessGroup {
    fn of(_child: &std::process::Child) -> ProcessGroup {
        ProcessGroup {
            #[cfg(unix)]
            pid: libc::pid_t::try_from(_child.id()).unwrap_or(0),
            reaped: std::cell::Cell::new(false),
        }
    }

    /// Whether the child has exited, leaving it unreaped.
    #[cfg(unix)]
    fn exited(&self, _child: &mut std::process::Child) -> std::io::Result<bool> {
        if self.pid <= 0 {
            return Ok(true);
        }
        // SAFETY: `libc::siginfo_t` is a plain C struct valid when zero-initialized.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `&mut info` is valid writable storage for `waitid`, and `WNOWAIT` leaves
        // the child waitable so `Child::wait` still reaps it.
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                self.pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if r != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(e);
        }
        Ok(info.si_signo != 0)
    }

    #[cfg(not(unix))]
    fn exited(&self, child: &mut std::process::Child) -> std::io::Result<bool> {
        let done = child.try_wait()?.is_some();
        if done {
            self.reaped.set(true);
        }
        Ok(done)
    }

    /// Kill the whole group while the child is unreaped, so the id still names it.
    fn kill(&self, child: &mut std::process::Child) {
        if self.reaped.get() {
            return;
        }
        #[cfg(unix)]
        if self.pid > 0 {
            // SAFETY: the group leader is our unreaped child, so `-pid` names its group.
            unsafe {
                libc::kill(-self.pid, libc::SIGKILL);
            }
            return;
        }
        let _ = child.kill();
    }
}

/// The git subcommand of `args`, after any `-c NAME=VALUE` options.
pub(crate) fn subcommand<'a>(args: &[&'a str]) -> &'a str {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-c" {
            i += 2;
            continue;
        }
        return args[i];
    }
    ""
}

/// Read `r` to its end through `sink`. Once `sink` reports its cap was exceeded, set
/// `over` and drain the rest so the writer never blocks.
#[cfg(any(not(unix), test))]
fn bounded_read(
    r: &mut impl Read,
    mut sink: impl OutputSink,
    over: &AtomicBool,
) -> std::io::Result<Vec<u8>> {
    let mut buf = [0u8; 64 << 10];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if !sink.push(&buf[..n]) {
            over.store(true, Ordering::Release);
            std::io::copy(r, &mut std::io::sink())?;
            break;
        }
    }
    Ok(sink.into_bytes())
}

/// Deletes the private fetch ref of an import when dropped.
struct FetchRef<'a> {
    repo: &'a GitRepo,
    name: String,
}

impl Drop for FetchRef<'_> {
    fn drop(&mut self) {
        let _ = self
            .repo
            .run_cleanup(&["update-ref", "-d", "--", &self.name], MAX_STDERR_BYTES);
    }
}

fn resolve_commit_meta(repo: &GitRepo, git_ref: &str) -> GitResult<GitCommitMeta> {
    let spec = format!("{git_ref}^{{commit}}");
    let sha = repo
        .run_text(&["rev-parse", "--verify", "--end-of-options", &spec])?
        .trim()
        .to_string();
    if !is_commit_sha(&sha) {
        return Err(GitError::InvalidConfig(format!(
            "resolved git object {sha:?} is not a 40-hex commit SHA"
        )));
    }
    // NUL delimiters, so subjects and names with newlines cannot break parsing.
    let raw = repo.run(
        &[
            "show",
            "-s",
            "--format=%an%x00%ae%x00%s",
            "--end-of-options",
            &sha,
        ],
        MAX_META_BYTES,
    )?;
    let text = String::from_utf8_lossy(&raw);
    let mut parts = text.split('\0');
    let author_name = parts.next().unwrap_or("Sparkles").trim().to_string();
    let author_email = parts.next().unwrap_or("").trim().to_string();
    let subject = parts.next().unwrap_or("").trim().to_string();
    Ok(GitCommitMeta {
        sha,
        author_name,
        author_email,
        subject,
    })
}

/// One record of `git ls-tree -z`: mode, kind, object id, size (with `-l`) and path.
struct TreeEntry<'a> {
    mode: &'a str,
    kind: &'a str,
    oid: &'a str,
    size: &'a str,
    path: &'a str,
}

fn parse_tree_entry(record: &[u8]) -> GitResult<TreeEntry<'_>> {
    let tab = record
        .iter()
        .position(|&b| b == b'\t')
        .ok_or_else(|| GitError::InvalidManifest("malformed git ls-tree output".into()))?;
    let header = std::str::from_utf8(&record[..tab])
        .map_err(|_| GitError::InvalidManifest("non-UTF-8 git ls-tree header".into()))?;
    let path = std::str::from_utf8(&record[tab + 1..]).map_err(|_| GitError::UnsafePath {
        path: "<non-utf8>".into(),
        reason: "git tree path is not valid UTF-8".into(),
    })?;
    let mut fields = header.split_whitespace();
    Ok(TreeEntry {
        mode: fields.next().unwrap_or(""),
        kind: fields.next().unwrap_or(""),
        oid: fields.next().unwrap_or(""),
        size: fields.next().unwrap_or("-"),
        path,
    })
}

/// Check every tree entry and limit even when its blob can be skipped.
fn list_tree(
    repo: &GitRepo,
    commit_sha: &str,
    options: &GitImportOptions,
) -> GitResult<ImportTree> {
    let read_options = &options.read_options;
    // The two roots themselves must be directories when present.
    let roots = repo.run(
        &[
            "ls-tree",
            "-z",
            "--end-of-options",
            commit_sha,
            "--",
            ".sparkles-git",
            "graphs",
        ],
        4 * MAX_TREE_PATH_BYTES,
    )?;
    for record in roots.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let e = parse_tree_entry(record)?;
        if e.mode != "040000" || e.kind != "tree" {
            return Err(GitError::UnsafePath {
                path: e.path.to_string(),
                reason: format!("the canonical root is not a directory (mode {:?})", e.mode),
            });
        }
    }
    let max_listing = options
        .max_tree_entries
        .saturating_mul(MAX_TREE_PATH_BYTES + 128)
        .min(256 << 20);
    let listing = repo.run(
        &[
            "ls-tree",
            "-r",
            "-l",
            "-z",
            "--end-of-options",
            commit_sha,
            "--",
            ".sparkles-git",
            "graphs",
        ],
        max_listing,
    )?;
    let mut total_bytes: u64 = 0;
    let mut blobs = HashMap::new();
    let mut entries = 0usize;

    for record in listing.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        entries += 1;
        if entries > options.max_tree_entries {
            return Err(GitError::InvalidManifest(format!(
                "the canonical tree holds more than {} entries",
                options.max_tree_entries
            )));
        }
        let e = parse_tree_entry(record)?;
        let rel_path = e.path;
        if !(rel_path.starts_with(".sparkles-git/") || rel_path.starts_with("graphs/")) {
            return Err(GitError::UnsafePath {
                path: rel_path.to_string(),
                reason: "git listed a path outside the canonical roots".into(),
            });
        }
        if rel_path.len() > MAX_TREE_PATH_BYTES {
            return Err(GitError::UnsafePath {
                path: rel_path.chars().take(64).collect(),
                reason: format!("tree path is longer than {MAX_TREE_PATH_BYTES} bytes"),
            });
        }
        validate_relative_path(rel_path)?;
        if e.mode != "100644" && e.mode != "100755" {
            return Err(GitError::UnsafePath {
                path: rel_path.to_string(),
                reason: format!("git tree entry has non-regular mode {:?}", e.mode),
            });
        }
        if e.kind != "blob" || e.oid.is_empty() || !e.oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(GitError::UnsafePath {
                path: rel_path.to_string(),
                reason: format!("git tree entry has non-blob object type {:?}", e.kind),
            });
        }
        let blob_size: u64 = e.size.parse().map_err(|_| {
            GitError::InvalidManifest(format!("invalid blob size {:?} for {rel_path}", e.size))
        })?;
        if rel_path == ".sparkles-git/manifest.json" {
            if blob_size > read_options.max_manifest_bytes {
                return Err(GitError::InvalidManifest(format!(
                    "manifest exceeds max_manifest_bytes ({blob_size} > {})",
                    read_options.max_manifest_bytes
                )));
            }
        } else if blob_size > read_options.max_graph_file_bytes {
            return Err(GitError::InvalidManifest(format!(
                "graph file {rel_path} exceeds max_graph_file_bytes ({blob_size} > {})",
                read_options.max_graph_file_bytes
            )));
        }
        total_bytes = total_bytes
            .checked_add(blob_size)
            .ok_or_else(|| GitError::InvalidManifest("git tree total byte size overflow".into()))?;
        if total_bytes > read_options.max_total_bytes {
            return Err(GitError::InvalidManifest(format!(
                "canonical tree exceeds max_total_bytes ({total_bytes} > {})",
                read_options.max_total_bytes
            )));
        }
        if blobs
            .insert(
                rel_path.to_owned(),
                Blob {
                    oid: e.oid.to_owned(),
                    size: blob_size,
                },
            )
            .is_some()
        {
            return Err(GitError::InvalidManifest(format!(
                "duplicate tree path {rel_path}"
            )));
        }
    }
    let raw = blobs
        .remove(profile::MANIFEST_REL_PATH)
        .ok_or_else(|| {
            GitError::InvalidManifest(format!(
                "commit {commit_sha} does not contain .sparkles-git/manifest.json"
            ))
        })?
        .read(repo)?;
    let manifest = profile::parse_and_validate_manifest(&raw, read_options.strict_layout)?;
    let mut graphs = HashMap::new();
    for entry in &manifest.graphs {
        let blob = blobs
            .remove(&entry.path)
            .ok_or_else(|| GitError::InvalidManifest(format!("missing graph {}", entry.path)))?;
        graphs.insert(entry.path.clone(), blob);
    }
    if read_options.strict_layout
        && let Some(path) = blobs.keys().find(|p| p.starts_with("graphs/"))
    {
        return Err(GitError::InvalidManifest(format!("unlisted graph {path}")));
    }
    Ok(ImportTree { manifest, graphs })
}

mod change;
use change::{Blob, ImportTree, NetChange};

fn term_has_blank_node(term: &Term) -> bool {
    match term {
        Term::BlankNode(_) => true,
        // a composite literal can name blank nodes (`cdt:List`, `cdt:Map`)
        Term::Literal(l) => sparkles_core::sparql::cdt::may_name_bnodes(l),
        Term::Triple(t) => {
            matches!(&t.subject, NamedOrBlankNode::BlankNode(_)) || term_has_blank_node(&t.object)
        }
        _ => false,
    }
}

fn quad_has_blank_node(quad: &Quad) -> bool {
    matches!(&quad.subject, NamedOrBlankNode::BlankNode(_))
        || term_has_blank_node(&quad.object)
        || matches!(&quad.graph_name, GraphName::BlankNode(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::profile::{collect_dataset_quads, try_datasets_isomorphic};
    use crate::git::{
        CanonicalSyntax, GitExportMode, GitExportOptions, datasets_isomorphic, export_branch_to_git,
    };
    use crate::store::{Store, StoreOptions};
    use oxrdf::{BlankNode, Literal, NamedNode};
    use std::sync::atomic::AtomicBool;

    fn run_git(dir: &Path, args: &[&str]) -> GitResult<String> {
        GitRepo::open(dir, DEFAULT_GIT_TIMEOUT)?.run_text(args)
    }

    fn open_temp_dataset() -> (tempfile::TempDir, Dataset) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
        (dir, Dataset::from_store(store))
    }

    fn q(s: &str, p: &str, o: &str, g: Option<&str>) -> Quad {
        Quad::new(
            NamedNode::new_unchecked(s),
            NamedNode::new_unchecked(p),
            NamedNode::new_unchecked(o),
            match g {
                Some(iri) => GraphName::NamedNode(NamedNode::new_unchecked(iri)),
                None => GraphName::DefaultGraph,
            },
        )
    }

    #[test]
    fn tracking_branch_name_validation() {
        assert_eq!(
            tracking_branch_name("origin", "main").unwrap(),
            "git/origin/main"
        );
        assert_eq!(
            tracking_branch_name("origin", "refs/heads/main").unwrap(),
            "git/origin/main"
        );
        assert_eq!(
            tracking_branch_name("upstream", "refs/heads/release/v2").unwrap(),
            "git/upstream/release/v2"
        );
        assert_eq!(
            tracking_branch_name("origin", "refs/tags/v1.0").unwrap(),
            "git/origin/tags/v1.0"
        );
        assert!(tracking_branch_name("bad/remote", "main").is_err());
        assert!(tracking_branch_name("origin", "--upload-pack=sh").is_err());
        assert!(tracking_branch_name("origin", "../escape").is_err());
    }

    #[test]
    fn export_then_import_round_trip_preserves_quads_and_cross_graph_bnodes() {
        let (_src_dir, src) = open_temp_dataset();
        let b1 = BlankNode::new_unchecked("shared");
        let g1 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g1"));
        let g2 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g2"));
        src.transaction(|tx| {
            tx.insert(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/o",
                    None,
                )
                .as_ref(),
            )?;
            tx.insert(
                Quad::new(
                    b1.clone(),
                    NamedNode::new_unchecked("http://example.org/label"),
                    Literal::new_simple_literal("node-one"),
                    g1.clone(),
                )
                .as_ref(),
            )?;
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked("http://example.org/root"),
                    NamedNode::new_unchecked("http://example.org/link"),
                    b1.clone(),
                    g2.clone(),
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        let export_report = export_branch_to_git(
            &src,
            repo_dir.path(),
            &GitExportOptions {
                mode: GitExportMode::Commits,
                syntax: CanonicalSyntax::Turtle,
                ..GitExportOptions::default()
            },
        )
        .unwrap();

        let (_dst_dir, dst) = open_temp_dataset();
        let report = dst
            .import_git_ref(
                repo_dir.path(),
                &GitImportOptions {
                    remote: "origin".into(),
                    git_ref: "main".into(),
                    merge_policy: GitMergePolicy::FastForward,
                    ..GitImportOptions::default()
                },
            )
            .unwrap();

        assert_eq!(report.git_sha, export_report.head_git_sha);
        assert_eq!(report.tracking_branch, "git/origin/main");
        assert!(report.branch_created);
        assert!(!report.already_imported);
        assert_eq!(report.quads_inserted, 3);
        assert_eq!(report.quads_deleted, 0);
        let merge = report.merge.expect("fast-forward merge");
        assert!(merge.merged);
        assert!(merge.fast_forward);

        let src_quads = collect_dataset_quads(&src).unwrap();
        let dst_main_quads = collect_dataset_quads(&dst).unwrap();
        let dst_track_quads =
            collect_dataset_quads(&dst.branch("git/origin/main").unwrap()).unwrap();
        assert!(datasets_isomorphic(src_quads.clone(), dst_main_quads));
        assert!(datasets_isomorphic(src_quads, dst_track_quads));

        // Re-importing the exact same SHA is an idempotent no-op.
        let second = dst
            .import_git_ref(
                repo_dir.path(),
                &GitImportOptions {
                    remote: "origin".into(),
                    git_ref: "main".into(),
                    merge_policy: GitMergePolicy::FastForward,
                    ..GitImportOptions::default()
                },
            )
            .unwrap();
        assert!(!second.branch_created);
        assert!(second.already_imported);
        assert_eq!(second.quads_inserted, 0);
        assert_eq!(second.quads_deleted, 0);
        assert!(second.merge.unwrap().up_to_date);
    }

    #[test]
    fn incremental_net_change_and_merge_policies() {
        let (_src_dir, src) = open_temp_dataset();
        src.transaction(|tx| {
            tx.insert(
                q(
                    "http://example.org/a",
                    "http://example.org/p",
                    "http://example.org/1",
                    None,
                )
                .as_ref(),
            )?;
            tx.insert(
                q(
                    "http://example.org/b",
                    "http://example.org/p",
                    "http://example.org/2",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo_dir.path(), &GitExportOptions::default()).unwrap();

        let (_dst_dir, dst) = open_temp_dataset();
        dst.import_git_ref(
            repo_dir.path(),
            &GitImportOptions {
                remote: "origin".into(),
                git_ref: "main".into(),
                merge_policy: GitMergePolicy::FastForward,
                ..GitImportOptions::default()
            },
        )
        .unwrap();

        // Advance src: remove b, add c.
        src.transaction(|tx| {
            tx.remove(
                q(
                    "http://example.org/b",
                    "http://example.org/p",
                    "http://example.org/2",
                    None,
                )
                .as_ref(),
            )?;
            tx.insert(
                q(
                    "http://example.org/c",
                    "http://example.org/p",
                    "http://example.org/3",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
        export_branch_to_git(&src, repo_dir.path(), &GitExportOptions::default()).unwrap();

        // Concurrently mutate dst main on a non-conflicting subject d.
        dst.transaction(|tx| {
            tx.insert(
                q(
                    "http://example.org/d",
                    "http://example.org/p",
                    "http://example.org/4",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();

        // FastForward must refuse because main diverged.
        let ff_err = dst
            .import_git_ref(
                repo_dir.path(),
                &GitImportOptions {
                    remote: "origin".into(),
                    git_ref: "main".into(),
                    merge_policy: GitMergePolicy::FastForward,
                    ..GitImportOptions::default()
                },
            )
            .unwrap_err();
        assert!(
            ff_err.to_string().contains("fast-forward") || ff_err.code() == "not-fast-forward",
            "unexpected error: {ff_err}"
        );

        // Merge policy performs an F09 three-way merge preserving both sides' changes!
        let merged = dst
            .import_git_ref(
                repo_dir.path(),
                &GitImportOptions {
                    remote: "origin".into(),
                    git_ref: "main".into(),
                    merge_policy: GitMergePolicy::Merge,
                    ..GitImportOptions::default()
                },
            )
            .unwrap();
        let m = merged.merge.unwrap();
        assert!(m.merged);
        assert!(!m.fast_forward);

        let final_quads: HashSet<Quad> = collect_dataset_quads(&dst).unwrap().into_iter().collect();
        assert!(final_quads.contains(&q(
            "http://example.org/a",
            "http://example.org/p",
            "http://example.org/1",
            None
        )));
        assert!(!final_quads.contains(&q(
            "http://example.org/b",
            "http://example.org/p",
            "http://example.org/2",
            None
        )));
        assert!(final_quads.contains(&q(
            "http://example.org/c",
            "http://example.org/p",
            "http://example.org/3",
            None
        )));
        assert!(final_quads.contains(&q(
            "http://example.org/d",
            "http://example.org/p",
            "http://example.org/4",
            None
        )));
    }

    #[test]
    fn refuses_unknown_manifest_version() {
        let (_src_dir, src) = open_temp_dataset();
        src.transaction(|tx| {
            tx.insert(
                q(
                    "http://example.org/a",
                    "http://example.org/p",
                    "http://example.org/1",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo_dir.path(), &GitExportOptions::default()).unwrap();

        // Tamper manifest format_version to 99 and commit in git.
        let manifest_path = repo_dir.path().join(".sparkles-git/manifest.json");
        let text = fs::read_to_string(&manifest_path).unwrap();
        let updated = text.replacen("\"format_version\": 1", "\"format_version\": 99", 1);
        fs::write(&manifest_path, updated).unwrap();
        run_git(repo_dir.path(), &["add", ".sparkles-git/manifest.json"]).unwrap();
        run_git(
            repo_dir.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--no-gpg-sign",
                "-m",
                "bump format version",
            ],
        )
        .unwrap();

        let (_dst_dir, dst) = open_temp_dataset();
        let err = import_git_ref(
            &dst,
            repo_dir.path(),
            &GitImportOptions {
                remote: "origin".into(),
                git_ref: "main".into(),
                merge_policy: GitMergePolicy::None,
                ..GitImportOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "unsupported-format-version");
    }

    #[test]
    fn merge_conflict_fails_by_default_and_resolves_with_on_conflict_theirs() {
        let (_src_dir, src) = open_temp_dataset();
        src.transaction(|tx| {
            tx.insert(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/base",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo_dir.path(), &GitExportOptions::default()).unwrap();

        let (_dst_dir, dst) = open_temp_dataset();
        dst.import_git_ref(
            repo_dir.path(),
            &GitImportOptions {
                remote: "origin".into(),
                git_ref: "main".into(),
                merge_policy: GitMergePolicy::FastForward,
                ..GitImportOptions::default()
            },
        )
        .unwrap();

        // Both sides edit the same (s, p) cell to different values.
        src.transaction(|tx| {
            tx.remove(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/base",
                    None,
                )
                .as_ref(),
            )?;
            tx.insert(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/theirs",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
        export_branch_to_git(&src, repo_dir.path(), &GitExportOptions::default()).unwrap();

        dst.transaction(|tx| {
            tx.remove(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/base",
                    None,
                )
                .as_ref(),
            )?;
            tx.insert(
                q(
                    "http://example.org/s",
                    "http://example.org/p",
                    "http://example.org/ours",
                    None,
                )
                .as_ref(),
            )?;
            Ok(())
        })
        .unwrap();

        // Default Merge policy (on_conflict = None) returns merge-conflict.
        let conflict_err = import_git_ref(
            &dst,
            repo_dir.path(),
            &GitImportOptions {
                remote: "origin".into(),
                git_ref: "main".into(),
                merge_policy: GitMergePolicy::Merge,
                on_conflict: None,
                ..GitImportOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(conflict_err.code(), "merge-conflict");

        // With on_conflict = Some(Take::Theirs), merge succeeds taking git's value.
        let resolved = import_git_ref(
            &dst,
            repo_dir.path(),
            &GitImportOptions {
                remote: "origin".into(),
                git_ref: "main".into(),
                merge_policy: GitMergePolicy::Merge,
                on_conflict: Some(Take::Theirs),
                ..GitImportOptions::default()
            },
        )
        .unwrap();
        let m = resolved.merge.unwrap();
        assert!(m.merged);
        assert!(m.conflicts_found >= 1);
        assert_eq!(m.conflicts_found, m.conflicts_resolved);
        let final_quads: HashSet<Quad> = collect_dataset_quads(&dst).unwrap().into_iter().collect();
        assert!(final_quads.contains(&q(
            "http://example.org/s",
            "http://example.org/p",
            "http://example.org/theirs",
            None
        )));
        assert!(!final_quads.contains(&q(
            "http://example.org/s",
            "http://example.org/p",
            "http://example.org/ours",
            None
        )));
    }

    fn ground(s: &str, o: &str) -> Quad {
        q(s, "http://example.org/p", o, None)
    }

    fn insert_all(ds: &Dataset, quads: &[Quad]) {
        ds.transaction(|tx| {
            for x in quads {
                tx.insert(x.as_ref())?;
            }
            Ok(())
        })
        .unwrap();
    }

    fn remove_all(ds: &Dataset, quads: &[Quad]) {
        ds.transaction(|tx| {
            for x in quads {
                tx.remove(x.as_ref())?;
            }
            Ok(())
        })
        .unwrap();
    }

    fn ff_opts() -> GitImportOptions {
        GitImportOptions {
            remote: "origin".into(),
            git_ref: "main".into(),
            merge_policy: GitMergePolicy::FastForward,
            ..GitImportOptions::default()
        }
    }

    /// Sol 6: two distinct Git pushes with no target writes both fast-forward.
    #[test]
    fn r1_fast_forward_twice_on_pristine_target() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let second = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(second.merge.unwrap().merged);
        insert_all(
            &src,
            &[ground("http://example.org/c", "http://example.org/3")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let third = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(third.merge.unwrap().merged);
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src).unwrap(),
            collect_dataset_quads(&dst).unwrap()
        ));
    }

    /// Pure F09: a branch merged by fast-forward, advanced, and merged again with
    /// `ff_only` is refused, which the importer's fast-forward policy works around.
    #[test]
    fn r1_pure_f09_refuses_a_second_ff_only_merge() {
        let (_d, dst) = open_temp_dataset();
        dst.create_branch("dev", &BranchOptions::default()).unwrap();
        let dev = dst.branch("dev").unwrap();
        insert_all(
            &dev,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        let only = MergeOptions {
            ff_only: true,
            ..MergeOptions::default()
        };
        dst.merge("dev", MAIN, &only).unwrap();
        insert_all(
            &dev,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        // F09 records the first fast-forward as a merge commit, so it refuses the second
        let second = dst.merge("dev", MAIN, &only).unwrap_err();
        assert!(second.to_string().contains("fast-forward"), "{second}");
    }

    /// Opus P1-5: a first import into a populated target keeps the target's own data.
    #[test]
    fn r1_first_import_keeps_populated_target_data() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        let local = ground("http://example.org/local", "http://example.org/keep");
        insert_all(&dst, std::slice::from_ref(&local));
        // the target has data of its own, so it is not a fast-forward
        let err = dst.import_git_ref(repo.path(), &ff_opts()).unwrap_err();
        assert_eq!(err.code(), "not-fast-forward", "{err}");
        assert_eq!(quad_set(&dst), HashSet::from([local.clone()]));
        let merge = GitImportOptions {
            merge_policy: GitMergePolicy::Merge,
            ..ff_opts()
        };
        let r = dst.import_git_ref(repo.path(), &merge).unwrap();
        assert!(r.merge.is_some_and(|m| m.merged));
        assert_eq!(
            quad_set(&dst),
            HashSet::from([
                local,
                ground("http://example.org/a", "http://example.org/1")
            ])
        );
    }

    /// Commit 0 of a populated dataset is readable and empty, the tracking branches' base.
    #[test]
    fn r1_genesis_commit_is_readable_and_empty() {
        let (_d, dst) = open_temp_dataset();
        assert_eq!(dst.store().head_commit().seq, 0);
        insert_all(
            &dst,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        dst.create_branch(
            "genesis",
            &BranchOptions {
                at: crate::history::At::Commit(0),
                ..BranchOptions::default()
            },
        )
        .unwrap();
        assert!(
            collect_dataset_quads(&dst.branch("genesis").unwrap())
                .unwrap()
                .is_empty()
        );
    }

    /// Sol 9 and Opus P1-6: a composite literal linked to a direct blank node stays
    /// linked after a re-import forced by an unrelated ground change.
    #[test]
    fn r1_composite_literal_link_survives_ground_change() {
        let (_s, src) = open_temp_dataset();
        let g1 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g1"));
        let g2 = GraphName::NamedNode(NamedNode::new_unchecked("http://example.org/g2"));
        src.transaction(|tx| {
            tx.insert(
                Quad::new(
                    BlankNode::new_unchecked("x"),
                    NamedNode::new_unchecked("http://example.org/label"),
                    Literal::new_simple_literal("x"),
                    g1.clone(),
                )
                .as_ref(),
            )?;
            tx.insert(
                Quad::new(
                    NamedNode::new_unchecked("http://example.org/holder"),
                    NamedNode::new_unchecked("http://example.org/list"),
                    Literal::new_typed_literal(
                        "[_:x]",
                        NamedNode::new_unchecked(sparkles_core::sparql::cdt::LIST),
                    ),
                    g2.clone(),
                )
                .as_ref(),
            )?;
            tx.insert(ground("http://example.org/a", "http://example.org/1").as_ref())?;
            Ok(())
        })
        .unwrap();
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        let none = GitImportOptions {
            merge_policy: GitMergePolicy::None,
            ..ff_opts()
        };
        dst.import_git_ref(repo.path(), &none).unwrap();
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        dst.import_git_ref(repo.path(), &none).unwrap();
        let tracking = collect_dataset_quads(&dst.branch("git/origin/main").unwrap()).unwrap();
        assert!(
            try_datasets_isomorphic(collect_dataset_quads(&src).unwrap(), tracking).unwrap(),
            "the composite literal no longer names the stored blank node"
        );
    }

    /// Sol 12: prefix removals and rebinds reach the tracking branch, and a repeat
    /// import is a no-op.
    #[test]
    fn r1_prefix_removal_and_rebind_apply() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        src.set_prefix("ex", "http://example.org/").unwrap();
        src.set_prefix("old", "http://old.example/").unwrap();
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        let none = GitImportOptions {
            merge_policy: GitMergePolicy::None,
            ..ff_opts()
        };
        dst.import_git_ref(repo.path(), &none).unwrap();
        src.remove_prefix("old").unwrap();
        src.remove_prefix("ex").unwrap();
        src.set_prefix("ex", "http://example.com/").unwrap();
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        dst.import_git_ref(repo.path(), &none).unwrap();
        let tracking = dst.branch("git/origin/main").unwrap();
        assert_eq!(tracking.prefixes(), src.prefixes());
        let again = dst.import_git_ref(repo.path(), &none).unwrap();
        assert!(again.already_imported);
    }

    /// Sol 13 and Opus P2-4: distinct refs never share a tracking branch.
    #[test]
    fn r1_distinct_refs_map_to_distinct_tracking_branches() {
        let a = tracking_branch_name("origin", "refs/heads/tags/v1").unwrap();
        let b = tracking_branch_name("origin", "refs/tags/v1").unwrap();
        assert_ne!(a, b);
    }

    /// New finding: tracking names stay within the 64 bytes `branch.json` allows, and
    /// only the importer creates names under `git/`.
    #[test]
    fn r1_tracking_names_are_bounded_and_reserved() {
        assert!(tracking_branch_name("origin", &"a".repeat(60)).is_err());
        assert!(!crate::branch::valid_name(&format!(
            "git/origin/{}",
            "a".repeat(60)
        )));
        let (_d, dst) = open_temp_dataset();
        let err = dst
            .create_branch("git/origin/main", &BranchOptions::default())
            .unwrap_err();
        assert!(err.to_string().contains("reserved"), "{err}");
        dst.create_branch("plain", &BranchOptions::default())
            .unwrap();
        assert!(
            dst.store()
                .rename_branch("plain", "git/origin/main")
                .is_err()
        );
    }

    fn exported_repo(quads: &[Quad]) -> (tempfile::TempDir, Dataset, tempfile::TempDir) {
        let (s, src) = open_temp_dataset();
        insert_all(&src, quads);
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        (s, src, repo)
    }

    #[test]
    fn compaction_between_comparison_and_write_retries_raw_deletions() {
        let removed = ground("urn:removed", "urn:old");
        let kept = ground("urn:kept", "urn:value");
        let (_s, src, repo) = exported_repo(&[kept.clone(), removed.clone()]);
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &Default::default())
            .unwrap();
        let tracking = dst.branch("git/origin/main").unwrap();
        remove_all(&src, &[removed]);
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let compact = tracking.clone();
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&attempts);
        let opts = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                if stage == GitImportStage::TrackingCommit
                    && seen.fetch_add(1, Ordering::SeqCst) == 0
                {
                    let before = compact.snapshot();
                    compact.store().compact()?;
                    let after = compact.snapshot();
                    assert_eq!(before.commit, after.commit);
                    assert!(!Arc::ptr_eq(&before.generation, &after.generation));
                }
                Ok(())
            }))),
            ..Default::default()
        };
        let report = dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(report.quads_deleted, 1);
        assert_eq!(quad_set(&tracking), HashSet::from([kept]));
        assert!(
            dst.import_git_ref(repo.path(), &opts)
                .unwrap()
                .already_imported
        );
    }

    #[test]
    fn first_import_refuses_an_over_budget_blank_component_before_creating_a_branch() {
        let (_s, _src, repo) = exported_repo(&[ground("urn:s", "urn:o")]);
        let mut manifest = profile::verify_git_tree(repo.path()).unwrap().manifest;
        let n = profile::DEFAULT_MAX_AMBIGUOUS_GROUP + 1;
        let data: String = (1..=n)
            .map(|i| format!("_:c14n0 <urn:edge> _:c14n{i} .\n"))
            .collect();
        let graph = &mut manifest.graphs[0];
        graph.quads = n as u64;
        graph.sha256 = profile::sha256_hex(data.as_bytes());
        fs::write(repo.path().join(&graph.path), data).unwrap();
        fs::write(
            repo.path().join(profile::MANIFEST_REL_PATH),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-am",
                "ambiguous component",
                "--no-gpg-sign",
            ],
        )
        .unwrap();
        let (_d, dst) = open_temp_dataset();
        let err = dst
            .import_git_ref(repo.path(), &Default::default())
            .unwrap_err();
        assert!(
            err.to_string().contains("canonicalization budget exceeded"),
            "{err}"
        );
        assert!(dst.branch_info("git/origin/main").is_err());
    }

    #[test]
    fn a_ground_edit_skips_linked_blobs_and_unchanged_blank_partitions() {
        let b = BlankNode::new_unchecked("shared");
        let (_s, src, repo) = exported_repo(&[
            Quad::new(
                b.clone(),
                NamedNode::new_unchecked("urn:p"),
                NamedNode::new_unchecked("urn:o"),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                NamedNode::new_unchecked("urn:s"),
                NamedNode::new_unchecked("urn:p"),
                b,
                NamedNode::new_unchecked("urn:other"),
            ),
        ]);
        let (_d, dst) = open_temp_dataset();
        let opts = GitImportOptions::default();
        dst.import_git_ref(repo.path(), &opts).unwrap();
        let tracking = dst.branch("git/origin/main").unwrap();
        let before = quad_set(&tracking);
        let added = ground("urn:new", "urn:value");
        insert_all(&src, std::slice::from_ref(&added));
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        GRAPH_READS.set(0);
        CANONICALIZATIONS.set(0);
        let report = dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!((report.quads_inserted, report.quads_deleted), (1, 0));
        assert_eq!(GRAPH_READS.replace(0), 1);
        assert_eq!(CANONICALIZATIONS.replace(0), 0);
        assert_eq!(
            quad_set(&tracking),
            before.into_iter().chain([added]).collect()
        );

        // The same unchanged blob must also participate in a real change
        // to the connected component, without breaking its shared node.
        let removed: Vec<_> = quad_set(&src)
            .into_iter()
            .filter(|q| matches!(q.subject, NamedOrBlankNode::BlankNode(_)))
            .collect();
        remove_all(&src, &removed);
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(GRAPH_READS.replace(0), 1);
        assert!(datasets_isomorphic(quad_set(&src), quad_set(&tracking)));
    }

    #[test]
    fn only_changed_graph_blobs_are_read_and_stale_digests_fail_closed() {
        let (_s, src, repo) = exported_repo(&[
            ground("urn:default", "urn:value"),
            q("urn:s", "urn:p", "urn:o", Some("urn:other")),
        ]);
        let (_d, dst) = open_temp_dataset();
        let mut opts = GitImportOptions {
            merge_policy: GitMergePolicy::None,
            ..ff_opts()
        };
        GRAPH_READS.set(0);
        dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(GRAPH_READS.replace(0), 2);
        dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(GRAPH_READS.replace(0), 0);
        insert_all(&src, &[ground("urn:new", "urn:value")]);
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let report = dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!((report.quads_inserted, report.quads_deleted), (1, 0));
        assert_eq!(GRAPH_READS.replace(0), 1);
        opts.read_options.max_quads = 2;
        assert!(dst.import_git_ref(repo.path(), &opts).is_err());
        opts.read_options = ReadOptions::default();
        let manifest = profile::verify_git_tree(repo.path()).unwrap().manifest;
        let path = &manifest.graphs[0].path;
        fs::write(repo.path().join(path), "<urn:s> <urn:p> <urn:corrupt> .\n").unwrap();
        run_git(repo.path(), &["add", path]).unwrap();
        run_git(
            repo.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--no-gpg-sign",
                "-m",
                "stale checksum",
            ],
        )
        .unwrap();
        assert!(
            dst.import_git_ref(repo.path(), &opts)
                .unwrap_err()
                .to_string()
                .contains("checksum mismatch")
        );
        let (_new, fresh) = open_temp_dataset();
        assert!(fresh.import_git_ref(repo.path(), &opts).is_err());
        assert!(fresh.branch_info("git/origin/main").is_err());
    }

    /// Sol 5: an import interrupted between the tracking commit and the merge finishes
    /// the merge on retry, and a write to the tracking branch is undone by the next
    /// import (Sol 7).
    #[test]
    fn r1_interrupted_stages_and_tracking_writes_reconcile() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, src, repo) = exported_repo(std::slice::from_ref(&a));
        let (_d, dst) = open_temp_dataset();
        let stop_at_merge = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(|stage| {
                if stage == GitImportStage::Merge {
                    Err(GitError::Aborted("lease lost".into()))
                } else {
                    Ok(())
                }
            }))),
            ..ff_opts()
        };
        let err = dst.import_git_ref(repo.path(), &stop_at_merge).unwrap_err();
        assert!(err.to_string().contains("lease lost"), "{err}");
        assert!(collect_dataset_quads(&dst).unwrap().is_empty());
        let retry = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(retry.already_imported);
        assert!(retry.merge.unwrap().merged);
        let stray = ground("http://example.org/stray", "http://example.org/x");
        insert_all(
            &dst.branch("git/origin/main").unwrap(),
            std::slice::from_ref(&stray),
        );
        remove_all(
            &dst.branch("git/origin/main").unwrap(),
            std::slice::from_ref(&a),
        );
        let none = GitImportOptions {
            merge_policy: GitMergePolicy::None,
            ..ff_opts()
        };
        let fixed = dst.import_git_ref(repo.path(), &none).unwrap();
        assert_eq!((fixed.quads_inserted, fixed.quads_deleted), (1, 1));
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src).unwrap(),
            collect_dataset_quads(&dst.branch("git/origin/main").unwrap()).unwrap()
        ));
        let stopped = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(|_| {
                Err(GitError::Aborted("cancelled".into()))
            }))),
            ..none
        };
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let head = dst
            .branch("git/origin/main")
            .unwrap()
            .store()
            .head_commit()
            .seq;
        let err = import_git_ref(&dst, repo.path(), &stopped).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert_eq!(
            dst.branch("git/origin/main")
                .unwrap()
                .store()
                .head_commit()
                .seq,
            head
        );
    }

    /// A directory inside an enclosing repository and a stalled command are refused.
    #[test]
    fn r1_repository_shape_and_deadline_refusals() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let (_d, dst) = open_temp_dataset();
        let inner = repo.path().join("sub");
        fs::create_dir_all(&inner).unwrap();
        let err = dst.import_git_ref(&inner, &ff_opts()).unwrap_err();
        assert!(err.to_string().contains("top level"), "{err}");

        let fast = GitImportOptions {
            git_timeout: Duration::from_nanos(1),
            ..ff_opts()
        };
        let err = import_git_ref(&dst, repo.path(), &fast).unwrap_err();
        assert_eq!(err.code(), "timeout", "{err}");

        // a tree with more entries than the cap is refused before any write
        let capped = GitImportOptions {
            max_tree_entries: 1,
            ..ff_opts()
        };
        let err = import_git_ref(&dst, repo.path(), &capped).unwrap_err();
        assert_eq!(err.code(), "invalid-manifest", "{err}");
        assert!(err.to_string().contains("more than 1 entries"), "{err}");
        assert!(
            dst.branch_info(&tracking_branch_name("origin", "refs/heads/main").unwrap())
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn empty_manifest_beside_a_graphs_symlink_is_refused() {
        let (_d, dst) = open_temp_dataset();
        let (_e, empty) = open_temp_dataset();
        let repo2 = tempfile::tempdir().unwrap();
        export_branch_to_git(&empty, repo2.path(), &GitExportOptions::default()).unwrap();
        let _ = fs::remove_dir_all(repo2.path().join("graphs"));
        std::os::unix::fs::symlink("/etc", repo2.path().join("graphs")).unwrap();
        run_git(repo2.path(), &["add", "-A"]).unwrap();
        run_git(
            repo2.path(),
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.org",
                "commit",
                "--no-gpg-sign",
                "-q",
                "-m",
                "link",
            ],
        )
        .unwrap();
        let err = import_git_ref(&dst, repo2.path(), &ff_opts()).unwrap_err();
        assert_eq!(err.code(), "unsafe-path", "{err}");
    }

    /// Sol 8: a fetch writes a private ref that is gone afterwards, and never `FETCH_HEAD`.
    #[test]
    fn r1_fetch_uses_a_private_ref() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, src, upstream) = exported_repo(std::slice::from_ref(&a));
        let local = tempfile::tempdir().unwrap();
        run_git(upstream.path(), &["rev-parse", "HEAD"]).unwrap();
        let status = Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(local.path())
            .status()
            .unwrap();
        assert!(status.success());
        let (_d, dst) = open_temp_dataset();
        let opts = GitImportOptions {
            fetch_remote: Some(upstream.path().to_string_lossy().into_owned()),
            ..ff_opts()
        };
        dst.import_git_ref(local.path(), &opts).unwrap();
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src).unwrap(),
            collect_dataset_quads(&dst).unwrap()
        ));
        let refs = run_git(local.path(), &["for-each-ref", "--format=%(refname)"]).unwrap();
        assert!(!refs.contains(FETCH_REF_PREFIX), "{refs}");
        assert!(!local.path().join("FETCH_HEAD").exists());
    }

    /// Sol 7: the merge takes exactly the tracking head the import wrote. A write to the
    /// tracking branch after the import's commit is refused at the merge, not merged.
    #[test]
    fn r1_merge_is_bound_to_the_imported_tracking_head() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let (_d, dst) = open_temp_dataset();
        let handle = dst.clone();
        let stray = ground("http://example.org/stray", "http://example.org/x");
        let stray_in_hook = stray.clone();
        let opts = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                if stage == GitImportStage::Merge {
                    insert_all(
                        &handle.branch("git/origin/main").unwrap(),
                        std::slice::from_ref(&stray_in_hook),
                    );
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let err = dst.import_git_ref(repo.path(), &opts).unwrap_err();
        assert!(err.to_string().contains("head"), "{err}");
        let main: HashSet<Quad> = collect_dataset_quads(&dst).unwrap().into_iter().collect();
        assert!(!main.contains(&stray));
    }

    fn exported(quads: &[Quad], repo: &Path) {
        let (_s, src) = open_temp_dataset();
        insert_all(&src, quads);
        export_branch_to_git(&src, repo, &GitExportOptions::default()).unwrap();
    }

    fn quad_set(ds: &Dataset) -> HashSet<Quad> {
        collect_dataset_quads(ds).unwrap().into_iter().collect()
    }

    #[test]
    fn populated_clone_refuses_fast_forward_before_staging_fork_keys() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("urn:s1", "urn:a"), ground("urn:s2", "urn:b")],
        );
        let out = tempfile::tempdir().unwrap();
        let dir = out.path().join("clone");
        src.store().clone_to(&dir, &Default::default()).unwrap();
        let dst = Dataset::from_store(Store::open(&dir, StoreOptions::default()).unwrap());
        let (_r, _upstream, repo) = exported_repo(&[ground("urn:s3", "urn:c")]);
        dst.import_git_ref(repo.path(), &Default::default())
            .unwrap();
        let result = dst.merge(
            "git/origin/main",
            MAIN,
            &MergeOptions {
                require_unchanged_target: true,
                max_quads: 1,
                ..Default::default()
            },
        );
        assert!(matches!(result, Err(crate::Error::Branch(e)) if e.code == "not-fast-forward"));
    }

    #[test]
    fn clone_starts_empty_and_only_merges_repository_deletions() {
        let local = ground("http://example.org/local", "http://example.org/keep");
        let git = ground("http://example.org/git", "http://example.org/1");
        let (_s, src) = open_temp_dataset();
        insert_all(&src, std::slice::from_ref(&local));
        fs::write(src.store().root().unwrap().join("git-sync.json"), "{}").unwrap();
        let (_r, upstream, repo) = exported_repo(std::slice::from_ref(&git));
        let out = tempfile::tempdir().unwrap();
        let clone_dir = out.path().join("clone");
        src.store()
            .clone_to(&clone_dir, &crate::store::CloneOptions::default())
            .unwrap();
        assert!(!clone_dir.join("git-sync.json").exists());
        let clone = Dataset::from_store(Store::open(&clone_dir, StoreOptions::default()).unwrap());
        assert_eq!(clone.store().head_commit().seq, 0);
        clone
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        assert_eq!(
            clone
                .import_git_ref(repo.path(), &ff_opts())
                .unwrap_err()
                .code(),
            "not-fast-forward"
        );
        let tracking = clone.branch("git/origin/main").unwrap();
        assert_eq!(quad_set(&tracking), HashSet::from([git.clone()]));
        let opts = GitImportOptions {
            merge_policy: GitMergePolicy::Merge,
            ..ff_opts()
        };
        for target in [MAIN, "dev"] {
            let mut o = opts.clone();
            o.target_branch = Some(target.into());
            let report = clone.import_git_ref(repo.path(), &o).unwrap();
            assert!(report.already_imported);
            assert_eq!(
                quad_set(&clone.branch(target).unwrap()),
                HashSet::from([local.clone(), git.clone()])
            );
        }
        remove_all(&upstream, &[git]);
        export_branch_to_git(&upstream, repo.path(), &GitExportOptions::default()).unwrap();
        clone.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&clone), HashSet::from([local]));
        assert!(quad_set(&tracking).is_empty());
    }

    /// A target branch forked from a populated `main` of an ordinary dataset starts at
    /// its empty genesis, so the import adds and keeps the target's data.
    #[test]
    fn r2_a_branch_target_of_an_ordinary_dataset_keeps_its_data() {
        let local = ground("http://example.org/local", "http://example.org/keep");
        let git = ground("http://example.org/git", "http://example.org/1");
        let repo = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&git), repo.path());
        let (_d, dst) = open_temp_dataset();
        insert_all(&dst, std::slice::from_ref(&local));
        dst.create_branch("dev", &BranchOptions::default()).unwrap();
        let opts = GitImportOptions {
            merge_policy: GitMergePolicy::Merge,
            target_branch: Some("dev".into()),
            ..ff_opts()
        };
        dst.import_git_ref(repo.path(), &opts).unwrap();
        assert_eq!(
            quad_set(&dst.branch("dev").unwrap()),
            HashSet::from([local, git])
        );
    }

    /// Astra r2 4: with `require_configured_remote`, a fetch name that is not a remote of
    /// the repository is refused even when a directory of that name holds a repository.
    #[test]
    fn r2_an_unconfigured_fetch_name_is_refused() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let nested = repo.path().join("evil");
        fs::create_dir_all(&nested).unwrap();
        exported(
            &[ground("http://example.org/evil", "http://example.org/1")],
            &nested,
        );
        let (_d, dst) = open_temp_dataset();
        let opts = GitImportOptions {
            fetch_remote: Some("evil".into()),
            require_configured_remote: true,
            ..ff_opts()
        };
        let err = import_git_ref(&dst, repo.path(), &opts).unwrap_err();
        assert_eq!(err.code(), "invalid-config", "{err}");
        assert!(err.to_string().contains("not a remote configured"), "{err}");
        assert!(dst.branch_info("git/origin/main").is_err());
        // a configured remote of the same name is what the fetch then uses
        let upstream = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&a), upstream.path());
        run_git(
            repo.path(),
            &["remote", "add", "evil", upstream.path().to_str().unwrap()],
        )
        .unwrap();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a]));
    }

    /// Astra r2 5: a transport helper that leaves a process holding git's output open
    /// does not hold the import past its deadline, and the process is stopped.
    #[cfg(unix)]
    #[test]
    fn r2_a_helper_holding_output_is_stopped_at_the_deadline() {
        use std::os::unix::fs::PermissionsExt;
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let tools = tempfile::tempdir().unwrap();
        let pidfile = tools.path().join("sleeper.pid");
        let script = tools.path().join("ssh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 60 &\necho $! > {}\nexit 1\n",
                pidfile.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        run_git(
            repo.path(),
            &["remote", "add", "far", "ssh://example.invalid/r"],
        )
        .unwrap();
        run_git(
            repo.path(),
            &["config", "core.sshCommand", script.to_str().unwrap()],
        )
        .unwrap();
        let path = repo.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (_d, dst) = open_temp_dataset();
            let opts = GitImportOptions {
                fetch_remote: Some("far".into()),
                require_configured_remote: true,
                git_timeout: Duration::from_secs(2),
                ..ff_opts()
            };
            let started = Instant::now();
            let r = import_git_ref(&dst, &path, &opts).map(|_| ());
            let _ = tx.send((r, started.elapsed()));
        });
        let (r, took) = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the import returned within its deadline");
        let err = r.unwrap_err();
        assert_eq!(err.code(), "timeout", "{err}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        let pid: i32 = fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone = (0..100).any(|_| {
            // SAFETY: signal 0 only probes whether `pid` exists without delivering a signal.
            let dead = unsafe { libc::kill(pid, 0) } != 0;
            if !dead {
                std::thread::sleep(Duration::from_millis(20));
            }
            dead
        });
        assert!(gone, "the helper's process {pid} still runs");
    }

    /// Astra r2 15: output over the cap is refused even when the process exits at once.
    #[cfg(unix)]
    #[test]
    fn r2_over_cap_output_of_a_fast_exit_is_refused() {
        for _ in 0..20 {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "head -c 5000 /dev/zero"]);
            let err = run_bounded(cmd, &["show"], 100, Duration::from_secs(10), None).unwrap_err();
            assert_eq!(err.code(), "invalid-manifest", "{err}");
        }
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf abc"]);
        assert_eq!(
            run_bounded(cmd, &["show"], 100, Duration::from_secs(10), None).unwrap(),
            b"abc"
        );
    }

    /// Astra r2 6: a cancelled run creates no tracking branch, even for an empty tree
    /// under policy `none`, and the hook runs between the git phases.
    #[test]
    fn r2_a_cancelled_run_creates_no_tracking_branch() {
        let (_s, _src, repo) = exported_repo(&[]);
        let (_d, dst) = open_temp_dataset();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let opts = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                log.lock().push(stage);
                if stage == GitImportStage::TrackingBranch {
                    return Err(GitError::Aborted("cancelled".into()));
                }
                Ok(())
            }))),
            ..GitImportOptions::default()
        };
        let err = import_git_ref(&dst, repo.path(), &opts).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert_eq!(
            *seen.lock(),
            [
                GitImportStage::Prepare,
                GitImportStage::Prepare,
                GitImportStage::TrackingBranch
            ]
        );
        assert!(dst.branch_info("git/origin/main").is_err());
    }

    /// Astra r2 7: a retry after a large shrink was interrupted before its merge still
    /// fast-forwards the pristine target.
    #[test]
    fn r2_a_retry_after_a_shrink_fast_forwards() {
        let many: Vec<Quad> = (0..100)
            .map(|i| ground(&format!("http://example.org/s{i}"), "http://example.org/1"))
            .collect();
        let (_s, src, repo) = exported_repo(&many);
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert_eq!(quad_set(&dst).len(), 100);
        remove_all(&src, &many[1..]);
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let interrupted = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(|stage| {
                if stage == GitImportStage::Merge {
                    return Err(GitError::Aborted("lease lost".into()));
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        assert_eq!(
            dst.import_git_ref(repo.path(), &interrupted)
                .unwrap_err()
                .code(),
            "aborted"
        );
        let r = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(r.merge.is_some_and(|m| m.merged));
        assert_eq!(quad_set(&dst), many[..1].iter().cloned().collect());
    }

    /// Fast-forwards keep working when the tree holds blank nodes.
    #[test]
    fn r2_fast_forwards_with_blank_nodes() {
        let b = Quad::new(
            BlankNode::new_unchecked("b"),
            NamedNode::new_unchecked("http://example.org/p"),
            NamedNode::new_unchecked("http://example.org/o"),
            GraphName::DefaultGraph,
        );
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[b, ground("http://example.org/a", "http://example.org/1")],
        );
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        for i in 2..4 {
            insert_all(
                &src,
                &[ground(
                    &format!("http://example.org/n{i}"),
                    "http://example.org/1",
                )],
            );
            export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
            let r = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
            assert!(r.merge.is_some_and(|m| m.merged), "import {i}");
        }
        assert!(datasets_isomorphic(
            collect_dataset_quads(&src).unwrap(),
            collect_dataset_quads(&dst).unwrap()
        ));
    }

    /// Astra r2 8 and r3 7: the merge resolves its target once, under its own writer, so a
    /// target replaced right before the merge by a branch with data of its own at the
    /// same sequence is judged by that branch's quads, and the fast-forward stops.
    #[test]
    fn r2_a_replaced_target_at_the_same_sequence_is_not_merged() {
        let (_d, dst) = open_temp_dataset();
        dst.create_branch("dev", &BranchOptions::default()).unwrap();
        dst.create_branch("other", &BranchOptions::default())
            .unwrap();
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, src, repo) = exported_repo(std::slice::from_ref(&a));
        let opts = GitImportOptions {
            target_branch: Some("dev".into()),
            ..ff_opts()
        };
        dst.import_git_ref(repo.path(), &opts).unwrap();
        let own = ground("http://example.org/own", "http://example.org/1");
        insert_all(&dst.branch("other").unwrap(), std::slice::from_ref(&own));
        let dev_seq = dst.branch("dev").unwrap().head_commit().seq;
        assert_eq!(dst.branch("other").unwrap().head_commit().seq, dev_seq);
        let b = ground("http://example.org/b", "http://example.org/2");
        insert_all(&src, std::slice::from_ref(&b));
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let handle = dst.clone();
        let swap = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                if stage == GitImportStage::Merge {
                    handle.rename_branch("dev", "dev-old").unwrap();
                    handle.rename_branch("other", "dev").unwrap();
                }
                Ok(())
            }))),
            ..opts.clone()
        };
        let err = dst.import_git_ref(repo.path(), &swap).unwrap_err();
        assert_eq!(err.code(), "not-fast-forward", "{err}");
        let dev = quad_set(&dst.branch("dev").unwrap());
        assert_eq!(dev, HashSet::from([own]));
        assert!(!dev.contains(&b));
    }

    fn bnode_quad(label: &str) -> Quad {
        Quad::new(
            BlankNode::new_unchecked(label),
            NamedNode::new_unchecked("http://example.org/p"),
            NamedNode::new_unchecked("http://example.org/o"),
            GraphName::DefaultGraph,
        )
    }

    /// Astra r3 1: a target that replaced a mirrored blank node with a fresh one holds a
    /// dataset isomorphic to the merge base but not its quads. When the repository then
    /// deletes the quad, the fast-forward is refused and the target keeps its own quad,
    /// rather than a merge that keeps the fresh quad and reports success.
    #[test]
    fn r3_a_relabelled_blank_node_stops_the_fast_forward() {
        let (_s, src) = open_temp_dataset();
        insert_all(&src, &[bnode_quad("b")]);
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        assert!(
            dst.import_git_ref(repo.path(), &ff_opts())
                .unwrap()
                .merge
                .unwrap()
                .merged
        );
        let tracking = dst.branch("git/origin/main").unwrap();
        assert_eq!(quad_set(&dst), quad_set(&tracking));
        dst.update(
            "DELETE { ?s <http://example.org/p> <http://example.org/o> } \
             INSERT { _:fresh <http://example.org/p> <http://example.org/o> } \
             WHERE { ?s <http://example.org/p> <http://example.org/o> }",
        )
        .unwrap();
        let relabelled = quad_set(&dst);
        // the setup is not vacuous: isomorphic to the base, yet other quads
        assert!(datasets_isomorphic(
            collect_dataset_quads(&dst).unwrap(),
            collect_dataset_quads(&tracking).unwrap()
        ));
        assert_ne!(relabelled, quad_set(&tracking));
        src.update("DELETE WHERE { ?s <http://example.org/p> <http://example.org/o> }")
            .unwrap();
        assert!(quad_set(&src).is_empty());
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let err = dst.import_git_ref(repo.path(), &ff_opts()).unwrap_err();
        assert_eq!(err.code(), "not-fast-forward", "{err}");
        assert_eq!(quad_set(&dst), relabelled);
        assert!(quad_set(&dst.branch("git/origin/main").unwrap()).is_empty());
    }

    /// Astra r3 2: a target that grew past the merge base is refused by the quad counts
    /// of the two commits, before any of its changes is read.
    #[test]
    fn r3_a_larger_target_is_refused_by_its_count() {
        let (_s, src, repo) =
            exported_repo(&[ground("http://example.org/a", "http://example.org/1")]);
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        let grown: Vec<Quad> = (0..50)
            .map(|i| {
                ground(
                    &format!("http://example.org/own{i}"),
                    "http://example.org/1",
                )
            })
            .collect();
        insert_all(&dst, &grown);
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/1")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let err = dst.import_git_ref(repo.path(), &ff_opts()).unwrap_err();
        assert_eq!(err.code(), "not-fast-forward", "{err}");
        assert!(
            err.to_string()
                .contains("holds 51 quads and the merge base 1"),
            "{err}"
        );
    }

    #[test]
    fn git_job_effects_hold_the_ledger_fence_at_each_publication() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        src.set_prefix("example", "http://example.org/").unwrap();
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        let observed = dst.clone();
        let publications = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&publications);
        let opts = GitImportOptions {
            fence_job_lease: true,
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                let gate = &observed.state().jobs.effect_gate;
                if stage == GitImportStage::Publish {
                    assert!(gate.try_read().is_none());
                    *seen.lock() += 1;
                } else {
                    assert!(
                        gate.try_read().is_some(),
                        "renewals must acquire the ledger"
                    );
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let report = dst.import_git_ref(repo.path(), &opts).unwrap();
        assert!(report.prefixes_updated > 0);
        assert!(
            *publications.lock() >= 4,
            "creation, tracking, prefixes and merge"
        );
        assert!(dst.state().jobs.effect_gate.try_read().is_some());
    }

    /// Astra r3 3: a stop that arrives after the merge's own checks, right before it
    /// publishes, leaves the target as it was, and one at the tracking commit leaves the
    /// tracking branch as it was.
    #[test]
    fn r3_a_stop_before_publication_changes_nothing() {
        let (_s, src, repo) =
            exported_repo(&[ground("http://example.org/a", "http://example.org/1")]);
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        let before = quad_set(&dst);
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/1")],
        );
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let tracking_head = || dst.branch("git/origin/main").unwrap().head_commit().seq;
        let (head0, main0) = (tracking_head(), dst.store().head_commit().seq);
        // stopped at the tracking commit's publication
        let stop_first = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(|stage| {
                if stage == GitImportStage::Publish {
                    return Err(GitError::Aborted("cancelled".into()));
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let err = dst.import_git_ref(repo.path(), &stop_first).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert_eq!(tracking_head(), head0);
        // stopped at the merge's publication: the tracking commit stays, the target not
        let merging = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&merging);
        let stop_merge = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                match stage {
                    GitImportStage::Merge => seen.store(true, std::sync::atomic::Ordering::SeqCst),
                    GitImportStage::Publish if seen.load(std::sync::atomic::Ordering::SeqCst) => {
                        return Err(GitError::Aborted("cancelled after the proof".into()));
                    }
                    _ => {}
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let err = dst.import_git_ref(repo.path(), &stop_merge).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert!(merging.load(std::sync::atomic::Ordering::SeqCst));
        assert!(tracking_head() > head0);
        assert_eq!(quad_set(&dst), before);
        assert_eq!(dst.store().head_commit().seq, main0);
        // a retry finishes the merge
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert_eq!(quad_set(&dst), quad_set(&src));
    }

    /// Astra r4 4: a fetch that runs past `renew_every` renews the lease while it runs,
    /// from the ticker.
    #[cfg(unix)]
    #[test]
    fn r4_a_slow_fetch_renews_its_lease_while_it_runs() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let upstream = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&a), upstream.path());
        let tools = tempfile::tempdir().unwrap();
        slow_ssh_remote(repo.path(), tools.path(), upstream.path(), 2);
        let prepares = Arc::new(Mutex::new(0usize));
        let count = Arc::clone(&prepares);
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            renew_every: Duration::from_millis(100),
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                if stage == GitImportStage::Prepare {
                    *count.lock() += 1;
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let (_d, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a]));
        // two calls between the phases and the ticker's during the two-second fetch
        let calls = *prepares.lock();
        assert!(calls >= 2 + 4, "{calls} preparation calls");
    }

    /// Astra r4 4: a renewal that fails while a git command runs stops the command, and
    /// the import answers with the renewal's error, leaving no fetch ref and no branch.
    #[cfg(unix)]
    #[test]
    fn r4_a_failed_renewal_stops_the_running_command() {
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let upstream = tempfile::tempdir().unwrap();
        exported(
            &[ground("http://example.org/a", "http://example.org/1")],
            upstream.path(),
        );
        let tools = tempfile::tempdir().unwrap();
        slow_ssh_remote(repo.path(), tools.path(), upstream.path(), 30);
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            git_timeout: Duration::from_secs(20),
            renew_every: Duration::from_millis(100),
            before_effect: Some(GitEffectHook(Arc::new(|stage| {
                if stage == GitImportStage::Prepare {
                    return Err(GitError::Aborted("the lease was lost".into()));
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let (_d, dst) = open_temp_dataset();
        let started = Instant::now();
        let err = import_git_ref(&dst, repo.path(), &opts).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert!(err.to_string().contains("the lease was lost"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(dst.branch_info("git/origin/main").is_err());
        let refs = run_git(repo.path(), &["for-each-ref", FETCH_REF_PREFIX]).unwrap();
        assert!(refs.trim().is_empty(), "{refs}");
    }

    /// Astra r4 4: the ticker covers whatever runs inside one preparation scope, which
    /// holds the fetch, both listings, every blob, the final blob's write and the tree
    /// read. A failed renewal sets the stop flag and is returned in place of the scope's
    /// result, and a scope that panics stops the ticker too.
    #[test]
    fn r4_the_lease_renews_through_a_preparation_scope() {
        let calls = Arc::new(Mutex::new(0usize));
        let count = Arc::clone(&calls);
        let renewing = GitImportOptions {
            renew_every: Duration::from_millis(50),
            before_effect: Some(GitEffectHook(Arc::new(move |_| {
                *count.lock() += 1;
                Ok(())
            }))),
            ..ff_opts()
        };
        let lease = Lease::new(&renewing);
        let stop = AtomicBool::new(false);
        lease
            .during(&stop, || {
                std::thread::sleep(Duration::from_millis(1000));
                Ok(())
            })
            .unwrap();
        let n = *calls.lock();
        assert!(n >= 4, "{n} renewals");
        assert!(!stop.load(Ordering::Acquire));
        let failing = GitImportOptions {
            renew_every: Duration::from_millis(50),
            before_effect: Some(GitEffectHook(Arc::new(|_| {
                Err(GitError::Aborted("the lease was lost".into()))
            }))),
            ..ff_opts()
        };
        let lease = Lease::new(&failing);
        let started = Instant::now();
        let err = lease
            .during(&stop, || {
                while !stop.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            })
            .unwrap_err();
        assert!(err.to_string().contains("the lease was lost"), "{err}");
        assert!(stop.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(5));
        let lease = Lease::new(&renewing);
        let fresh = AtomicBool::new(false);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lease.during(&fresh, || -> GitResult<()> { panic!("the scope panicked") })
        }));
        assert!(unwound.is_err());
    }

    /// Configure the remote `up` of `repo` as an ssh URL whose `core.sshCommand` waits
    /// `secs` seconds and then serves `upstream` locally.
    #[cfg(unix)]
    fn slow_ssh_remote(repo: &Path, tools: &Path, upstream: &Path, secs: u32) {
        use std::os::unix::fs::PermissionsExt;
        let ssh = tools.join("ssh");
        fs::write(
            &ssh,
            format!(
                "#!/bin/sh\nsleep {secs}\nfor last; do :; done\n\
                 exec sh -c \"$(printf '%s' \"$last\" | sed 's/^git-upload-pack/git upload-pack/')\"\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let url = format!("ssh://example.invalid{}", upstream.display());
        run_git(repo, &["remote", "add", "up", &url]).unwrap();
        run_git(repo, &["config", "core.sshCommand", ssh.to_str().unwrap()]).unwrap();
    }

    /// An `uploadpack` that marks that it ran and serves the fetch.
    #[cfg(unix)]
    fn marking_upload_pack(dir: &Path, marker: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let wrapper = dir.join("upload-pack");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ntouch '{}'\nexec git upload-pack \"$@\"\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        wrapper
    }

    /// Astra r3 4: the fetch goes to the URL the configured remote named when it was
    /// looked up, whatever the configuration says by the time the fetch starts.
    #[test]
    fn r3_a_remote_changed_after_its_lookup_fetches_the_approved_url() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let other = ground("http://example.org/other", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let approved = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&a), approved.path());
        let elsewhere = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&other), elsewhere.path());
        run_git(
            repo.path(),
            &["remote", "add", "up", approved.path().to_str().unwrap()],
        )
        .unwrap();
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            ..ff_opts()
        };
        // the remote points elsewhere once it was looked up
        let to = elsewhere.path().to_path_buf();
        REMOTE_LOOKED_UP.with(|f| {
            *f.borrow_mut() = Some(Box::new(move |dir: &Path| {
                run_git(dir, &["remote", "set-url", "up", to.to_str().unwrap()]).unwrap();
            }));
        });
        let (_d, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a.clone()]));
        // the remote is removed and a repository of its name appears in its place
        run_git(
            repo.path(),
            &["remote", "set-url", "up", approved.path().to_str().unwrap()],
        )
        .unwrap();
        REMOTE_LOOKED_UP.with(|f| {
            *f.borrow_mut() = Some(Box::new(move |dir: &Path| {
                run_git(dir, &["remote", "remove", "up"]).unwrap();
                let nested = dir.join("up");
                fs::create_dir_all(&nested).unwrap();
                exported(
                    &[ground("http://example.org/evil", "http://example.org/1")],
                    &nested,
                );
            }));
        });
        let (_e, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a]));
    }

    #[cfg(unix)]
    fn send_fd(sock: &std::os::unix::net::UnixStream, fd: std::os::fd::RawFd) {
        use std::os::fd::AsRawFd;
        let mut byte = [1u8; 1];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        #[repr(C)]
        union CmsgBuf {
            _align: libc::cmsghdr,
            bytes: [u8; 64],
        }
        let mut cbuf = CmsgBuf { bytes: [0; 64] };
        // SAFETY: zeroed msghdr with valid iovec and aligned control buffer for one RawFd.
        unsafe {
            let space = libc::CMSG_SPACE(std::mem::size_of::<std::os::fd::RawFd>() as _) as usize;
            assert!(space <= cbuf.bytes.len());
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1 as _;
            msg.msg_control = cbuf.bytes.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<std::os::fd::RawFd>() as _) as _;
            std::ptr::copy_nonoverlapping(
                &fd as *const std::os::fd::RawFd as *const u8,
                libc::CMSG_DATA(cmsg),
                std::mem::size_of::<std::os::fd::RawFd>(),
            );
            let n = libc::sendmsg(sock.as_raw_fd(), &msg, 0);
            assert_eq!(n, 1, "sendmsg failed: {}", std::io::Error::last_os_error());
        }
    }

    #[cfg(unix)]
    fn recv_fd(sock: &std::os::unix::net::UnixStream) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        let mut byte = [0u8; 1];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        #[repr(C)]
        union CmsgBuf {
            _align: libc::cmsghdr,
            bytes: [u8; 64],
        }
        let mut cbuf = CmsgBuf { bytes: [0; 64] };
        // SAFETY: zeroed msghdr with valid iovec and aligned control buffer for one RawFd.
        unsafe {
            let space = libc::CMSG_SPACE(std::mem::size_of::<std::os::fd::RawFd>() as _) as usize;
            assert!(space <= cbuf.bytes.len());
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1 as _;
            msg.msg_control = cbuf.bytes.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let n = libc::recvmsg(sock.as_raw_fd(), &mut msg, 0);
            assert_eq!(n, 1, "recvmsg failed: {}", std::io::Error::last_os_error());
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            assert_eq!((*cmsg).cmsg_level, libc::SOL_SOCKET);
            assert_eq!((*cmsg).cmsg_type, libc::SCM_RIGHTS);
            let mut fd: std::os::fd::RawFd = -1;
            std::ptr::copy_nonoverlapping(
                libc::CMSG_DATA(cmsg),
                &mut fd as *mut std::os::fd::RawFd as *mut u8,
                std::mem::size_of::<std::os::fd::RawFd>(),
            );
            assert!(fd >= 0);
            fd
        }
    }

    /// Reaps a helper process owned by the outer test even if an assertion unwinds.
    #[cfg(unix)]
    struct OwnedHelper {
        child: Option<std::process::Child>,
        release: PathBuf,
    }

    #[cfg(unix)]
    impl OwnedHelper {
        fn wait_reaped(&mut self) -> std::process::ExitStatus {
            self.child
                .take()
                .expect("helper already reaped")
                .wait()
                .unwrap()
        }
    }

    #[cfg(unix)]
    impl Drop for OwnedHelper {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = fs::write(&self.release, "");
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Astra r3 5, r4 8 and r5 8: output that a process outside the group holds is closed
    /// when the command returns, so the process meets a closed pipe and nothing reads for
    /// it, across consecutive timeouts. The surviving outer test process owns and reaps
    /// the helper directly; `child` passes its stdout pipe fd to the helper over a Unix
    /// domain socket (`SCM_RIGHTS`) and exits, so no orphan is left to PID 1.
    #[cfg(unix)]
    #[test]
    fn r3_output_held_outside_the_group_is_closed_at_return() {
        const ROLE: &str = "SPARKLES_TEST_ESCAPED_HELPER_ROLE";
        const DIR: &str = "SPARKLES_TEST_ESCAPED_HELPER_DIR";
        let name = concat!(
            module_path!(),
            "::r3_output_held_outside_the_group_is_closed_at_return"
        )
        .split_once("::")
        .unwrap()
        .1;
        let wait_for = |p: &Path, within: Duration| {
            let until = Instant::now() + within;
            while !p.exists() {
                if Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        };
        let read = |p: &Path| -> i32 { fs::read_to_string(p).unwrap().trim().parse().unwrap() };
        let me = std::env::current_exe().unwrap();
        let rerun = |role: &str, dir: &Path| {
            let mut cmd = Command::new(&me);
            cmd.args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(ROLE, role)
                .env(DIR, dir);
            cmd
        };
        match std::env::var(ROLE).as_deref() {
            Ok("child") => {
                // Hand this command's stdout pipe fd to the outer-owned helper and exit.
                let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
                fs::write(dir.join("child.pid"), std::process::id().to_string()).unwrap();
                let mut sock = std::os::unix::net::UnixStream::connect(dir.join("sock")).unwrap();
                send_fd(&sock, 1);
                let mut ack = [0u8; 1];
                sock.read_exact(&mut ack).unwrap();
                std::process::exit(0);
            }
            Ok("helper") => {
                let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
                // SAFETY: setsid takes no arguments and only changes this process.
                unsafe {
                    libc::setsid();
                }
                let listener = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
                fs::write(dir.join("helper.pid"), std::process::id().to_string()).unwrap();
                let (mut sock, _) = listener.accept().unwrap();
                let pipe_fd = recv_fd(&sock);
                sock.write_all(&[1]).unwrap();
                drop(sock);
                drop(listener);
                let until = Instant::now() + Duration::from_secs(20);
                // Rust ignores SIGPIPE, so a write to the closed pipe fails with EPIPE.
                loop {
                    // SAFETY: writes one byte from a live buffer to the received pipe fd.
                    let n = unsafe { libc::write(pipe_fd, b"x".as_ptr().cast(), 1) };
                    if n < 0 || Instant::now() >= until {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if Instant::now() < until {
                    fs::write(dir.join("closed"), "").unwrap();
                }
                wait_for(
                    &dir.join("release"),
                    until.saturating_duration_since(Instant::now()),
                );
                // SAFETY: pipe_fd is an owned descriptor received via SCM_RIGHTS.
                unsafe {
                    libc::close(pipe_fd);
                }
                fs::write(dir.join("done"), "").unwrap();
                std::process::exit(0);
            }
            _ => {}
        }
        let tools = tempfile::tempdir().unwrap();
        for i in 0..3 {
            let dir = tools.path().join(format!("run-{i}"));
            fs::create_dir_all(&dir).unwrap();
            let mut helper_guard = OwnedHelper {
                child: Some(
                    rerun("helper", &dir)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap(),
                ),
                release: dir.join("release"),
            };
            assert!(
                wait_for(&dir.join("helper.pid"), Duration::from_secs(10)),
                "run {i}: helper did not start"
            );
            let started = Instant::now();
            let err = run_bounded(
                rerun("child", &dir),
                &["fetch"],
                1 << 20,
                Duration::from_secs(4),
                None,
            )
            .unwrap_err();
            assert_eq!(err.code(), "timeout", "{err}");
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "{:?}",
                started.elapsed()
            );
            let helper = read(&dir.join("helper.pid"));
            let child = read(&dir.join("child.pid"));
            // The helper waits for the release file, so it is still running and owned by us.
            assert!(
                helper_guard
                    .child
                    .as_mut()
                    .unwrap()
                    .try_wait()
                    .unwrap()
                    .is_none(),
                "run {i}: helper already exited before release"
            );
            // SAFETY: getpgid only reads the process table.
            let group = unsafe { libc::getpgid(helper) };
            assert!(
                !dir.join("done").exists() && group == helper && helper != child,
                "run {i}: helper {helper} in group {group}, child {child}"
            );
            let closed = wait_for(&dir.join("closed"), Duration::from_secs(5));
            fs::write(dir.join("release"), "").unwrap();
            let status = helper_guard.wait_reaped();
            assert!(status.success(), "run {i}: helper exited with {status}");
            assert!(
                dir.join("done").exists(),
                "run {i}: helper did not write done"
            );
            assert!(closed, "run {i}: the helper still writes to an open pipe");
        }
    }

    /// Astra r3 8: a restored dataset keeps its commit sequence, and a capture keeps its
    /// first commit readable and empty, so the import starts a tracking branch there and a
    /// merge adds the repository's data to the restored data.
    #[test]
    fn r3_a_restored_dataset_keeps_its_data() {
        let local = ground("http://example.org/local", "http://example.org/keep");
        let git = ground("http://example.org/git", "http://example.org/1");
        let (_s, src) = open_temp_dataset();
        insert_all(&src, std::slice::from_ref(&local));
        let capture = src.store().backup_capture("r3").unwrap();
        let out = tempfile::tempdir().unwrap();
        let restored_dir = out.path().join("restored");
        capture.write_to(&restored_dir).unwrap();
        let restored =
            Dataset::from_store(Store::open(&restored_dir, StoreOptions::default()).unwrap());
        assert_eq!(
            restored.store().head_commit().seq,
            src.store().head_commit().seq
        );
        let (_, genesis) = restored
            .store()
            .branch_snapshot_at(MAIN, &At::Commit(0), &Default::default())
            .unwrap();
        assert_eq!(genesis.commit.quads, 0);
        let repo = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&git), repo.path());
        let opts = GitImportOptions {
            merge_policy: GitMergePolicy::Merge,
            ..ff_opts()
        };
        let r = restored.import_git_ref(repo.path(), &opts).unwrap();
        assert!(r.branch_created && r.merge.is_some_and(|m| m.merged));
        assert_eq!(quad_set(&restored), HashSet::from([local, git]));
    }

    /// A writer that keeps an output full does not hold off the deadline or the cap.
    #[cfg(unix)]
    #[test]
    fn r3_a_flooding_writer_is_stopped_at_the_deadline_and_the_cap() {
        for (script, max, code) in [
            ("exec yes >&2", 1 << 20, "timeout"),
            ("exec yes", 100, "invalid-manifest"),
        ] {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let started = Instant::now();
            let err = run_bounded(cmd, &["show"], max, Duration::from_secs(1), None).unwrap_err();
            assert_eq!(err.code(), code, "{script}: {err}");
            assert!(
                started.elapsed() < Duration::from_secs(6),
                "{script}: {:?}",
                started.elapsed()
            );
        }
    }

    /// A mirror that shrank far below its earlier size keeps fast-forwarding as it grows
    /// again.
    #[test]
    fn r3_a_mirror_fast_forwards_after_it_shrank_and_grew() {
        let many: Vec<Quad> = (0..100)
            .map(|i| ground(&format!("http://example.org/s{i}"), "http://example.org/1"))
            .collect();
        let (_s, src, repo) = exported_repo(&many);
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        remove_all(&src, &many[1..]);
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        assert!(
            dst.import_git_ref(repo.path(), &ff_opts())
                .unwrap()
                .merge
                .unwrap()
                .merged
        );
        let more = ground("http://example.org/more", "http://example.org/1");
        insert_all(&src, std::slice::from_ref(&more));
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        assert!(
            dst.import_git_ref(repo.path(), &ff_opts())
                .unwrap()
                .merge
                .unwrap()
                .merged
        );
        assert_eq!(quad_set(&dst), HashSet::from([many[0].clone(), more]));
    }

    /// Astra r4 1: a repeat import of an unchanged ref under the fast-forward policy
    /// answers up to date only while the target still holds the merge base's quads. A
    /// later commit that changes no quad stays up to date, and an edit of the target is
    /// refused and kept.
    #[test]
    fn r4_a_repeat_import_refuses_a_target_that_diverged() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        let passing = ground("http://example.org/passing", "http://example.org/1");
        insert_all(&dst, std::slice::from_ref(&passing));
        remove_all(&dst, std::slice::from_ref(&passing));
        let again = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(again.already_imported);
        assert!(again.merge.unwrap().up_to_date);
        let local = ground("http://example.org/local", "http://example.org/1");
        insert_all(&dst, std::slice::from_ref(&local));
        let err = dst.import_git_ref(repo.path(), &ff_opts()).unwrap_err();
        assert_eq!(err.code(), "not-fast-forward", "{err}");
        assert_eq!(quad_set(&dst), HashSet::from([a, local]));
    }

    /// Astra r4 5: each prefix operation is checked before it publishes, so a stop after
    /// the tracking commit leaves the prefixes as they were, and a retry finishes them.
    #[test]
    fn r4_a_stop_before_a_prefix_operation_leaves_the_prefixes() {
        let (_s, src) = open_temp_dataset();
        insert_all(
            &src,
            &[ground("http://example.org/a", "http://example.org/1")],
        );
        src.set_prefix("ex", "http://example.org/").unwrap();
        let repo = tempfile::tempdir().unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        let tracking = || dst.branch("git/origin/main").unwrap();
        let before = tracking().prefixes();
        let head0 = tracking().head_commit().seq;
        insert_all(
            &src,
            &[ground("http://example.org/b", "http://example.org/2")],
        );
        src.set_prefix("one", "http://one.example/").unwrap();
        src.set_prefix("two", "http://two.example/").unwrap();
        export_branch_to_git(&src, repo.path(), &GitExportOptions::default()).unwrap();
        let publishes = Arc::new(Mutex::new(0usize));
        let seen = Arc::clone(&publishes);
        // the tracking commit publishes, and the first prefix operation is refused
        let opts = GitImportOptions {
            before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                if stage == GitImportStage::Publish {
                    let mut n = seen.lock();
                    *n += 1;
                    if *n > 1 {
                        return Err(GitError::Aborted("cancelled".into()));
                    }
                }
                Ok(())
            }))),
            ..ff_opts()
        };
        let err = dst.import_git_ref(repo.path(), &opts).unwrap_err();
        assert_eq!(err.code(), "aborted", "{err}");
        assert_eq!(*publishes.lock(), 2);
        assert!(tracking().head_commit().seq > head0);
        assert_eq!(tracking().prefixes(), before);
        let r = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert_eq!(r.prefixes_updated, 2);
        assert_eq!(tracking().prefixes(), src.prefixes());
    }

    /// Astra r4 6: a configured remote whose URL is a relative directory of the same
    /// spelling as another remote fetches from that directory, the remote's transport
    /// settings and `insteadOf` rewrites apply, and the repository's configuration and
    /// refs are left as they were.
    #[cfg(unix)]
    #[test]
    fn r4_a_relative_url_is_not_read_as_another_remote() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let local = repo.path().join("review-local");
        fs::create_dir_all(&local).unwrap();
        exported(std::slice::from_ref(&a), &local);
        let other = tempfile::tempdir().unwrap();
        exported(
            &[ground("http://example.org/evil", "http://example.org/1")],
            other.path(),
        );
        run_git(repo.path(), &["remote", "add", "up", "review-local"]).unwrap();
        run_git(
            repo.path(),
            &[
                "remote",
                "add",
                "review-local",
                other.path().to_str().unwrap(),
            ],
        )
        .unwrap();
        let tools = tempfile::tempdir().unwrap();
        let marker = tools.path().join("ran");
        let wrapper = marking_upload_pack(tools.path(), &marker);
        run_git(
            repo.path(),
            &["config", "remote.up.uploadpack", wrapper.to_str().unwrap()],
        )
        .unwrap();
        let state = || {
            (
                run_git(repo.path(), &["config", "--list", "--local"]).unwrap(),
                run_git(repo.path(), &["for-each-ref"]).unwrap(),
            )
        };
        let before = state();
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            ..ff_opts()
        };
        let (_d, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a.clone()]));
        assert!(marker.exists(), "the remote's uploadpack ran");
        assert_eq!(state(), before);
        // a rewrite of the configured URL applies to the pinned fetch as to the remote
        run_git(
            repo.path(),
            &["remote", "set-url", "up", "rewritten:review"],
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                &format!("url.{}.insteadOf", local.display()),
                "rewritten:review",
            ],
        )
        .unwrap();
        let (_e, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a]));
    }

    /// Astra r4 7: a failed fetch of a configured remote withholds git's standard error,
    /// which can name the configured URL, and names the remote instead.
    #[test]
    fn r4_a_failed_configured_fetch_withholds_its_stderr() {
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        run_git(
            repo.path(),
            &["remote", "add", "up", "/nonexistent/r4-credential-marker"],
        )
        .unwrap();
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            ..ff_opts()
        };
        let (_d, dst) = open_temp_dataset();
        let err = import_git_ref(&dst, repo.path(), &opts).unwrap_err();
        assert_eq!(err.code(), "git-command-failed", "{err}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("r4-credential-marker"), "{shown}");
        assert!(err.to_string().contains("-- up +refs/heads/main"), "{err}");
    }

    #[test]
    fn a_restore_without_its_first_commit_keeps_local_data() {
        let (_s, src) = open_temp_dataset();
        src.store()
            .set_retention(crate::history::Retention {
                keep_commits: Some(1),
                keep_age_ms: None,
                max_bytes: Some(1),
            })
            .unwrap();
        for i in 0..3 {
            insert_all(
                &src,
                &[ground(
                    &format!("http://example.org/local{i}"),
                    "http://example.org/keep",
                )],
            );
            src.store().compact().unwrap();
        }
        src.store().history_tick().unwrap();
        let genesis = |ds: &Dataset| {
            ds.store()
                .branch_snapshot_at(MAIN, &At::Commit(0), &Default::default())
                .is_ok()
        };
        assert!(
            !genesis(&src),
            "the source's first commit is still readable"
        );
        fs::write(src.store().root().unwrap().join("git-sync.json"), "{}").unwrap();
        let capture = src.store().backup_capture("r4").unwrap();
        let out = tempfile::tempdir().unwrap();
        let restored_dir = out.path().join("restored");
        capture.write_to(&restored_dir).unwrap();
        let restored =
            Dataset::from_store(Store::open(&restored_dir, StoreOptions::default()).unwrap());
        assert!(!genesis(&restored));
        let before = quad_set(&restored);
        let repo = tempfile::tempdir().unwrap();
        exported(
            &[ground("http://example.org/git", "http://example.org/1")],
            repo.path(),
        );
        let opts = GitImportOptions {
            merge_policy: GitMergePolicy::Merge,
            ..ff_opts()
        };
        assert!(!restored_dir.join("git-sync.json").exists());
        let report = restored.import_git_ref(repo.path(), &opts).unwrap();
        assert!(report.branch_created);
        let imported = quad_set(&restored.branch("git/origin/main").unwrap());
        assert_eq!(imported.len(), 1);
        assert_eq!(
            quad_set(&restored),
            before.union(&imported).cloned().collect()
        );
        let retry = restored.import_git_ref(repo.path(), &opts).unwrap();
        assert!(retry.merge.unwrap().up_to_date);
    }

    /// Astra r4 1 and 3: a repeat sync of an unchanged ref still answers up to date once
    /// retention has trimmed the target's earlier history.
    #[test]
    fn r4_a_repeat_sync_after_retention_trimmed_the_target() {
        let a = ground("http://example.org/a", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let (_d, dst) = open_temp_dataset();
        dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        dst.store()
            .set_retention(crate::history::Retention {
                keep_commits: Some(1),
                keep_age_ms: None,
                max_bytes: Some(1),
            })
            .unwrap();
        let passing = ground("http://example.org/passing", "http://example.org/1");
        for _ in 0..3 {
            insert_all(&dst, std::slice::from_ref(&passing));
            remove_all(&dst, std::slice::from_ref(&passing));
            dst.store().compact().unwrap();
        }
        dst.store().history_tick().unwrap();
        let r = dst.import_git_ref(repo.path(), &ff_opts()).unwrap();
        assert!(r.merge.unwrap().up_to_date);
        assert_eq!(quad_set(&dst), HashSet::from([a]));
    }

    /// Astra r5 1: an intervening `url.<base>.insteadOf` change between remote lookup and
    /// fetch execution cannot redirect the fetch away from the approved effective URL.
    #[test]
    fn r5_an_intervening_instead_of_rewrite_cannot_redirect_the_fetch() {
        let good = ground("http://example.org/approved", "http://example.org/1");
        let evil = ground("http://example.org/evil", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let approved = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&good), approved.path());
        let hijacked = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&evil), hijacked.path());

        let approved_str = approved.path().to_str().unwrap().to_string();
        let hijacked_str = hijacked.path().to_str().unwrap().to_string();
        run_git(repo.path(), &["remote", "add", "up", &approved_str]).unwrap();
        let opts = GitImportOptions {
            fetch_remote: Some("up".into()),
            require_configured_remote: true,
            ..ff_opts()
        };

        // Case A: a brand-new `insteadOf` rule matching the approved URL is inserted
        // after lookup and before fetch starts.
        let from_a = approved_str.clone();
        let to_a = hijacked_str.clone();
        REMOTE_LOOKED_UP.with(|f| {
            *f.borrow_mut() = Some(Box::new(move |dir: &Path| {
                run_git(dir, &["config", &format!("url.{to_a}.insteadOf"), &from_a]).unwrap();
            }));
        });
        let (_d, dst) = open_temp_dataset();
        import_git_ref(&dst, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([good.clone()]));

        // Case B: an existing `insteadOf` rule is redirected after lookup to point at a
        // different repository.
        run_git(
            repo.path(),
            &[
                "config",
                "--unset-all",
                &format!("url.{hijacked_str}.insteadOf"),
            ],
        )
        .unwrap();
        run_git(repo.path(), &["remote", "set-url", "up", "alias:review"]).unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                &format!("url.{approved_str}.insteadOf"),
                "alias:review",
            ],
        )
        .unwrap();
        let old_key = format!("url.{approved_str}.insteadOf");
        let new_key = format!("url.{hijacked_str}.insteadOf");
        REMOTE_LOOKED_UP.with(|f| {
            *f.borrow_mut() = Some(Box::new(move |dir: &Path| {
                run_git(dir, &["config", "--unset-all", &old_key]).unwrap();
                run_git(dir, &["config", &new_key, "alias:review"]).unwrap();
            }));
        });
        let (_e, dst2) = open_temp_dataset();
        import_git_ref(&dst2, repo.path(), &opts).unwrap();
        assert_eq!(quad_set(&dst2), HashSet::from([good]));
    }

    /// Astra r5 2: non-UTF-8 local repository paths are parsed as raw bytes and preserved
    /// verbatim on Unix rather than collapsed through `from_utf8_lossy` onto a U+FFFD
    /// path.
    #[cfg(unix)]
    #[test]
    fn r5_non_utf8_remote_paths_do_not_collapse_under_lossy_decoding() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let q_ff = ground("http://example.org/non-utf8-ff", "http://example.org/1");
        let q_fe = ground("http://example.org/non-utf8-fe", "http://example.org/1");
        let q_fffd = ground(
            "http://example.org/replacement-char",
            "http://example.org/1",
        );

        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let base = tempfile::tempdir().unwrap();
        let stage_ff = base.path().join("stage-ff");
        let stage_fe = base.path().join("stage-fe");
        let path_ff = base.path().join(OsStr::from_bytes(b"repo-\xff"));
        let path_fe = base.path().join(OsStr::from_bytes(b"repo-\xfe"));
        let path_fffd = base.path().join("repo-\u{FFFD}");
        fs::create_dir_all(&stage_ff).unwrap();
        fs::create_dir_all(&stage_fe).unwrap();
        fs::create_dir_all(&path_fffd).unwrap();
        exported(std::slice::from_ref(&q_ff), &stage_ff);
        exported(std::slice::from_ref(&q_fe), &stage_fe);
        exported(std::slice::from_ref(&q_fffd), &path_fffd);
        fs::rename(&stage_ff, &path_ff).unwrap();
        fs::rename(&stage_fe, &path_fe).unwrap();

        for (name, target) in [("up-ff", &path_ff), ("up-fe", &path_fe)] {
            let st = Command::new("git")
                .current_dir(repo.path())
                .args(["remote", "add", name])
                .arg(target.as_os_str())
                .status()
                .unwrap();
            assert!(st.success(), "git remote add {name} failed");
        }

        let (_d1, dst1) = open_temp_dataset();
        import_git_ref(
            &dst1,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up-ff".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst1), HashSet::from([q_ff]));

        let (_d2, dst2) = open_temp_dataset();
        import_git_ref(
            &dst2,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up-fe".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst2), HashSet::from([q_fe]));
    }

    /// Astra r5 3: configured fetch settings such as `remote.<name>.proxy` travel via
    /// private `GIT_CONFIG_COUNT` environment variables rather than process arguments,
    /// and secondary `remote.<name>.url` entries are neither placed in `argv` nor passed
    /// to Git.
    #[cfg(unix)]
    #[test]
    fn r5_configured_fetch_keeps_proxy_credentials_and_secondary_urls_out_of_argv() {
        let primary_quad = ground("http://example.org/primary", "http://example.org/1");
        let secondary_quad = ground("http://example.org/secondary", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let fixtures = tempfile::tempdir().unwrap();
        let primary = fixtures.path().join("r5-primary-url-marker");
        let secondary = fixtures.path().join("r5-secondary-url-marker");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        exported(std::slice::from_ref(&primary_quad), &primary);
        exported(std::slice::from_ref(&secondary_quad), &secondary);

        run_git(
            repo.path(),
            &["remote", "add", "up", primary.to_str().unwrap()],
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                "--add",
                "remote.up.url",
                secondary.to_str().unwrap(),
            ],
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                "remote.up.proxy",
                "http://user:r5-proxy-secret-marker@proxy.invalid:8080",
            ],
        )
        .unwrap();

        let git_repo = GitRepo::open(repo.path(), DEFAULT_GIT_TIMEOUT).unwrap();
        let cfg = configured_remote(&git_repo, "up").unwrap();
        let inv = build_configured_fetch(&cfg, "up", "+refs/heads/main:refs/sparkles/fetch/test")
            .unwrap();

        assert!(
            !inv.args.iter().any(|a| a == "-c"),
            "argv must not carry -c config flags: {:?}",
            inv.args
        );
        let joined_args = inv.args.join(" ");
        for forbidden in [
            "r5-proxy-secret-marker",
            "r5-primary-url-marker",
            "r5-secondary-url-marker",
        ] {
            assert!(
                !joined_args.contains(forbidden),
                "argv leaked {forbidden:?}: {joined_args}"
            );
        }
        let env_joined: String = inv
            .config_env
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            env_joined.contains("r5-proxy-secret-marker"),
            "proxy missing from private config env: {env_joined}"
        );
        assert!(
            !env_joined.contains("r5-secondary-url-marker"),
            "secondary URL must not be forwarded: {env_joined}"
        );

        // Verify the real fetch imports from the primary URL with its transport settings
        // (`uploadpack`) intact and (on Linux) that the live `git fetch` process's
        // `/proc/$PPID/cmdline` carries neither proxy credentials nor secondary URLs.
        let marker = fixtures.path().join("uploadpack-ran");
        let cmdline_out = fixtures.path().join("parent-cmdline");
        let wrapper = fixtures.path().join("upload-pack-inspect");
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(
                &wrapper,
                format!(
                    "#!/bin/sh\ntouch '{}'\ngpid=$(awk '/^PPid:/{{print $2}}' \"/proc/$PPID/status\" 2>/dev/null)\nif [ -n \"$gpid\" ] && [ -r \"/proc/$gpid/cmdline\" ]; then tr '\\0' ' ' < \"/proc/$gpid/cmdline\" > '{}'; fi\nexec git upload-pack \"$@\"\n",
                    marker.display(),
                    cmdline_out.display(),
                ),
            )
            .unwrap();
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        run_git(
            repo.path(),
            &["config", "remote.up.uploadpack", wrapper.to_str().unwrap()],
        )
        .unwrap();
        let (_d, dst) = open_temp_dataset();
        import_git_ref(
            &dst,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([primary_quad]));
        assert!(
            marker.exists(),
            "uploadpack did not run via GIT_CONFIG_COUNT"
        );
        if cmdline_out.exists() {
            let live_argv = fs::read_to_string(&cmdline_out).unwrap();
            for forbidden in [
                "r5-proxy-secret-marker",
                "r5-primary-url-marker",
                "r5-secondary-url-marker",
            ] {
                assert!(
                    !live_argv.contains(forbidden),
                    "live git fetch cmdline leaked {forbidden:?}: {live_argv}"
                );
            }
        }
    }

    /// Astra r5 4: cancellation during pipe draining after the direct child has already
    /// exited enters the bounded grace period immediately instead of waiting for the full
    /// command deadline (covering both the non-Unix channel drainer and Unix `run_bounded`).
    #[test]
    fn r5_cancellation_during_pipe_draining_stops_before_deadline() {
        // Part A: directly exercise the non-Unix channel-draining loop after child exit.
        let (tx, rx) = std::sync::mpsc::channel::<(bool, std::io::Result<Vec<u8>>)>();
        let over = AtomicBool::new(false);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let flip = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop_bg.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let mut kills = 0usize;
        let DrainedPipes {
            out,
            err,
            stopped,
            aborted,
        } = drain_pipe_channels(
            &rx,
            PipeDrainConfig {
                over: &over,
                deadline: Some(Instant::now() + Duration::from_secs(30)),
                stop: Some(&stop),
                grace: Duration::from_millis(150),
                stopped: false,
                aborted: false,
            },
            || kills += 1,
        );
        flip.join().unwrap();
        drop(tx);
        assert!(aborted, "stop flag must trigger abort during pipe drain");
        assert!(!stopped);
        assert_eq!(kills, 1);
        assert!(out.is_none() && err.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "pipe drain waited past grace: {:?}",
            started.elapsed()
        );
    }

    /// Astra r5 4 (Unix end-to-end): when the direct child exits while an escaped helper
    /// still holds stdout open, setting `stop` aborts `run_bounded` within the bounded
    /// grace period rather than waiting for the command deadline.
    #[cfg(unix)]
    #[test]
    fn r5_cancellation_during_pipe_draining_unix_aborts_promptly() {
        const ROLE: &str = "SPARKLES_TEST_DRAIN_CANCEL_ROLE";
        const DIR: &str = "SPARKLES_TEST_DRAIN_CANCEL_DIR";
        let name = concat!(
            module_path!(),
            "::r5_cancellation_during_pipe_draining_unix_aborts_promptly"
        )
        .split_once("::")
        .unwrap()
        .1;
        let wait_for = |p: &Path, within: Duration| {
            let until = Instant::now() + within;
            while !p.exists() {
                if Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        };
        let me = std::env::current_exe().unwrap();
        let rerun = |role: &str, dir: &Path| {
            let mut cmd = Command::new(&me);
            cmd.args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(ROLE, role)
                .env(DIR, dir);
            cmd
        };
        match std::env::var(ROLE).as_deref() {
            Ok("child") => {
                let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
                let mut sock = std::os::unix::net::UnixStream::connect(dir.join("sock")).unwrap();
                send_fd(&sock, 1);
                let mut ack = [0u8; 1];
                sock.read_exact(&mut ack).unwrap();
                fs::write(dir.join("child.exited"), "").unwrap();
                std::process::exit(0);
            }
            Ok("helper") => {
                let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
                // SAFETY: setsid takes no arguments and only changes this process.
                unsafe {
                    libc::setsid();
                }
                let listener = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
                fs::write(dir.join("helper.ready"), "").unwrap();
                let (mut sock, _) = listener.accept().unwrap();
                let pipe_fd = recv_fd(&sock);
                sock.write_all(&[1]).unwrap();
                drop(sock);
                drop(listener);
                let until = Instant::now() + Duration::from_secs(20);
                loop {
                    // SAFETY: writes one byte to the received pipe fd until EPIPE.
                    let n = unsafe { libc::write(pipe_fd, b"x".as_ptr().cast(), 1) };
                    if n < 0 || Instant::now() >= until {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                wait_for(
                    &dir.join("release"),
                    until.saturating_duration_since(Instant::now()),
                );
                // SAFETY: pipe_fd is an owned descriptor received via SCM_RIGHTS.
                unsafe {
                    libc::close(pipe_fd);
                }
                std::process::exit(0);
            }
            _ => {}
        }
        let dir = tempfile::tempdir().unwrap();
        let mut helper = OwnedHelper {
            child: Some(
                rerun("helper", dir.path())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            ),
            release: dir.path().join("release"),
        };
        assert!(wait_for(
            &dir.path().join("helper.ready"),
            Duration::from_secs(10)
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let child_exited = dir.path().join("child.exited");
        let trigger = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            while !child_exited.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Let the direct child finish exiting so cancellation lands during pipe drain.
            std::thread::sleep(Duration::from_millis(100));
            stop_bg.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let err = run_bounded(
            rerun("child", dir.path()),
            &["fetch"],
            1 << 20,
            Duration::from_secs(25),
            Some(&stop),
        )
        .unwrap_err();
        trigger.join().unwrap();
        assert_eq!(err.code(), "aborted", "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "abort waited too long: {:?}",
            started.elapsed()
        );
        fs::write(dir.path().join("release"), "").unwrap();
        assert!(helper.wait_reaped().success());
    }

    /// Astra r5 5: the two initial `rev-parse` repository probes run under the lease
    /// ticker, so a slow probe renews its lease and a failed renewal stops the probe
    /// before any fetch can start.
    #[cfg(unix)]
    #[test]
    fn r5_repository_probes_run_under_the_lease_ticker() {
        use std::os::unix::fs::PermissionsExt;

        struct ResetGitProgram;
        impl Drop for ResetGitProgram {
            fn drop(&mut self) {
                TEST_GIT_PROGRAM.with(|p| *p.borrow_mut() = None);
            }
        }

        let a = ground("http://example.org/probe-ok", "http://example.org/1");
        let (_s, _src, repo) = exported_repo(std::slice::from_ref(&a));
        let upstream = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&a), upstream.path());
        run_git(
            repo.path(),
            &["remote", "add", "up", upstream.path().to_str().unwrap()],
        )
        .unwrap();

        let tools = tempfile::tempdir().unwrap();
        // Part A: slow rev-parse probe renews the lease while it runs.
        let slow_git = tools.path().join("git-slow-probe");
        fs::write(
            &slow_git,
            "#!/bin/sh\nif [ \"$1\" = \"rev-parse\" ] && [ \"$2\" = \"--is-bare-repository\" ]; then\n  sleep 1.5\nfi\nexec git \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&slow_git, fs::Permissions::from_mode(0o755)).unwrap();

        let prepares = Arc::new(Mutex::new(0usize));
        let count = Arc::clone(&prepares);
        {
            let _reset = ResetGitProgram;
            TEST_GIT_PROGRAM.with(|p| *p.borrow_mut() = Some(slow_git));
            let (_d, dst) = open_temp_dataset();
            import_git_ref(
                &dst,
                repo.path(),
                &GitImportOptions {
                    renew_every: Duration::from_millis(100),
                    before_effect: Some(GitEffectHook(Arc::new(move |stage| {
                        if stage == GitImportStage::Prepare {
                            *count.lock() += 1;
                        }
                        Ok(())
                    }))),
                    ..ff_opts()
                },
            )
            .unwrap();
            assert_eq!(quad_set(&dst), HashSet::from([a]));
        }
        let calls = *prepares.lock();
        assert!(
            calls >= 2 + 4,
            "expected ticker renewals during slow rev-parse probe, got {calls}"
        );

        // Part B: a failed renewal during the probe cancels immediately and never starts fetch.
        let fetch_marker = tools.path().join("fetch-started");
        let hang_git = tools.path().join("git-hang-probe");
        fs::write(
            &hang_git,
            format!(
                "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"fetch\" ]; then\n    touch '{}'\n  fi\ndone\nif [ \"$1\" = \"rev-parse\" ] && [ \"$2\" = \"--is-bare-repository\" ]; then\n  sleep 30\nfi\nexec git \"$@\"\n",
                fetch_marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&hang_git, fs::Permissions::from_mode(0o755)).unwrap();

        {
            let _reset = ResetGitProgram;
            TEST_GIT_PROGRAM.with(|p| *p.borrow_mut() = Some(hang_git));
            let (_d, dst) = open_temp_dataset();
            let started = Instant::now();
            let err = import_git_ref(
                &dst,
                repo.path(),
                &GitImportOptions {
                    fetch_remote: Some("up".into()),
                    require_configured_remote: true,
                    git_timeout: Duration::from_secs(20),
                    renew_every: Duration::from_millis(100),
                    before_effect: Some(GitEffectHook(Arc::new(|stage| {
                        if stage == GitImportStage::Prepare {
                            return Err(GitError::Aborted("probe lease lost".into()));
                        }
                        Ok(())
                    }))),
                    ..ff_opts()
                },
            )
            .unwrap_err();
            assert_eq!(err.code(), "aborted", "{err}");
            assert!(err.to_string().contains("probe lease lost"), "{err}");
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "cancelled probe took too long: {:?}",
                started.elapsed()
            );
            assert!(
                !fetch_marker.exists(),
                "fetch must not start after probe cancellation"
            );
        }
    }

    /// Astra r5 7: unrelated Git settings larger than `MAX_CONFIG_BYTES` do not prevent a
    /// valid remote from being looked up and fetched.
    #[test]
    fn r5_large_unrelated_git_config_does_not_block_a_valid_remote() {
        // Also exercise ConfigFilterSink across 1-byte chunks with tricky prefixes.
        let mut sink = ConfigFilterSink::new("up", 1024);
        let sample = b"url\nignore\0remote.other.url\n/nope\0remote.up.url\n/ok\0url.https://a/.pushinsteadof\nx\0url.https://a/.insteadof\nhttps://b/\0";
        for byte in sample {
            assert!(sink.push(std::slice::from_ref(byte)));
        }
        let filtered = sink.into_bytes();
        assert_eq!(
            filtered,
            b"remote.up.url\n/ok\0url.https://a/.insteadof\nhttps://b/\0"
        );
        // Exercise `bounded_read` with `ConfigFilterSink` on Unix builds as well.
        let over = AtomicBool::new(false);
        let via_reader = bounded_read(
            &mut std::io::Cursor::new(sample.as_slice()),
            ConfigFilterSink::new("up", 1024),
            &over,
        )
        .unwrap();
        assert!(!over.load(Ordering::Acquire));
        assert_eq!(via_reader, filtered);

        let a = ground("http://example.org/large-config-ok", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let upstream = tempfile::tempdir().unwrap();
        exported(std::slice::from_ref(&a), upstream.path());
        run_git(
            repo.path(),
            &["remote", "add", "up", upstream.path().to_str().unwrap()],
        )
        .unwrap();

        // Append >1.5 MiB of unrelated Git config directly to `.git/config`.
        let config_path = repo.path().join(".git").join("config");
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&config_path)
            .unwrap();
        writeln!(f, "\n[sparkles-unrelated]").unwrap();
        let big_val = "x".repeat(16 * 1024);
        for i in 0..100 {
            writeln!(f, "\tentry{i} = {big_val}").unwrap();
        }
        drop(f);
        assert!(
            fs::metadata(&config_path).unwrap().len() > MAX_CONFIG_BYTES as u64,
            "fixture config must exceed MAX_CONFIG_BYTES"
        );

        let (_d, dst) = open_temp_dataset();
        import_git_ref(
            &dst,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([a]));
    }

    /// Astra r6 1: equal-length `url.<base>.insteadOf` rewrites break ties by the order of
    /// first appearance of `<base>` in `insteadOf` entries, matching Git's `make_rewrite`
    /// grouping rather than individual entry order.
    #[test]
    fn r6_instead_of_tie_breaking_follows_git_base_order() {
        let rewrites = vec![
            (b"/first/".to_vec(), b"other:".to_vec()),
            (b"/second/".to_vec(), b"base:".to_vec()),
            (b"/first/".to_vec(), b"base:".to_vec()),
        ];
        assert_eq!(resolve_instead_of(b"base:path", &rewrites), b"/first/path");

        let q_first = ground("http://example.org/r6-first", "http://example.org/1");
        let q_second = ground("http://example.org/r6-second", "http://example.org/1");
        let fixtures = tempfile::tempdir().unwrap();
        let first_root = fixtures.path().join("first");
        let second_root = fixtures.path().join("second");
        let first_repo = first_root.join("repo");
        let second_repo = second_root.join("repo");
        fs::create_dir_all(&first_repo).unwrap();
        fs::create_dir_all(&second_repo).unwrap();
        exported(std::slice::from_ref(&q_first), &first_repo);
        exported(std::slice::from_ref(&q_second), &second_repo);

        fn escape_git_config_subsection(s: &str) -> String {
            let mut out = String::with_capacity(s.len());
            for ch in s.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    c => out.push(c),
                }
            }
            out
        }
        assert_eq!(
            escape_git_config_subsection(r#"C:\Temp\first\"q\"\"#),
            r#"C:\\Temp\\first\\\"q\\\"\\"#
        );

        let first_base = format!(
            "{}{}",
            first_root.to_str().unwrap(),
            std::path::MAIN_SEPARATOR
        );
        let second_base = format!(
            "{}{}",
            second_root.to_str().unwrap(),
            std::path::MAIN_SEPARATOR
        );
        let first_escaped = escape_git_config_subsection(&first_base);
        let second_escaped = escape_git_config_subsection(&second_base);

        // Case A: interleaved `[url]` sections where `first` appears first via another
        // `insteadOf` prefix, then `second` and `first` both define `insteadOf = base:`.
        // Subsection headers are escaped per Git config rules (`\` and `"` escaped) so
        // native Windows paths and paths with special characters preserve exact bases while
        // keeping the three declarations interleaved.
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        run_git(repo.path(), &["remote", "add", "up", "base:repo"]).unwrap();
        let mut cfg = fs::OpenOptions::new()
            .append(true)
            .open(repo.path().join(".git").join("config"))
            .unwrap();
        writeln!(
            cfg,
            "\n[url \"{first_escaped}\"]\n\tinsteadOf = other:\n[url \"{second_escaped}\"]\n\tinsteadOf = base:\n[url \"{first_escaped}\"]\n\tinsteadOf = base:",
        )
        .unwrap();
        drop(cfg);

        let git_url = run_git(repo.path(), &["ls-remote", "--get-url", "up"]).unwrap();
        assert_eq!(Path::new(git_url.trim()), first_repo.as_path());

        let (_d, dst) = open_temp_dataset();
        import_git_ref(
            &dst,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([q_first]));

        // Case B: `pushInsteadOf` under `first` does not seed `insteadOf` base order, so
        // `second` appears first for `insteadOf` and wins the tie.
        let (_s2, _src2, repo2) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        run_git(repo2.path(), &["remote", "add", "up", "base:repo"]).unwrap();
        let mut cfg2 = fs::OpenOptions::new()
            .append(true)
            .open(repo2.path().join(".git").join("config"))
            .unwrap();
        writeln!(
            cfg2,
            "\n[url \"{first_escaped}\"]\n\tpushInsteadOf = other:\n[url \"{second_escaped}\"]\n\tinsteadOf = base:\n[url \"{first_escaped}\"]\n\tinsteadOf = base:",
        )
        .unwrap();
        drop(cfg2);

        let git_url2 = run_git(repo2.path(), &["ls-remote", "--get-url", "up"]).unwrap();
        assert_eq!(Path::new(git_url2.trim()), second_repo.as_path());

        let (_d2, dst2) = open_temp_dataset();
        import_git_ref(
            &dst2,
            repo2.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst2), HashSet::from([q_second]));

        // Verify Git itself unescapes a Windows-style base containing backslashes verbatim.
        let win_escaped = escape_git_config_subsection(r"C:\Temp\first/");
        run_git(repo2.path(), &["remote", "add", "win", "winbase:repo"]).unwrap();
        let mut cfg_win = fs::OpenOptions::new()
            .append(true)
            .open(repo2.path().join(".git").join("config"))
            .unwrap();
        writeln!(cfg_win, "\n[url \"{win_escaped}\"]\n\tinsteadOf = winbase:").unwrap();
        drop(cfg_win);
        let win_url = run_git(repo2.path(), &["ls-remote", "--get-url", "win"]).unwrap();
        assert_eq!(win_url.trim(), r"C:\Temp\first/repo");
    }

    /// Astra r6 2: empty `remote.<name>.url` entries follow the running Git's selection
    /// semantics (append on Git < 2.47 such as 2.43.0; reset on Git >= 2.47).
    #[test]
    fn r6_empty_remote_url_matches_running_git_semantics() {
        // Pure parser checks covering both append (Git 2.43.0) and reset (Git >= 2.47).
        let seq_first_empty_last =
            b"remote.up.url\n/first\0remote.up.url\n\0remote.up.url\n/last\0";
        let seq_first_empty = b"remote.up.url\n/first\0remote.up.url\n\0";
        let seq_empty_last = b"remote.up.url\n\0remote.up.url\n/last\0";

        assert_eq!(
            parse_configured_remote(seq_first_empty_last, "up", false)
                .unwrap()
                .effective_url,
            b"/first"
        );
        assert_eq!(
            parse_configured_remote(seq_first_empty, "up", false)
                .unwrap()
                .effective_url,
            b"/first"
        );
        assert!(matches!(
            parse_configured_remote(seq_empty_last, "up", false),
            Err(GitError::InvalidConfig(_))
        ));

        assert_eq!(
            parse_configured_remote(seq_first_empty_last, "up", true)
                .unwrap()
                .effective_url,
            b"/last"
        );
        assert!(matches!(
            parse_configured_remote(seq_first_empty, "up", true),
            Err(GitError::InvalidConfig(_))
        ));
        assert_eq!(
            parse_configured_remote(seq_empty_last, "up", true)
                .unwrap()
                .effective_url,
            b"/last"
        );

        let q_first = ground("http://example.org/r6-url-first", "http://example.org/1");
        let q_last = ground("http://example.org/r6-url-last", "http://example.org/1");
        let fixtures = tempfile::tempdir().unwrap();
        let first = fixtures.path().join("first");
        let last = fixtures.path().join("last");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&last).unwrap();
        exported(std::slice::from_ref(&q_first), &first);
        exported(std::slice::from_ref(&q_last), &last);
        let first_str = first.to_str().unwrap();
        let last_str = last.to_str().unwrap();

        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        // Sequence 1: [/first, "", /last]
        run_git(
            repo.path(),
            &["config", "--add", "remote.up1.url", first_str],
        )
        .unwrap();
        run_git(repo.path(), &["config", "--add", "remote.up1.url", ""]).unwrap();
        run_git(
            repo.path(),
            &["config", "--add", "remote.up1.url", last_str],
        )
        .unwrap();
        // Sequence 2: [/first, ""]
        run_git(
            repo.path(),
            &["config", "--add", "remote.up2.url", first_str],
        )
        .unwrap();
        run_git(repo.path(), &["config", "--add", "remote.up2.url", ""]).unwrap();
        // Sequence 3: ["", /last]
        run_git(repo.path(), &["config", "--add", "remote.up3.url", ""]).unwrap();
        run_git(
            repo.path(),
            &["config", "--add", "remote.up3.url", last_str],
        )
        .unwrap();

        let git_up1 = run_git(repo.path(), &["ls-remote", "--get-url", "up1"]).unwrap();
        let git_up1 = git_up1.trim();
        let git_resets = if git_up1 == first_str {
            false
        } else if git_up1 == last_str {
            true
        } else {
            panic!("unexpected git ls-remote --get-url output: {git_up1:?}");
        };

        // Sequence 1 must fetch the exact repository Git selects.
        let (_d1, dst1) = open_temp_dataset();
        import_git_ref(
            &dst1,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up1".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        let expected1 = if git_resets {
            q_last.clone()
        } else {
            q_first.clone()
        };
        assert_eq!(quad_set(&dst1), HashSet::from([expected1]));

        // Sequence 2: [/first, ""] fetches first when Git appends, refuses when Git resets.
        let (_d2, dst2) = open_temp_dataset();
        let res2 = import_git_ref(
            &dst2,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up2".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        );
        if git_resets {
            assert!(matches!(res2, Err(GitError::InvalidConfig(_))), "{res2:?}");
        } else {
            res2.unwrap();
            assert_eq!(quad_set(&dst2), HashSet::from([q_first]));
        }

        // Sequence 3: ["", /last] refuses empty primary when Git appends, fetches last when Git resets.
        let (_d3, dst3) = open_temp_dataset();
        let res3 = import_git_ref(
            &dst3,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up3".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        );
        if git_resets {
            res3.unwrap();
            assert_eq!(quad_set(&dst3), HashSet::from([q_last]));
        } else {
            assert!(matches!(res3, Err(GitError::InvalidConfig(_))), "{res3:?}");
        }

        // Exercise both probe outcomes through `configured_remote` regardless of the host's
        // Git version by simulating a reset-supporting and non-resetting `git` wrapper.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            struct ResetGitProgram;
            impl Drop for ResetGitProgram {
                fn drop(&mut self) {
                    TEST_GIT_PROGRAM.with(|p| *p.borrow_mut() = None);
                }
            }

            let git_repo = GitRepo::open(repo.path(), DEFAULT_GIT_TIMEOUT).unwrap();
            for (name, var, expected) in [
                ("git-reset-probe", "GIT_CONFIG_VALUE_2", last_str),
                ("git-append-probe", "GIT_CONFIG_VALUE_0", first_str),
            ] {
                let wrapper = fixtures.path().join(name);
                fs::write(
                    &wrapper,
                    format!(
                        "#!/bin/sh\nif [ \"$1\" = \"ls-remote\" ] && [ \"$2\" = \"--get-url\" ]; then\n  printf '%s\\n' \"${var}\"\n  exit 0\nfi\nexec git \"$@\"\n"
                    ),
                )
                .unwrap();
                fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
                let _reset = ResetGitProgram;
                TEST_GIT_PROGRAM.with(|p| *p.borrow_mut() = Some(wrapper));
                let cfg = configured_remote(&git_repo, "up1").unwrap();
                assert_eq!(cfg.effective_url, expected.as_bytes());
            }
        }
    }

    /// Astra r6 3: repeated `remote.<name>.uploadpack` entries keep the first value like Git
    /// rather than letting a later entry overwrite it.
    #[cfg(unix)]
    #[test]
    fn r6_repeated_uploadpack_keeps_first_like_git() {
        use std::os::unix::fs::PermissionsExt;

        let raw_two = b"remote.up.url\n/repo\0remote.up.uploadpack\n/first-up\0remote.up.uploadpack\n/second-up\0";
        assert_eq!(
            parse_configured_remote(raw_two, "up", false)
                .unwrap()
                .uploadpack,
            Some(b"/first-up".to_vec())
        );
        let raw_empty_first =
            b"remote.up.url\n/repo\0remote.up.uploadpack\n\0remote.up.uploadpack\n/second-up\0";
        assert_eq!(
            parse_configured_remote(raw_empty_first, "up", false)
                .unwrap()
                .uploadpack,
            Some(Vec::new())
        );

        let q = ground("http://example.org/r6-uploadpack", "http://example.org/1");
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        let fixtures = tempfile::tempdir().unwrap();
        let upstream = fixtures.path().join("upstream");
        fs::create_dir_all(&upstream).unwrap();
        exported(std::slice::from_ref(&q), &upstream);

        let marker1 = fixtures.path().join("first-ran");
        let marker2 = fixtures.path().join("second-ran");
        let up1 = fixtures.path().join("upload-pack-first");
        let up2 = fixtures.path().join("upload-pack-second");
        for (script, marker) in [(&up1, &marker1), (&up2, &marker2)] {
            fs::write(
                script,
                format!(
                    "#!/bin/sh\ntouch '{}'\nexec git upload-pack \"$@\"\n",
                    marker.display()
                ),
            )
            .unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
        }

        run_git(
            repo.path(),
            &["remote", "add", "up", upstream.to_str().unwrap()],
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                "--add",
                "remote.up.uploadpack",
                up1.to_str().unwrap(),
            ],
        )
        .unwrap();
        run_git(
            repo.path(),
            &[
                "config",
                "--add",
                "remote.up.uploadpack",
                up2.to_str().unwrap(),
            ],
        )
        .unwrap();

        let (_d, dst) = open_temp_dataset();
        import_git_ref(
            &dst,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap();
        assert_eq!(quad_set(&dst), HashSet::from([q]));
        assert!(marker1.exists(), "first uploadpack wrapper did not run");
        assert!(
            !marker2.exists(),
            "second uploadpack wrapper must not override first"
        );
    }

    /// Astra r6 5: oversized unrelated keys starting with `url.` (such as
    /// `url.<long>.pushinsteadof`) or `remote.<name>.` do not trip `ConfigFilterSink`'s cap,
    /// while an oversized relevant `url.<long>.insteadof` key still trips the cap.
    #[test]
    fn r6_config_filter_sink_skips_oversized_unrelated_url_keys() {
        let long = "a".repeat(200);
        let mut input = Vec::new();
        input.extend_from_slice(format!("url.{long}.pushinsteadof\nignored\0").as_bytes());
        input.extend_from_slice(format!("url.{long}.pushinsteadof\0").as_bytes());
        input.extend_from_slice(format!("remote.up.{long}\nignored\0").as_bytes());
        input.extend_from_slice(b"url.insteadof\nshort-not-relevant\0");
        input.extend_from_slice(b"remote.up.url\n/ok\0");

        // Whole-buffer push with small cap (64 < 200).
        let mut sink = ConfigFilterSink::new("up", 64);
        assert!(sink.push(&input));
        assert_eq!(sink.into_bytes(), b"remote.up.url\n/ok\0");

        // 1-byte chunk push with small cap (64 < 200).
        let mut sink_1b = ConfigFilterSink::new("up", 64);
        for b in &input {
            assert!(sink_1b.push(std::slice::from_ref(b)));
        }
        assert_eq!(sink_1b.into_bytes(), b"remote.up.url\n/ok\0");

        // An oversized *relevant* `url.<long>.insteadof` key MUST still trip the cap.
        let relevant_over = format!("url.{long}.insteadof\nfoo\0");
        let mut sink_over = ConfigFilterSink::new("up", 64);
        assert!(!sink_over.push(relevant_over.as_bytes()));

        let mut sink_over_1b = ConfigFilterSink::new("up", 64);
        let mut tripped = false;
        for b in relevant_over.as_bytes() {
            if !sink_over_1b.push(std::slice::from_ref(b)) {
                tripped = true;
                break;
            }
        }
        assert!(
            tripped,
            "oversized relevant url.<long>.insteadof must trip cap"
        );
    }

    /// Astra r6 6 and r7 3: dropping `OwnedHelper` terminates and reaps the owned helper
    /// promptly even when the peer never connects and the helper is still blocked in
    /// `accept()`. The drop runs on a helper thread under a bounded `recv_timeout` (with an
    /// independent helper deadline) so a regression to a wait-only drop fails fast instead of
    /// hanging the test runner.
    #[cfg(unix)]
    #[test]
    fn r6_owned_helper_drop_terminates_helper_blocked_in_accept() {
        const ROLE: &str = "SPARKLES_TEST_ACCEPT_DROP_ROLE";
        const DIR: &str = "SPARKLES_TEST_ACCEPT_DROP_DIR";
        let name = concat!(
            module_path!(),
            "::r6_owned_helper_drop_terminates_helper_blocked_in_accept"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var(ROLE).as_deref() == Ok("helper") {
            let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
            // SAFETY: setsid and alarm take no pointers and only affect this helper process.
            unsafe {
                libc::setsid();
                libc::alarm(30);
            }
            let listener = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
            fs::write(dir.join("helper.pid"), std::process::id().to_string()).unwrap();
            // Block waiting for a peer that never connects (bounded by alarm as a safety net).
            let _ = listener.accept();
            std::process::exit(0);
        }

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("sock");
        let me = std::env::current_exe().unwrap();
        let helper_child = Command::new(&me)
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(ROLE, "helper")
            .env(DIR, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let helper_pid = helper_child.id() as libc::pid_t;
        let guard = OwnedHelper {
            child: Some(helper_child),
            release: dir.path().join("release"),
        };

        let ready = dir.path().join("helper.pid");
        let until = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < until, "helper did not reach accept()");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Drop the guard on a helper thread with a bounded wait so a regression to a
        // wait-only drop fails fast rather than hanging indefinitely.
        let started = Instant::now();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let dropper = std::thread::spawn(move || {
            drop(guard);
            let _ = done_tx.send(());
        });
        if done_rx.recv_timeout(Duration::from_secs(5)).is_err() {
            // Wake the blocked accept() so the drop thread can finish reaping cleanly before
            // this test fails.
            let _ = std::os::unix::net::UnixStream::connect(&sock_path);
            let _ = dropper.join();
            panic!(
                "OwnedHelper drop hung past 5s (elapsed {:?})",
                started.elapsed()
            );
        }
        dropper.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "OwnedHelper drop took too long: {:?}",
            started.elapsed()
        );
        // SAFETY: signal 0 only probes whether the reaped helper PID still exists.
        let alive = unsafe { libc::kill(helper_pid, 0) };
        assert_eq!(alive, -1, "helper PID {helper_pid} survived guard drop");
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    /// Astra r7 1: when `probe_empty_url_resets` fails because repository configuration is
    /// malformed (such as a valueless `url.<base>.insteadOf` whose base carries credentials),
    /// the returned `GitError::GitCommand` retains Git's exit status and withholds raw stderr
    /// in both `Display` and `Debug`.
    #[test]
    fn r7_empty_url_probe_failure_withholds_credential_bearing_stderr() {
        let (_s, _src, repo) =
            exported_repo(&[ground("http://example.org/x", "http://example.org/1")]);
        run_git(repo.path(), &["config", "--add", "remote.up.url", ""]).unwrap();
        let mut cfg = fs::OpenOptions::new()
            .append(true)
            .open(repo.path().join(".git").join("config"))
            .unwrap();
        writeln!(
            cfg,
            "\n[url \"https://user:r7-probe-secret-marker@example.invalid/\"]\n\tinsteadOf"
        )
        .unwrap();
        drop(cfg);

        // Non-vacuous check: raw git fails on the malformed rewrite and prints the URL in stderr.
        let raw_err = run_git(repo.path(), &["ls-remote", "--get-url", "--", "up"]).unwrap_err();
        let GitError::GitCommand {
            status: raw_status,
            stderr: raw_stderr,
            ..
        } = raw_err
        else {
            panic!("expected raw git ls-remote failure, got {raw_err:?}");
        };
        assert!(
            raw_status.is_some_and(|c| c != 0),
            "expected non-zero exit status from raw git: {raw_status:?}"
        );
        assert!(
            raw_stderr.contains("r7-probe-secret-marker"),
            "expected raw git stderr to include the malformed rewrite URL: {raw_stderr:?}"
        );

        let (_d, dst) = open_temp_dataset();
        let err = import_git_ref(
            &dst,
            repo.path(),
            &GitImportOptions {
                fetch_remote: Some("up".into()),
                require_configured_remote: true,
                ..ff_opts()
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "git-command-failed", "{err:?}");
        let GitError::GitCommand { args, status, .. } = &err else {
            panic!("expected GitCommand error, got {err:?}");
        };
        assert_eq!(args, &["ls-remote", "--get-url"]);
        assert_eq!(*status, raw_status, "probe error must retain exit status");

        let display = err.to_string();
        let debug = format!("{err:?}");
        assert!(!display.contains("r7-probe-secret-marker"), "{display}");
        assert!(!debug.contains("r7-probe-secret-marker"), "{debug}");
        assert!(!display.contains("example.invalid"), "{display}");
        assert!(!debug.contains("example.invalid"), "{debug}");
        assert!(display.contains("withheld"), "{display}");
        assert!(debug.contains("withheld"), "{debug}");
    }
}
