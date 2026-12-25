//! Commit publication, crash-recoverable pending journals, and continuation validation.

use super::*;

/// Crash-recoverable publication intent written before moving a Git ref or switching the
/// working tree checkout so a failure or interruption at any point can be cleanly
/// reconciled on retry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingPublication {
    pub(super) format_version: u32,
    /// Unique ownership token recorded inside `.git/index.lock` while this publication
    /// holds the Git index lock, allowing crash recovery to reclaim its own stale lock
    /// while refusing active or foreign locks.
    pub(super) index_lock_token: String,
    pub(super) mapping_path: PathBuf,
    /// Deepest existing mapping directory before this publication created any parents.
    pub(super) mapping_sync_base: PathBuf,
    pub(super) ref_name: String,
    pub(super) old_ref_sha: Option<String>,
    /// Commit that was checked out in HEAD / `.git/index` / worktree before this sync
    /// started (may differ from `old_ref_sha` when switching from another branch, or be
    /// `None` on an unborn checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prev_checkout_sha: Option<String>,
    /// Symbolic `HEAD` ref before this sync started (if `HEAD` was symbolic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prev_head_ref: Option<String>,
    pub(super) new_commit_sha: String,
    /// Updated mapping to persist, or `None` for a journaled no-op branch switch where the
    /// ref and mapping did not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mapping: Option<CommitMapping>,
}

impl PendingPublication {
    // The atomic mapping write flushes its immediate parent. Each new directory also
    // needs its name flushed in its own parent, up to the base recorded before mkdir.
    pub(super) fn sync_mapping_ancestors(&self, abandoning: bool) -> GitResult<()> {
        for dir in self
            .mapping_path
            .ancestors()
            .skip(2)
            .take_while(|dir| dir.starts_with(&self.mapping_sync_base))
        {
            match checkout_sync_dir(dir) {
                Ok(()) => {}
                // A pre-ref interruption can leave only a prefix of the intended directories.
                Err(e) if abandoning && e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(GitError::io(dir, e)),
            }
        }
        Ok(())
    }

    pub(super) fn abandon(&self, pending_path: &Path) -> GitResult<()> {
        self.sync_mapping_ancestors(true)?;
        remove_pending_file(pending_path)
    }
}

pub(super) fn max_pending_journal_bytes(max_mapping_bytes: u64) -> u64 {
    max_mapping_bytes.saturating_add(64 * 1024)
}

