//! Git ref import onto `git/<remote>/<ref>` tracking branches with F09 merges
//! (F25 Phase 3, roadmap item 460).
//!
//! Imports a canonical tree ([`crate::git::profile`]) from any Git commit or ref into a
//! Sparkles tracking branch named `git/<remote>/<ref>` as a net-change commit, without
//! mutating the Git repository's working tree or index. Optionally merges the tracking
//! branch into a target Sparkles branch using [F09](crate::branch) with a configurable
//! fast-forward or three-way merge policy.

use crate::Dataset;
use crate::branch::{
    BranchOptions, ConflictScope, MAIN, MergeOptions, MergeOutcome, Take,
    valid_name as valid_branch_name,
};
use crate::git::profile::{
    ReadOptions, collect_dataset_quads, read_git_tree_with, try_datasets_isomorphic,
    validate_relative_path,
};
use crate::git::{GitError, GitResult};
use crate::guard::WriteOptions;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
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
];

/// Merge policy applied to the target Sparkles branch after updating `git/<remote>/<ref>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitMergePolicy {
    /// Update `git/<remote>/<ref>` only; do not merge into a target branch.
    #[default]
    None,
    /// Merge `git/<remote>/<ref>` into `target_branch` only when it can fast-forward.
    /// Fails with [`GitError::NotFastForward`] if the target branch has diverged.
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