pub(super) fn serialize_pending_bounded(
    pending: &PendingPublication,
    max_mapping_bytes: u64,
) -> GitResult<Vec<u8>> {
    // Compact JSON guarantees an in-limit pretty-printed mapping never expands past the
    // journal ceiling due to nested indentation.
    let bytes = serde_json::to_vec(pending).map_err(|e| {
        GitError::InvalidMapping(format!("failed to serialize pending record: {e}"))
    })?;
    let max_pending = max_pending_journal_bytes(max_mapping_bytes);
    if bytes.len() as u64 > max_pending {
        return Err(GitError::InvalidMapping(format!(
            "pending publication journal ({} bytes) exceeds maximum journal size ({max_pending} bytes)",
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// Inputs of [`build_and_publish_commit`].
pub(super) struct PublishCommitRequest<'a> {
    pub(super) clean_repo: &'a Path,
    pub(super) canon_repo: &'a Path,
    pub(super) git_dir: &'a Path,
    pub(super) ref_name: &'a str,
    pub(super) git_branch: &'a str,
    pub(super) old_ref_sha: Option<&'a str>,
    pub(super) snapshot: &'a Snapshot,
    pub(super) branch_prefixes: &'a BTreeMap<String, String>,
    pub(super) write_opts: &'a WriteOptions,
    pub(super) message: &'a str,
    pub(super) author_name: &'a str,
    pub(super) author_email: &'a str,
    pub(super) timestamp_ms: i64,
    pub(super) entry_template: CommitMappingEntry,
    pub(super) prior_entries: &'a [CommitMappingEntry],
    pub(super) dataset_id: Uuid,
    pub(super) target_branch: &'a str,
    pub(super) branch_id: Uuid,
    pub(super) syntax: CanonicalSyntax,
    pub(super) max_mapping_bytes: u64,
    pub(super) mapping_path: &'a Path,
    pub(super) mapping_sync_base: &'a Path,
    pub(super) pending_path: &'a Path,
}

/// Build a canonical tree in an isolated staging directory, assemble its Git tree object in
/// an isolated temporary `GIT_INDEX_FILE` (never reading or writing `.git/index`), create a
/// single-parent/orphan commit via `git commit-tree`, record a crash-recoverable pending
/// publication journal, advance the target ref via compare-and-swap `git update-ref`,
/// persist `mapping_path`, sync the working tree byte-exact without filters, and clear the
/// pending journal.
pub(super) fn build_and_publish_commit(
    req: PublishCommitRequest<'_>,
) -> GitResult<(String, CommitMappingEntry)> {
    let PublishCommitRequest {
        clean_repo,
        canon_repo,
        git_dir,
        ref_name,
        git_branch,
        old_ref_sha,
        snapshot,
        branch_prefixes,
        write_opts,
        message,
        author_name,
        author_email,
        timestamp_ms,
        mut entry_template,
        prior_entries,
        dataset_id,
        target_branch,
        branch_id,
        syntax,
        max_mapping_bytes,
        mapping_path,
        mapping_sync_base,
        pending_path,
    } = req;
    // 1. Write the canonical profile tree inside an isolated temporary staging directory
    //    under canonical absolute `git_dir` so any canonicalization, format, or size error
    //    leaves `clean_repo` untouched and `git -C` works for relative `repo_dir` paths.
    let sparkles_dir = ensure_child_dir_no_symlink(git_dir, DEFAULT_SPARKLES_GIT_SUBDIR)?;
    let staging_parent = ensure_child_dir_no_symlink(&sparkles_dir, DEFAULT_STAGING_SUBDIR)?;
    let stage_dir = tempfile::Builder::new()
        .prefix("tree-")
        .tempdir_in(&staging_parent)
        .map_err(|e| GitError::io(&staging_parent, e))?;

    let (manifest, _) =
        write_snapshot_git_tree_tracked(snapshot, branch_prefixes, stage_dir.path(), write_opts)?;

    // 2. Preflight the repository working tree and verify `mapping_path` never overlaps
    //    any published or previously tracked worktree path BEFORE publishing any Git commit.
    let mut new_paths: Vec<&str> = Vec::with_capacity(1 + manifest.graphs.len());
    new_paths.push(MANIFEST_REL_PATH);
    for entry in &manifest.graphs {
        new_paths.push(entry.path.as_str());
    }
    let prev_head_sha = git_rev_parse_opt(clean_repo, "HEAD")?;
    let prev_head_ref = git_symbolic_ref_opt(clean_repo);
    let old_tracked = list_tracked_paths_in_commit(clean_repo, prev_head_sha.as_deref())?;
    for rel in new_paths
        .iter()
        .copied()
        .chain(old_tracked.iter().map(String::as_str))
    {
        if mapping_path == canon_repo.join(rel) {
            return Err(GitError::UnsafePath {
                path: mapping_path.display().to_string(),
                reason: format!("mapping path must not alias repository tracked path {rel:?}"),
            });
        }
    }
    preflight_worktree_collisions(clean_repo, &old_tracked, &new_paths)?;

    // 3. Hash every staged file directly into Git's object database without filters and
    //    assemble a Git tree object using an isolated temporary `GIT_INDEX_FILE`.
    let mut index_lines = String::new();
    for rel in &new_paths {
        let staged_file = stage_dir.path().join(rel);
        let staged_str = staged_file.to_string_lossy();
        let oid = run_git(
            clean_repo,
            &["hash-object", "-w", "--no-filters", "--", &staged_str],
            &[],
        )?;
        let oid = oid.trim();
        index_lines.push_str("100644 ");
        index_lines.push_str(oid);
        index_lines.push('\t');
        index_lines.push_str(rel);
        index_lines.push('\n');
    }

    let tmp_index = tempfile::Builder::new()
        .prefix("index-")
        .tempfile_in(&staging_parent)
        .map_err(|e| GitError::io(&staging_parent, e))?;
    let tmp_index_path = tmp_index.into_temp_path();
    // Remove the empty placeholder so Git creates a fresh index file cleanly.
    let _ = fs::remove_file(&tmp_index_path);
    let tmp_index_str = tmp_index_path.to_string_lossy().into_owned();
    let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    run_git_with_stdin(
        clean_repo,
        &["update-index", "--add", "--index-info"],
        &idx_env,
        index_lines.as_bytes(),
    )?;
    let tree_oid = run_git(clean_repo, &["write-tree"], &idx_env)?;
    let tree_oid = tree_oid.trim().to_string();
    drop(tmp_index_path);

    // 4. Create the exact commit object with `git commit-tree` (never consulting
    //    `.git/index`, hooks, `MERGE_HEAD`, or message cleanup).
    let secs = timestamp_ms.div_euclid(1000).max(0);
    let git_date = format!("{secs} +0000");
    let commit_envs = [
        ("GIT_AUTHOR_NAME", author_name),
        ("GIT_AUTHOR_EMAIL", author_email),
        ("GIT_AUTHOR_DATE", git_date.as_str()),
        ("GIT_COMMITTER_NAME", author_name),
        ("GIT_COMMITTER_EMAIL", author_email),
        ("GIT_COMMITTER_DATE", git_date.as_str()),
    ];
    let mut commit_args: Vec<&str> = vec!["commit-tree", &tree_oid];
    if let Some(parent) = old_ref_sha {
        commit_args.push("-p");
        commit_args.push(parent);
    }
    let new_commit_sha =
        run_git_with_stdin(clean_repo, &commit_args, &commit_envs, message.as_bytes())?
            .trim()
            .to_string();

    entry_template.git_sha = new_commit_sha.clone();
    let mut next_entries = prior_entries.to_vec();
    next_entries.push(entry_template.clone());
    let next_mapping = CommitMapping {
        format_version: MAPPING_FORMAT_VERSION,
        profile: MAPPING_PROFILE_NAME.to_string(),
        dataset_id,
        branch: target_branch.to_string(),
        branch_id,
        git_branch: git_branch.to_string(),
        syntax,
        entries: next_entries,
    };

    // 5. Re-check repository clean state right before publication so any concurrent `git add`
    //    or tracked-file edit made during canonicalization aborts cleanly without moving the
    //    ref or clobbering local work, and size-check both the mapping and pending journal.
    ensure_clean_git_state(clean_repo, git_dir)?;
    let next_mapping_bytes = next_mapping.serialize_bounded(max_mapping_bytes)?;

    // 6. Persist the ancestry needed for recovery before creating any mapping
    //    directories. Directory creation errors still precede the ref update.
    let lock_token = Uuid::new_v4().to_string();
    let pending = PendingPublication {
        format_version: PENDING_PUBLICATION_FORMAT_VERSION,
        index_lock_token: lock_token.clone(),
        mapping_path: mapping_path.to_path_buf(),
        mapping_sync_base: mapping_sync_base.to_path_buf(),
        ref_name: ref_name.to_string(),
        old_ref_sha: old_ref_sha.map(str::to_string),
        prev_checkout_sha: prev_head_sha.clone(),
        prev_head_ref: prev_head_ref.clone(),
        new_commit_sha: new_commit_sha.clone(),
        mapping: Some(next_mapping),
    };
    let pending_bytes = serialize_pending_bounded(&pending, max_mapping_bytes)?;
    let mapping_parent = effective_parent(mapping_path)?;
    write_pending_publication(pending_path, &pending_bytes, canon_repo)?;
    if let Err(err) = ensure_dir_no_symlink(&mapping_parent) {
        pending.abandon(pending_path)?;
        return Err(err);
    }

    #[cfg(test)]
    test_hooks::before_update_ref()?;

    // 7. Compare-and-swap ref update: fails atomically if another writer moved the ref.
    let expected_old = old_ref_sha.unwrap_or("");
    if let Err(err) = run_git(
        clean_repo,
        &["update-ref", ref_name, &new_commit_sha, expected_old],
        &[],
    ) {
        // Ref did not advance; clean up pending journal if still unchanged.
        if git_rev_parse_opt(clean_repo, ref_name)?.as_deref() == old_ref_sha {
            let _ = pending.abandon(pending_path);
        }
        return Err(err);
    }

    // 8. Persist the mapping file atomically. If this fails, the pending journal remains on
    //    disk so the next retry reconciles cleanly without duplicating the commit.
    #[cfg(test)]
    test_hooks::during_mapping_write()?;
    write_publication_file(mapping_path, &next_mapping_bytes)?;
    pending.sync_mapping_ancestors(false)?;

    // 9. Sync `HEAD`, `.git/index`, and the working tree byte-exact without `.gitattributes`
    //    filters under `.git/index.lock`, then remove the pending journal.
    #[cfg(test)]
    test_hooks::during_worktree_sync(clean_repo)?;
    sync_worktree_to_commit_no_filters(WorktreeSyncRequest {
        clean_repo,
        git_dir,
        git_branch,
        previous_commit_sha: prev_head_sha.as_deref(),
        prev_head_ref: prev_head_ref.as_deref(),
        commit_sha: &new_commit_sha,
        lock_token: &lock_token,
        mode: SyncMode::Normal,
    })?;
    remove_pending_file(pending_path)?;

    Ok((new_commit_sha, entry_template))
}

pub(super) struct ReconcilePendingRequest<'a> {
    pub(super) clean_repo: &'a Path,
    pub(super) canon_repo: &'a Path,
    pub(super) git_dir: &'a Path,
    pub(super) pending_path: &'a Path,
    pub(super) mapping_path: &'a Path,
    pub(super) ref_name: &'a str,
    pub(super) git_branch: &'a str,
    pub(super) dataset_id: Uuid,
    pub(super) branch_id: Uuid,
    pub(super) syntax: CanonicalSyntax,
    pub(super) max_mapping_bytes: u64,
}

pub(super) fn reconcile_pending_publication(req: ReconcilePendingRequest<'_>) -> GitResult<()> {
    let ReconcilePendingRequest {
        clean_repo,
        canon_repo,
        git_dir,
        pending_path,
        mapping_path,
        ref_name,
        git_branch,
        dataset_id,
        branch_id,
        syntax,
        max_mapping_bytes,
    } = req;
    match fs::symlink_metadata(pending_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(GitError::io(pending_path, e)),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GitError::UnsafePath {
                    path: pending_path.display().to_string(),
                    reason: "pending publication file must not be a symlink".into(),
                });
            }
            if !meta.file_type().is_file() {
                return Err(GitError::UnsafePath {
                    path: pending_path.display().to_string(),
                    reason: "pending publication path is not a regular file".into(),
                });
            }
        }
    }

    let label = pending_path.display().to_string();
    let max_pending = max_pending_journal_bytes(max_mapping_bytes);
    let raw = read_bounded_regular_file(pending_path, &label, max_pending)?;
    reject_duplicate_json_keys(&raw)
        .map_err(|e| GitError::InvalidMapping(format!("malformed pending record JSON: {e}")))?;
    let raw_val: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|e| GitError::InvalidMapping(format!("malformed pending record JSON: {e}")))?;
    let found_u64 = raw_val
        .as_object()
        .and_then(|o| o.get("format_version"))
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            GitError::InvalidMapping("pending publication record missing format_version".into())
        })?;
    let found = u32::try_from(found_u64).unwrap_or(u32::MAX);
    if found != PENDING_PUBLICATION_FORMAT_VERSION {
        return Err(GitError::UnsupportedFormatVersion {
            file: label,
            found,
            supported: PENDING_PUBLICATION_FORMAT_VERSION,
        });
    }
    let pending: PendingPublication = serde_json::from_value(raw_val).map_err(|e| {
        GitError::InvalidMapping(format!("invalid pending publication record: {e}"))
    })?;
    if pending.index_lock_token.is_empty()
        || pending.index_lock_token.len() > 128
        || pending
            .index_lock_token
            .bytes()
            .any(|b| b == b'\n' || b == b'\r' || b == 0)
    {
        return Err(GitError::InvalidMapping(
            "pending publication record has invalid index_lock_token".into(),
        ));
    }
    if pending.ref_name != ref_name || pending.mapping_path != mapping_path {
        return Err(GitError::InvalidMapping(format!(
            "unreconciled pending publication at {} does not match current export target",
            pending_path.display()
        )));
    }
    if !pending.mapping_sync_base.is_absolute()
        || !mapping_path
            .ancestors()
            .skip(1)
            .any(|dir| dir == pending.mapping_sync_base)
    {
        return Err(GitError::InvalidMapping(
            "invalid mapping directory boundary in pending record".into(),
        ));
    }
    if let Some(ref pending_mapping) = pending.mapping
        && (pending_mapping.dataset_id != dataset_id
            || pending_mapping.branch_id != branch_id
            || pending_mapping.git_branch != git_branch
            || pending_mapping.syntax != syntax)
    {
        return Err(GitError::InvalidMapping(format!(
            "unreconciled pending publication at {} does not match current export target",
            pending_path.display()
        )));
    }

    let branch_head = git_rev_parse_opt(clean_repo, ref_name)?;
    let matches_old = match (branch_head.as_deref(), pending.old_ref_sha.as_deref()) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    if pending.mapping.is_some() && matches_old {
        // Previous commit publication failed before advancing `ref_name`; clear the stale
        // pending file.
        return pending.abandon(pending_path);
    }

    let matches_new = branch_head
        .as_deref()
        .is_some_and(|h| h.eq_ignore_ascii_case(&pending.new_commit_sha));
    if !matches_new {
        return Err(GitError::InvalidMapping(format!(
            "git branch {git_branch:?} moved to {:?} while pending publication expected {:?} or {}",
            branch_head, pending.old_ref_sha, pending.new_commit_sha
        )));
    }

    // Verify `mapping_path` never aliases any tracked file in the prior or target commits.
    let old_tracked =
        list_tracked_paths_in_commit(clean_repo, pending.prev_checkout_sha.as_deref())?;
    let target_tracked = list_tracked_paths_in_commit(clean_repo, Some(&pending.new_commit_sha))?;
    ensure_mapping_not_tracked(mapping_path, canon_repo, &old_tracked)?;
    ensure_mapping_not_tracked(mapping_path, canon_repo, &target_tracked)?;

    // Complete mapping persistence if this pending record carries a new mapping entry,
    // verifying existing mapping consistency first.
    let mut need_mapping_write = false;
    if pending.mapping.is_some() {
        let mut already_persisted = false;
        match fs::symlink_metadata(mapping_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(GitError::UnsafePath {
                        path: mapping_path.display().to_string(),
                        reason: "mapping path must be a non-symlink regular file".into(),
                    });
                }
                let existing = CommitMapping::read_with_max_bytes(mapping_path, max_mapping_bytes)?;
                let existing_tip = existing.entries.last().map(|e| e.git_sha.as_str());
                if existing_tip.is_some_and(|t| t.eq_ignore_ascii_case(&pending.new_commit_sha)) {
                    already_persisted = true;
                } else {
                    let tip_matches_old = match (existing_tip, pending.old_ref_sha.as_deref()) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ => false,
                    };
                    if !tip_matches_old {
                        return Err(GitError::InvalidMapping(format!(
                            "existing mapping {} tip {:?} does not match pending recovery base {:?}",
                            mapping_path.display(),
                            existing_tip,
                            pending.old_ref_sha
                        )));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if pending.old_ref_sha.is_some() {
                    return Err(GitError::InvalidMapping(format!(
                        "mapping {} is missing during pending recovery from {:?}",
                        mapping_path.display(),
                        pending.old_ref_sha
                    )));
                }
            }
            Err(e) => return Err(GitError::io(mapping_path, e)),
        }
        need_mapping_write = !already_persisted;
    }

    // A branch-switch journal can be visible even when its publication flush failed.
    sync_pending_dirs(&effective_parent(pending_path)?, canon_repo)
        .map_err(|e| GitError::io(pending_path, e))?;

    // Replay or finish the checkout under `.git/index.lock` using the recorded prior
    // checkout identity and lock ownership token, accepting files matching either the prior
    // or target blob while refusing any local edits, unmanaged collisions, or foreign locks.
    sync_worktree_to_commit_no_filters(WorktreeSyncRequest {
        clean_repo,
        git_dir,
        git_branch,
        previous_commit_sha: pending.prev_checkout_sha.as_deref(),
        prev_head_ref: pending.prev_head_ref.as_deref(),
        commit_sha: &pending.new_commit_sha,
        lock_token: &pending.index_lock_token,
        mode: SyncMode::Recovery,
    })?;

    if let Some(ref pending_mapping) = pending.mapping {
        if need_mapping_write {
            pending_mapping.write_with_max_bytes(mapping_path, max_mapping_bytes)?;
        } else {
            // A visible mapping may have survived a failed post-rename directory flush.
            let parent = effective_parent(mapping_path)?;
            checkout_sync_dir(&parent).map_err(|e| GitError::io(&parent, e))?;
        }
        pending.sync_mapping_ancestors(false)?;
    }

    remove_pending_file(pending_path)?;
    Ok(())
}

pub(super) fn ensure_no_other_pending_publications(
    git_dir: &Path,
    own_pending: &Path,
) -> GitResult<()> {
    let pending_dir = git_dir
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_PENDING_SUBDIR);
    let rd = match fs::read_dir(&pending_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(GitError::io(&pending_dir, e)),
    };
    let own_name = own_pending.file_name();
    for entry in rd {
        let entry = entry.map_err(|e| GitError::io(&pending_dir, e))?;
        let name = entry.file_name();
        if Some(name.as_os_str()) == own_name {
            continue;
        }
        if name.to_string_lossy().ends_with(".json") {
            return Err(GitError::InvalidMapping(format!(
                "refusing export while another branch has an unreconciled pending publication ({}); \
                 retry that branch first",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

pub(super) fn pending_publication_path(git_dir: &Path, git_branch: &str) -> GitResult<PathBuf> {
    let sparkles_dir = ensure_child_dir_no_symlink(git_dir, DEFAULT_SPARKLES_GIT_SUBDIR)?;
    let pending_dir = ensure_child_dir_no_symlink(&sparkles_dir, DEFAULT_PENDING_SUBDIR)?;
    let slug = sanitize_slug(git_branch);
    let hash = sha256_hex(git_branch.as_bytes());
    Ok(pending_dir.join(format!("{slug}-{}.json", &hash[..16])))
}

pub(super) fn sync_pending_dirs(pending_dir: &Path, canon_repo: &Path) -> io::Result<()> {
    for dir in pending_dir
        .ancestors()
        .take_while(|dir| dir.starts_with(canon_repo))
    {
        checkout_sync_dir(dir)?;
    }
    Ok(())
}

pub(super) fn write_pending_publication(
    path: &Path,
    bytes: &[u8],
    canon_repo: &Path,
) -> GitResult<()> {
    crate::git::profile::write_atomic_with_dir_sync(path, bytes, |dir| {
        sync_pending_dirs(dir, canon_repo)
    })
}

pub(super) fn write_publication_file(path: &Path, bytes: &[u8]) -> GitResult<()> {
    crate::git::profile::write_atomic_with_dir_sync(path, bytes, checkout_sync_dir)
}

pub(super) fn remove_pending_file(pending_path: &Path) -> GitResult<()> {
    #[cfg(test)]
    test_hooks::before_remove_pending()?;
    match fs::remove_file(pending_path) {
        Ok(()) => {
            if let Some(parent) = pending_path.parent() {
                checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(GitError::io(pending_path, e)),
    }
}

pub(super) struct ContinuationRequest<'a> {
    pub(super) repo_dir: &'a Path,
    pub(super) ref_name: &'a str,
    pub(super) branch_head: Option<&'a str>,
    pub(super) mapping_path: &'a Path,
    pub(super) mapping_exists: bool,
    pub(super) dataset_id: Uuid,
    pub(super) branch_id: Uuid,
    pub(super) git_branch: &'a str,
    pub(super) options: &'a GitExportOptions,
}

pub(super) fn validate_continuation(
    req: ContinuationRequest<'_>,
    commits: &mut Vec<PlannedCommit>,
    dropped_empty_root: Option<PlannedCommit>,
) -> GitResult<(Vec<CommitMappingEntry>, usize, bool)> {
    let ContinuationRequest {
        repo_dir,
        ref_name,
        branch_head,
        mapping_path,
        mapping_exists,
        dataset_id,
        branch_id,
        git_branch,
        options,
    } = req;
    if !mapping_exists {
        if let Some(head_sha) = branch_head {
            return Err(GitError::InvalidMapping(format!(
                "target git branch {git_branch:?} already has commits at {head_sha} with no \
                 matching Sparkles mapping at {}; refusing to append duplicate or unmapped history",
                mapping_path.display()
            )));
        }
        return Ok((Vec::new(), 0, false));
    }

    let existing = CommitMapping::read_with_max_bytes(mapping_path, options.max_mapping_bytes)?;
    if existing.dataset_id != dataset_id {
        return Err(GitError::InvalidMapping(format!(
            "mapping {} belongs to dataset {}, not {dataset_id}",
            mapping_path.display(),
            existing.dataset_id
        )));
    }
    if existing.branch_id != branch_id {
        return Err(GitError::InvalidMapping(format!(
            "mapping {} belongs to Sparkles branch {} ({}), not {branch_id}",
            mapping_path.display(),
            existing.branch,
            existing.branch_id
        )));
    }
    if existing.git_branch != git_branch {
        return Err(GitError::InvalidMapping(format!(
            "mapping {} belongs to git branch {:?}, not {git_branch:?}",
            mapping_path.display(),
            existing.git_branch
        )));
    }
    if existing.syntax != options.syntax {
        return Err(GitError::InvalidMapping(format!(
            "mapping {} uses syntax {}, cannot continue with syntax {}",
            mapping_path.display(),
            existing.syntax.as_str(),
            options.syntax.as_str()
        )));
    }

    let Some(last) = existing.entries.last() else {
        if let Some(head_sha) = branch_head {
            return Err(GitError::InvalidMapping(format!(
                "mapping {} is empty while git branch {git_branch:?} is at {head_sha}",
                mapping_path.display()
            )));
        }
        return Ok((Vec::new(), 0, false));
    };

    let Some(head_sha) = branch_head else {
        return Err(GitError::InvalidMapping(format!(
            "mapping {} expects git branch {git_branch:?} at {}, but the branch has no commits",
            mapping_path.display(),
            last.git_sha
        )));
    };
    if !last.git_sha.eq_ignore_ascii_case(head_sha) {
        return Err(GitError::InvalidMapping(format!(
            "git branch {git_branch:?} HEAD ({head_sha}) does not match last mapped commit ({}); \
             refusing to append on top of diverged or modified Git history",
            last.git_sha
        )));
    }

    // Verify every mapped SHA is present in exact single-parent chronological order on the
    // ref (no unexpected extra parents from merges).
    let lineage_raw = run_git(
        repo_dir,
        &[
            "rev-list",
            "--parents",
            "--first-parent",
            "--reverse",
            ref_name,
        ],
        &[],
    )?;
    let lineage_lines: Vec<Vec<&str>> = lineage_raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|l| l.split_whitespace().collect())
        .collect();
    if lineage_lines.len() != existing.entries.len() {
        return Err(GitError::InvalidMapping(format!(
            "git branch {git_branch:?} history length does not match mapping {}",
            mapping_path.display()
        )));
    }
    for (idx, (parts, entry)) in lineage_lines
        .iter()
        .zip(existing.entries.iter())
        .enumerate()
    {
        let Some(&actual_sha) = parts.first() else {
            return Err(GitError::InvalidMapping(format!(
                "git branch {git_branch:?} returned malformed rev-list entry"
            )));
        };
        if !actual_sha.eq_ignore_ascii_case(&entry.git_sha) {
            return Err(GitError::InvalidMapping(format!(
                "git branch {git_branch:?} first-parent history does not match mapping {}",
                mapping_path.display()
            )));
        }
        let expected_parents = usize::from(idx > 0);
        if parts.len().saturating_sub(1) != expected_parents {
            return Err(GitError::InvalidMapping(format!(
                "git branch {git_branch:?} commit {actual_sha} has unexpected parent count {}",
                parts.len().saturating_sub(1)
            )));
        }
    }

    match options.mode {
        GitExportMode::Commits => {
            if existing
                .entries
                .iter()
                .any(|e| e.mode != GitExportMode::Commits)
            {
                return Err(GitError::InvalidMapping(format!(
                    "mapping {} contains non-commits entries; cannot continue in commits mode",
                    mapping_path.display()
                )));
            }
            // If an earlier default export captured empty root commit 0 (when the store had
            // no other commits yet), preserve that mapped root on incremental default
            // continuation instead of refusing once commit 1 arrives.
            if options.from_seq.is_none()
                && let Some(root) = dropped_empty_root
                && existing.entries.first().is_some_and(|first| {
                    first.sparkles_branch_id == root.branch_id
                        && first.sparkles_seq == root.commit.seq
                })
            {
                commits.insert(0, root);
            }

            if commits.len() < existing.entries.len() {
                return Err(GitError::InvalidMapping(format!(
                    "requested commit range ({} commits) is shorter than already-mapped history \
                     ({} commits) on git branch {git_branch:?}",
                    commits.len(),
                    existing.entries.len()
                )));
            }
            for (idx, (mapped, planned)) in existing.entries.iter().zip(commits.iter()).enumerate()
            {
                if mapped.sparkles_branch_id != planned.branch_id
                    || mapped.sparkles_seq != planned.commit.seq
                {
                    return Err(GitError::InvalidMapping(format!(
                        "requested commit range diverges from mapped history at index {idx}: \
                         mapped ({}, {}), requested ({}, {})",
                        mapped.sparkles_branch_id,
                        mapped.sparkles_seq,
                        planned.branch_id,
                        planned.commit.seq
                    )));
                }
            }
            let skipped = existing.entries.len();
            Ok((existing.entries, skipped, false))
        }
        GitExportMode::Squash => {
            if existing
                .entries
                .iter()
                .any(|e| e.mode != GitExportMode::Squash)
            {
                return Err(GitError::InvalidMapping(format!(
                    "mapping {} was exported in commits mode; cannot mix squash mode on git \
                     branch {git_branch:?}",
                    mapping_path.display()
                )));
            }
            let head_item = commits.last().expect("commits non-empty");
            let first_seq = commits.first().expect("commits non-empty").commit.seq;
            let planned_squashed_from = (commits.len() > 1).then_some(first_seq);

            if head_item.commit.seq < last.sparkles_seq {
                return Err(GitError::InvalidMapping(format!(
                    "cannot squash-export older Sparkles commit {} onto git branch {git_branch:?} \
                     already mapped at commit {}",
                    head_item.commit.seq, last.sparkles_seq
                )));
            }
            if head_item.commit.seq == last.sparkles_seq {
                if last.sparkles_branch_id == head_item.branch_id
                    && last.squashed_from == planned_squashed_from
                {
                    return Ok((existing.entries, 1, true));
                }
                return Err(GitError::InvalidMapping(format!(
                    "squash range at Sparkles commit {} conflicts with already-mapped entry \
                     (branch {}, squashed_from {:?}) on git branch {git_branch:?}",
                    head_item.commit.seq, last.sparkles_branch_id, last.squashed_from
                )));
            }
            if existing.entries.iter().any(|e| {
                e.sparkles_branch_id == head_item.branch_id
                    && e.sparkles_seq == head_item.commit.seq
            }) {
                return Err(GitError::InvalidMapping(format!(
                    "Sparkles commit ({}, {}) is already present in squash mapping on git branch \
                     {git_branch:?}",
                    head_item.branch_id, head_item.commit.seq
                )));
            }
            Ok((existing.entries, 0, false))
        }
    }
}