/// Options for [`import_git_ref`] and [`Dataset::import_git_ref`].
#[derive(Clone, Debug)]
pub struct GitImportOptions {
    /// Logical remote name used in `git/<remote>/<ref>` (default: `"origin"`).
    pub remote: String,
    /// Git ref or commit SHA to import (e.g. `"main"`, `"refs/heads/main"`, `"refs/tags/v1"`).
    pub git_ref: String,
    /// Optional override for the `<ref>` suffix of `git/<remote>/<ref>`.
    /// When `None`, derived by stripping `refs/heads/` or `refs/remotes/<remote>/` from `git_ref`.
    pub tracking_ref_name: Option<String>,
    /// Optional Git remote name or URL to fetch from before resolving `git_ref`.
    /// When `None`, `git_ref` is resolved directly from the local repository.
    pub fetch_remote: Option<String>,
    /// Target Sparkles branch for F09 merge (default: `Some("main")`).
    /// Also used as the upstream branch when creating `git/<remote>/<ref>` for the first time.
    pub target_branch: Option<String>,
    /// Merge policy after updating the tracking branch (default: [`GitMergePolicy::None`]).
    pub merge_policy: GitMergePolicy,
    /// Conflict granularity for [`GitMergePolicy::Merge`] (default: [`ConflictScope::Cell`]).
    pub conflict_scope: ConflictScope,
    /// Automatic conflict resolution rule for [`GitMergePolicy::Merge`] (`None`: fail on conflicts).
    pub on_conflict: Option<Take>,
    /// Strict canonical tree reader options (format version, checksums, size/quad limits).
    pub read_options: ReadOptions,
    /// Optional commit author override (default: derived from the Git commit author).
    pub author: Option<String>,
    /// Optional commit message override (default: derived from the Git commit subject + trailers).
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

/// Normalize a Git ref and remote name into a valid Sparkles tracking branch name
/// `git/<remote>/<ref>`.
pub fn tracking_branch_name(remote: &str, git_ref: &str) -> GitResult<String> {
    if !sparkles_core::history::valid_name(remote) {
        return Err(GitError::InvalidConfig(format!(
            "invalid remote name {remote:?}: expected [A-Za-z0-9][A-Za-z0-9._-]{{0,63}}"
        )));
    }
    let normalized = normalize_tracking_ref(remote, git_ref)?;
    let branch = format!("git/{remote}/{normalized}");
    if !valid_branch_name(&branch) {
        return Err(GitError::InvalidConfig(format!(
            "tracking branch name {branch:?} is not a valid Sparkles branch name"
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

fn normalize_tracking_ref(remote: &str, raw_ref: &str) -> GitResult<String> {
    validate_git_ref(raw_ref)?;
    let remote_prefix = format!("refs/remotes/{remote}/");
    let stripped = raw_ref
        .strip_prefix("refs/heads/")
        .or_else(|| raw_ref.strip_prefix(&remote_prefix))
        .or_else(|| raw_ref.strip_prefix("refs/"))
        .unwrap_or(raw_ref);
    if stripped.is_empty() || stripped.starts_with('/') || stripped.ends_with('/') {
        return Err(GitError::InvalidConfig(format!(
            "git ref {raw_ref:?} cannot be mapped to a tracking branch"
        )));
    }
    Ok(stripped.to_string())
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
    validate_git_ref(&options.git_ref)?;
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
    if options.merge_policy != GitMergePolicy::None && target_branch == tracking_branch {
        return Err(GitError::InvalidConfig(
            "target_branch cannot equal the tracking branch".into(),
        ));
    }

    // Verify repo_dir is a valid Git repository (supports both non-bare and bare repos).
    verify_git_repo(repo_dir)?;

    // Optional fetch before resolving ref.
    let resolve_ref = if let Some(fetch_from) = options.fetch_remote.as_deref() {
        validate_fetch_remote(fetch_from)?;
        run_git(
            repo_dir,
            &[
                "-c",
                "protocol.ext.allow=never",
                "fetch",
                "--no-tags",
                "--",
                fetch_from,
                &options.git_ref,
            ],
        )?;
        "FETCH_HEAD".to_string()
    } else {
        options.git_ref.clone()
    };

    let meta = resolve_commit_meta(repo_dir, &resolve_ref)?;

    // Extract the canonical tree from the Git commit object into a private temp directory
    // without touching the repository's working tree or index.
    let tmp = tempfile::tempdir().map_err(|e| GitError::io(repo_dir, e))?;
    extract_canonical_tree_from_commit(repo_dir, &meta.sha, tmp.path(), &options.read_options)?;

    // Strictly validate and parse the canonical tree (version check, checksums, RDF, bnodes).
    let tree = read_git_tree_with(tmp.path(), &options.read_options)?;

    // Ensure the tracking branch `git/<remote>/<ref>` exists, creating it from `target_branch`
    // so that F09 merges have a common merge base.
    let (tracking_info, branch_created) = match dataset.branch_info(&tracking_branch) {
        Ok(info) => (info, false),
        Err(crate::Error::Branch(ref b)) if b.code == "no-such-branch" => {
            let info = dataset.create_branch(
                &tracking_branch,
                &BranchOptions {
                    from: target_branch.to_string(),
                    note: Some(format!(
                        "Git tracking branch for {}/{}",
                        options.remote, options.git_ref
                    )),
                    ..BranchOptions::default()
                },
            )?;
            (info, true)
        }
        Err(e) => return Err(GitError::Store(e)),
    };

    let tracking_ds = dataset.branch(&tracking_branch)?;
    let current_quads = collect_dataset_quads(&tracking_ds)?;
    let current_prefixes = tracking_ds.prefixes();

    // Check if the tracking branch already holds an isomorphic dataset and identical prefixes.
    let (already_imported, tracking_head_seq, quads_inserted, quads_deleted, prefixes_updated) = {
        let same_quads =
            try_datasets_isomorphic(current_quads.iter().cloned(), tree.quads.iter().cloned())?;
        let same_prefixes = current_prefixes == tree.prefixes;
        if same_quads && same_prefixes {
            let head_seq = tracking_info.head.as_ref().map(|h| h.seq).unwrap_or(0);
            (true, head_seq, 0, 0, 0)
        } else {
            let (to_delete, to_insert) = compute_net_change(&current_quads, &tree.quads)?;
            let mut write_opts = WriteOptions::default();
            let sanitize_single_line = |s: &str| -> String {
                s.chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            write_opts.author = Some(
                options
                    .author
                    .clone()
                    .unwrap_or_else(|| {
                        let raw = if meta.author_email.is_empty() {
                            meta.author_name.clone()
                        } else {
                            format!("{} <{}>", meta.author_name, meta.author_email)
                        };
                        sanitize_single_line(&raw)
                    })
                    .into(),
            );
            write_opts.message = Some(
                options
                    .message
                    .clone()
                    .unwrap_or_else(|| {
                        let subj = if meta.subject.is_empty() {
                            format!("Import {}/{}", options.remote, options.git_ref)
                        } else {
                            sanitize_single_line(&meta.subject)
                        };
                        let short_sha = &meta.sha[..12.min(meta.sha.len())];
                        format!(
                            "{subj} [git-remote={} git-ref={} git-commit={short_sha}]",
                            options.remote, options.git_ref
                        )
                    })
                    .into(),
            );

            let prefixes_changed = count_prefix_changes(&current_prefixes, &tree.prefixes);
            let del_count = to_delete.len() as u64;
            let ins_count = to_insert.len() as u64;
            let (_, receipt) = tracking_ds.transaction_receipt_with(write_opts, |tx| {
                for q in &to_delete {
                    tx.remove(q.as_ref())?;
                }
                for q in &to_insert {
                    tx.insert(q.as_ref())?;
                }
                if !same_prefixes {
                    tx.stage_prefixes(tree.prefixes.clone());
                }
                Ok(())
            })?;
            (
                false,
                receipt.commit.seq,
                ins_count,
                del_count,
                prefixes_changed,
            )
        }
    };

    // Optional F09 merge onto `target_branch`.
    let merge_summary = match options.merge_policy {
        GitMergePolicy::None => None,
        GitMergePolicy::FastForward | GitMergePolicy::Merge => {
            let mut merge_opts = MergeOptions {
                ff_only: options.merge_policy == GitMergePolicy::FastForward,
                scope: options.conflict_scope,
                on_conflict: options.on_conflict.clone(),
                ..MergeOptions::default()
            };
            merge_opts.write.message = Some(
                format!(
                    "Merge {tracking_branch} ({}) into {target_branch}",
                    &meta.sha[..12.min(meta.sha.len())]
                )
                .into(),
            );
            let outcome = match dataset.merge(&tracking_branch, target_branch, &merge_opts) {
                Ok(outcome) => outcome,
                Err(crate::Error::Branch(ref b)) if b.code == "not-fast-forward" => {
                    return Err(GitError::NotFastForward(b.message.clone()));
                }
                Err(e) => return Err(GitError::Store(e)),
            };
            match outcome {
                MergeOutcome::UpToDate(r) => Some(GitImportMergeSummary {
                    target_branch: target_branch.to_string(),
                    merged: false,
                    up_to_date: true,
                    fast_forward: r.fast_forward,
                    target_head_seq: r.target.seq,
                    inserted: 0,
                    deleted: 0,
                    conflicts_found: 0,
                    conflicts_resolved: 0,
                }),
                MergeOutcome::Merged(r) => Some(GitImportMergeSummary {
                    target_branch: target_branch.to_string(),
                    merged: true,
                    up_to_date: false,
                    fast_forward: r.fast_forward,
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
                MergeOutcome::Conflicts(report) => {
                    return Err(GitError::MergeConflict(report));
                }
            }
        }
    };

    Ok(GitImportReport {
        remote: options.remote.clone(),
        git_ref: options.git_ref.clone(),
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

fn validate_fetch_remote(remote: &str) -> GitResult<()> {
    if remote.is_empty() || remote.len() > 2048 {
        return Err(GitError::InvalidConfig(
            "fetch_remote must be between 1 and 2048 bytes".into(),
        ));
    }
    if remote.starts_with('-') || remote.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(GitError::InvalidConfig(format!(
            "fetch_remote {remote:?} contains forbidden syntax"
        )));
    }
    let lower = remote.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.contains("::ext::") {
        return Err(GitError::InvalidConfig(
            "git ext:: transport is forbidden".into(),
        ));
    }
    Ok(())
}

fn verify_git_repo(repo_dir: &Path) -> GitResult<()> {
    if !repo_dir.exists() {
        return Err(GitError::InvalidConfig(format!(
            "git repository {} does not exist",
            repo_dir.display()
        )));
    }
    let out = run_git(repo_dir, &["rev-parse", "--git-dir"])?;
    if out.trim().is_empty() {
        return Err(GitError::InvalidConfig(format!(
            "{} is not a git repository",
            repo_dir.display()
        )));
    }
    Ok(())
}

fn resolve_commit_meta(repo_dir: &Path, git_ref: &str) -> GitResult<GitCommitMeta> {
    let spec = format!("{git_ref}^{{commit}}");
    let sha = run_git(
        repo_dir,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    )?
    .trim()
    .to_string();
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GitError::InvalidConfig(format!(
            "resolved git object {sha:?} is not a 40-hex commit SHA"
        )));
    }
    // Use NUL delimiters so commit subjects/names with newlines cannot break parsing.
    let raw = run_git_bytes(repo_dir, &["show", "-s", "--format=%an%x00%ae%x00%s", &sha])?;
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

/// Extract `.sparkles-git/` and `graphs/` from `commit_sha` into `dest_dir` safely using
/// `git ls-tree -r -z` + `git cat-file blob`, refusing symlinks, submodules, path traversal,
/// and oversized trees.
fn extract_canonical_tree_from_commit(
    repo_dir: &Path,
    commit_sha: &str,
    dest_dir: &Path,
    read_options: &ReadOptions,
) -> GitResult<()> {
    let listing = run_git_bytes(repo_dir, &["ls-tree", "-r", "-l", "-z", commit_sha])?;
    let mut total_bytes: u64 = 0;
    let mut saw_manifest = false;

    for record in listing.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(GitError::InvalidManifest(
                "malformed git ls-tree output".into(),
            ));
        };
        let header = std::str::from_utf8(&record[..tab_pos])
            .map_err(|_| GitError::InvalidManifest("non-UTF-8 git ls-tree header".into()))?;
        let rel_path =
            std::str::from_utf8(&record[tab_pos + 1..]).map_err(|_| GitError::UnsafePath {
                path: "<non-utf8>".into(),
                reason: "git tree path is not valid UTF-8".into(),
            })?;

        // Only extract files under `.sparkles-git/` or `graphs/`. Other repo files
        // (such as README.md, .github/workflows, LICENSE) are ignored cleanly.
        let in_profile = rel_path.starts_with(".sparkles-git/") || rel_path.starts_with("graphs/");
        if !in_profile {
            continue;
        }

        // Validate relative path syntax (no .., no leading /, no NUL, no backslashes).
        validate_relative_path(rel_path)?;

        let mut fields = header.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let kind = fields.next().unwrap_or("");
        let oid = fields.next().unwrap_or("");
        let size_str = fields.next().unwrap_or("-");

        if mode != "100644" && mode != "100755" {
            return Err(GitError::UnsafePath {
                path: rel_path.to_string(),
                reason: format!("git tree entry has non-regular mode {mode:?}"),
            });
        }
        if kind != "blob" {
            return Err(GitError::UnsafePath {
                path: rel_path.to_string(),
                reason: format!("git tree entry has non-blob object type {kind:?}"),
            });
        }
        let blob_size: u64 = size_str.parse().map_err(|_| {
            GitError::InvalidManifest(format!("invalid blob size {size_str:?} for {rel_path}"))
        })?;

        if rel_path == ".sparkles-git/manifest.json" {
            saw_manifest = true;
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

        let blob = run_git_bytes(repo_dir, &["cat-file", "blob", oid])?;
        if blob.len() as u64 != blob_size {
            return Err(GitError::InvalidManifest(format!(
                "git blob size mismatch for {rel_path}"
            )));
        }

        let out_path = dest_dir.join(rel_path);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| GitError::io(parent, e))?;
        }
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)
            .map_err(|e| GitError::io(&out_path, e))?;
        f.write_all(&blob).map_err(|e| GitError::io(&out_path, e))?;
    }

    if !saw_manifest {
        return Err(GitError::InvalidManifest(format!(
            "commit {commit_sha} does not contain .sparkles-git/manifest.json"
        )));
    }
    Ok(())
}

fn run_git(repo_dir: &Path, args: &[&str]) -> GitResult<String> {
    let bytes = run_git_bytes(repo_dir, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn run_git_bytes(repo_dir: &Path, args: &[&str]) -> GitResult<Vec<u8>> {
    let mut cmd = Command::new("git");
    for var in GIT_ENV_SCRUB {
        cmd.env_remove(var);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.current_dir(repo_dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd.output().map_err(|e| GitError::GitCommand {
        args: args.iter().map(|s| (*s).to_string()).collect(),
        status: None,
        stderr: e.to_string(),
    })?;
    if !output.status.success() {
        return Err(GitError::GitCommand {
            args: args.iter().map(|s| (*s).to_string()).collect(),
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output.stdout)
}

fn term_has_blank_node(term: &Term) -> bool {
    match term {
        Term::BlankNode(_) => true,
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

/// Compute the minimal net-change `(to_delete, to_insert)` from `current` to `target`.
/// Ground quads use exact set difference; blank-node quads are skipped when the blank-node
/// subsets are already isomorphic, and otherwise replaced atomically as a set to preserve
/// exact cross-graph blank-node isomorphism.
fn compute_net_change(current: &[Quad], target: &[Quad]) -> GitResult<(Vec<Quad>, Vec<Quad>)> {
    let mut cur_ground = HashSet::new();
    let mut cur_bnode = Vec::new();
    for q in current {
        if quad_has_blank_node(q) {
            cur_bnode.push(q.clone());
        } else {
            cur_ground.insert(q.clone());
        }
    }

    let mut tgt_ground = HashSet::new();
    let mut tgt_bnode = Vec::new();
    for q in target {
        if quad_has_blank_node(q) {
            tgt_bnode.push(q.clone());
        } else {
            tgt_ground.insert(q.clone());
        }
    }

    let mut to_delete: Vec<Quad> = cur_ground.difference(&tgt_ground).cloned().collect();
    let mut to_insert: Vec<Quad> = tgt_ground.difference(&cur_ground).cloned().collect();

    let bnodes_same = if cur_bnode.is_empty() && tgt_bnode.is_empty() {
        true
    } else if cur_bnode.len() != tgt_bnode.len() {
        false
    } else {
        try_datasets_isomorphic(cur_bnode.iter().cloned(), tgt_bnode.iter().cloned())?
    };

    if !bnodes_same {
        to_delete.extend(cur_bnode);
        to_insert.extend(tgt_bnode);
    }

    Ok((to_delete, to_insert))
}

fn count_prefix_changes(
    current: &std::collections::BTreeMap<String, String>,
    target: &std::collections::BTreeMap<String, String>,
) -> usize {
    let mut changed = 0usize;
    for (k, v) in target {
        if current.get(k) != Some(v) {
            changed += 1;
        }
    }
    for k in current.keys() {
        if !target.contains_key(k) {
            changed += 1;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{
        CanonicalSyntax, GitExportMode, GitExportOptions, datasets_isomorphic, export_branch_to_git,
    };
    use crate::store::{Store, StoreOptions};
    use oxrdf::{BlankNode, Literal, NamedNode};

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
}
