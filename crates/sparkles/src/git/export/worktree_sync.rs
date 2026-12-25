//! Filter-free working tree synchronization and atomic index preparation.

use super::*;

#[cfg(unix)]
pub(super) struct PreparedIndex<'a> {
    pub(super) git: &'a dirfd::VerifiedDir,
    pub(super) dir: dirfd::VerifiedDir,
    pub(super) name: std::ffi::CString,
    pub(super) build: std::ffi::CString,
    pub(super) build_lock: std::ffi::CString,
    pub(super) sealed: File,
}

#[cfg(unix)]
impl<'a> PreparedIndex<'a> {
    pub(super) fn verify_inode(&self, dir: &dirfd::VerifiedDir) -> GitResult<()> {
        let path = dir.child_display(c"index");
        if !dir.names_file(c"index", &self.sealed)? {
            return Err(GitError::UnsafePath {
                path: path.display().to_string(),
                reason: "prepared index inode changed during publication".into(),
            });
        }
        Ok(())
    }

    pub(super) fn build(
        git: &'a dirfd::VerifiedDir,
        commit: &str,
        expected: &BTreeMap<String, TreeBlobEntry>,
    ) -> GitResult<Self> {
        let name = std::ffi::CString::new(format!("sync-index-{}", Uuid::new_v4())).unwrap();
        let dir = git.create_private_dir(&name)?;
        let build = std::ffi::CString::new(format!("{}.build", name.to_str().unwrap())).unwrap();
        let build_lock =
            std::ffi::CString::new(format!("{}.lock", build.to_str().unwrap())).unwrap();
        let sealed = dir.create_exclusive(c"index")?;
        let mut prepared = Self {
            git,
            dir,
            name,
            build,
            build_lock,
            sealed,
        };
        run_git_at(
            git,
            &["read-tree", commit],
            CheckoutIndex::Build(prepared.build.to_str().unwrap()),
        )?;
        let (mut built, _) = git.open_regular_file_at(&prepared.build, "staged Git index")?;
        #[cfg(test)]
        test_hooks::after_index_open(&git.child_display(&prepared.build));

        // Copy from the open file description. Never rename Git's pathname after opening
        // it. The only publication source is a separately created file in our private dir.
        use std::io::Seek;
        io::copy(&mut built, &mut prepared.sealed)
            .and_then(|_| {
                prepared
                    .sealed
                    .set_permissions(built.metadata()?.permissions())
            })
            .and_then(|()| prepared.sealed.sync_all())
            .and_then(|()| prepared.sealed.rewind())
            .map_err(|e| GitError::io(prepared.dir.child_display(c"index"), e))?;
        let listing = run_git_at(
            git,
            &["ls-files", "--stage", "-z"],
            CheckoutIndex::Inspect(&prepared.sealed),
        )?;
        if parse_index_entries(&listing)? != *expected {
            return Err(GitError::InvalidMapping(
                "prepared Git index differs from target tree".into(),
            ));
        }
        Ok(prepared)
    }
}

#[cfg(unix)]
impl Drop for PreparedIndex<'_> {
    fn drop(&mut self) {
        let _ = self.git.unlink_at(&self.build);
        let _ = self.git.unlink_at(&self.build_lock);
        let _ = self.dir.unlink_at(c"index");
        let _ = self.git.remove_private_dir(&self.name);
    }
}

pub(super) fn verify_stale_absences(
    clean_repo: &Path,
    old_tree: &BTreeMap<String, TreeBlobEntry>,
    target_tree: &BTreeMap<String, TreeBlobEntry>,
    #[cfg(unix)] root: &dirfd::VerifiedDir,
) -> GitResult<()> {
    #[cfg(unix)]
    let _ = clean_repo;
    for rel in old_tree
        .keys()
        .filter(|rel| !target_tree.contains_key(*rel))
    {
        #[cfg(unix)]
        let present = match root.open_parent_for_rel(rel, false)? {
            None => false,
            Some((parent, leaf)) => parent.has_leaf(&leaf)?,
        };
        #[cfg(not(unix))]
        let present = {
            let path = resolve_safe_path_allow_leaf_symlink(clean_repo, rel)?;
            match fs::symlink_metadata(&path) {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(GitError::io(&path, e)),
            }
        };
        if present {
            return Err(GitError::InvalidMapping(format!(
                "refusing index publication: removed tracked file {rel:?} still exists at its verified worktree path"
            )));
        }
    }
    Ok(())
}

/// Inputs of [`sync_worktree_to_commit_no_filters`].
pub(super) struct WorktreeSyncRequest<'a> {
    pub(super) clean_repo: &'a Path,
    pub(super) git_dir: &'a Path,
    pub(super) git_branch: &'a str,
    pub(super) previous_commit_sha: Option<&'a str>,
    pub(super) prev_head_ref: Option<&'a str>,
    pub(super) commit_sha: &'a str,
    pub(super) lock_token: &'a str,
    pub(super) mode: SyncMode,
}

/// Synchronize `HEAD`, `.git/index`, and `clean_repo`'s working tree to `commit_sha` on
/// `git_branch` while holding `.git/index.lock`.
///
/// Verifies `.git/index` and every affected working-tree path against raw Git blobs (never
/// running `.gitattributes` clean or smudge filters) via streaming `cat-file --batch`,
/// enforces mutation-boundary ownership (no-clobber install for absent targets, atomic
/// receipt-backed move-out for existing targets and removals), updates `HEAD`, and atomically swaps
/// `.git/index` while holding `.git/index.lock`.
pub(super) fn sync_worktree_to_commit_no_filters(req: WorktreeSyncRequest<'_>) -> GitResult<()> {
    let WorktreeSyncRequest {
        clean_repo,
        git_dir,
        git_branch,
        previous_commit_sha,
        prev_head_ref,
        commit_sha,
        lock_token,
        mode,
    } = req;
    ensure_no_in_progress_git_op(git_dir)?;
    let index_lock = GitIndexLock::acquire(git_dir, lock_token, mode == SyncMode::Recovery)?;
    #[cfg(unix)]
    index_lock.verify_ownership()?;

    let old_tree = read_commit_tree_entries(clean_repo, previous_commit_sha)?;
    let target_tree = read_commit_tree_entries(clean_repo, Some(commit_sha))?;
    for (rel, entry) in &target_tree {
        validate_relative_path(rel)?;
        if entry.mode != "100644" && entry.mode != "100755" {
            return Err(GitError::UnsafePath {
                path: rel.clone(),
                reason: format!("unsupported file mode {} in exported Git tree", entry.mode),
            });
        }
    }

    let ref_name = format!("refs/heads/{git_branch}");
    let head_sym = git_symbolic_ref_opt(clean_repo);
    let current_index = read_index_entries(clean_repo)?;
    let index_matches_old = current_index == old_tree;
    let index_matches_new = current_index == target_tree;

    match mode {
        SyncMode::Normal => {
            if !index_matches_old {
                return Err(GitError::InvalidMapping(
                    "refusing worktree sync because the Git index changed concurrently".into(),
                ));
            }
        }
        SyncMode::Recovery => {
            let head_allowed = head_sym.as_deref() == Some(ref_name.as_str())
                || (prev_head_ref.is_some() && head_sym.as_deref() == prev_head_ref)
                || (prev_head_ref.is_none()
                    && head_sym.is_none()
                    && git_rev_parse_opt(clean_repo, "HEAD")?.as_deref() == previous_commit_sha);
            if !head_allowed {
                return Err(GitError::InvalidMapping(format!(
                    "refusing pending recovery because HEAD ({head_sym:?}) moved away from \
                     expected branch {ref_name:?} / {prev_head_ref:?}"
                )));
            }
            if !index_matches_old && !index_matches_new {
                return Err(GitError::InvalidMapping(
                    "refusing pending recovery because the Git index does not match either the \
                     pre-sync or post-sync tree"
                        .into(),
                ));
            }
        }
    }

    let check_filemode = git_core_filemode(clean_repo);

    #[cfg(unix)]
    let root_dir = dirfd::VerifiedDir::open_root(clean_repo)?;
    #[cfg(unix)]
    let git_dir_handle = index_lock.dir.try_clone()?;
    #[cfg(unix)]
    let verify_identity = || -> GitResult<()> {
        let fresh_root = dirfd::VerifiedDir::open_root(clean_repo)?;
        let fresh_git = dirfd::VerifiedDir::open_git_dir(&fresh_root, clean_repo, git_dir)?;
        if !fresh_root.same_dir(&root_dir)? || !fresh_git.same_dir(&git_dir_handle)? {
            return Err(GitError::UnsafePath {
                path: git_dir.display().to_string(),
                reason: "repository directory changed during checkout".into(),
            });
        }
        Ok(())
    };
    #[cfg(unix)]
    verify_identity()?;

    if mode == SyncMode::Recovery {
        #[cfg(unix)]
        {
            let existing_staging = git_dir_handle.open_subpath_dir(
                &[DEFAULT_SPARKLES_GIT_SUBDIR, DEFAULT_STAGING_SUBDIR],
                false,
                ".git/sparkles/staging",
            )?;
            unix_worktree::reconcile_interrupted_moveouts_at(
                clean_repo,
                &root_dir,
                existing_staging.as_ref(),
                &old_tree,
                &target_tree,
                lock_token,
                check_filemode,
            )?;
        }
        #[cfg(not(unix))]
        {
            reconcile_interrupted_moveouts_non_unix(
                clean_repo,
                git_dir,
                &old_tree,
                &target_tree,
                lock_token,
                check_filemode,
            )?;
        }
    }

    // Flush the ancestors of added or changed entries even if a previous attempt
    // installed the target bytes but failed its directory sync.
    let sync_target_dirs = || -> GitResult<()> {
        let mut synced = HashSet::new();
        for (target, entry) in &target_tree {
            if old_tree.get(target) == Some(entry) {
                continue;
            }
            let mut child = target.as_str();
            loop {
                let parent = child.rsplit_once('/').map_or("", |(dir, _)| dir);
                if !synced.insert(parent) {
                    break;
                }
                #[cfg(unix)]
                {
                    let (dir, _) =
                        root_dir.open_parent_for_rel(child, false)?.ok_or_else(|| {
                            GitError::io(clean_repo.join(parent), io::ErrorKind::NotFound.into())
                        })?;
                    dir.sync()?;
                }
                #[cfg(not(unix))]
                {
                    let full = resolve_safe_path(clean_repo, child)?;
                    let dir = effective_parent(&full)?;
                    checkout_sync_dir(&dir).map_err(|e| GitError::io(&dir, e))?;
                }
                if parent.is_empty() {
                    break;
                }
                child = parent;
            }
        }
        Ok(())
    };

    // Post-sync recovery: HEAD and index already point to `commit_sha`; stream-verify every
    // target file against its raw blob bytes so local post-sync edits are never ignored, then
    // finish cleanly (releasing any reclaimed stale `.git/index.lock` on drop).
    if mode == SyncMode::Recovery
        && index_matches_new
        && head_sym.as_deref() == Some(ref_name.as_str())
    {
        let target_items: Vec<(&str, &TreeBlobEntry)> =
            target_tree.iter().map(|(k, v)| (k.as_str(), v)).collect();
        let target_oids: Vec<&str> = target_items.iter().map(|(_, e)| e.oid.as_str()).collect();
        stream_git_blobs(
            clean_repo,
            &target_oids,
            |idx, _, blob_size, blob_reader| {
                let (rel, target_entry) = target_items[idx];
                let (matched, _) = stream_compare_and_hash_worktree_entry(
                    clean_repo,
                    rel,
                    target_entry,
                    blob_size,
                    blob_reader,
                    check_filemode,
                )?;
                if !matched {
                    return Err(GitError::InvalidMapping(
                        "refusing pending recovery with uncommitted modifications to tracked files"
                            .into(),
                    ));
                }
                Ok(())
            },
        )?;
        verify_stale_absences(
            clean_repo,
            &old_tree,
            &target_tree,
            #[cfg(unix)]
            &root_dir,
        )?;
        sync_target_dirs()?;
        #[cfg(unix)]
        {
            git_dir_handle.sync()?;
            verify_identity()?;
        }
        #[cfg(not(unix))]
        checkout_sync_dir(git_dir).map_err(|e| GitError::io(git_dir, e))?;
        return Ok(());
    }

    // Pass 1: Read-only streaming preflight of every target path (checking existence, type,
    // and whether on-disk bytes already match `target_entry`).
    struct TargetPreflight {
        rel: String,
        target_entry: TreeBlobEntry,
        exists: bool,
        matches_new: bool,
        target_expected: ExpectedFileContent,
    }
    let mut target_states: Vec<TargetPreflight> = Vec::with_capacity(target_tree.len());
    let mut need_target_check: Vec<(&str, &TreeBlobEntry)> = Vec::new();
    for (rel, target_entry) in &target_tree {
        let full = resolve_safe_path(clean_repo, rel)?;
        match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if old_tree.contains_key(rel) {
                    return Err(GitError::InvalidMapping(format!(
                        "refusing worktree sync: previously tracked file {rel:?} was locally \
                         deleted"
                    )));
                }
                target_states.push(TargetPreflight {
                    rel: rel.clone(),
                    target_entry: target_entry.clone(),
                    exists: false,
                    matches_new: false,
                    target_expected: ExpectedFileContent {
                        mode: target_entry.mode.clone(),
                        len: 0,
                        sha256: String::new(),
                    },
                });
            }
            Err(e) => return Err(GitError::io(&full, e)),
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GitError::UnsafePath {
                        path: rel.clone(),
                        reason: "destination path in repository must not be a symlink".into(),
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(GitError::UnsafePath {
                        path: rel.clone(),
                        reason: "destination path in repository is not a regular file".into(),
                    });
                }
                if mode == SyncMode::Normal && !old_tree.contains_key(rel) {
                    return Err(GitError::UnsafePath {
                        path: rel.clone(),
                        reason: format!(
                            "refusing to overwrite unmanaged file {rel:?} in repository working \
                             tree"
                        ),
                    });
                }
                need_target_check.push((rel.as_str(), target_entry));
            }
        }
    }
    if !need_target_check.is_empty() {
        let target_oids: Vec<&str> = need_target_check
            .iter()
            .map(|(_, e)| e.oid.as_str())
            .collect();
        stream_git_blobs(
            clean_repo,
            &target_oids,
            |idx, _, blob_size, blob_reader| {
                let (rel, target_entry) = need_target_check[idx];
                let (matches_new, sha256) = stream_compare_and_hash_worktree_entry(
                    clean_repo,
                    rel,
                    target_entry,
                    blob_size,
                    blob_reader,
                    check_filemode,
                )?;
                target_states.push(TargetPreflight {
                    rel: rel.to_string(),
                    target_entry: target_entry.clone(),
                    exists: true,
                    matches_new,
                    target_expected: ExpectedFileContent {
                        mode: target_entry.mode.clone(),
                        len: blob_size,
                        sha256,
                    },
                });
                Ok(())
            },
        )?;
    }

    // Pass 2: Read-only streaming preflight against `old_tree` for every existing target file
    // that needs old-blob verification AND every stale tracked path in `old_tree \ target_tree`.
    struct OldPreflightCheck {
        rel: String,
        old_entry: TreeBlobEntry,
        is_target_overwrite: bool,
        target_expected: Option<ExpectedFileContent>,
        matches_new: bool,
    }
    let mut old_checks: Vec<OldPreflightCheck> = Vec::new();
    let mut to_write: Vec<PlannedWrite> = Vec::new();
    // Collect expected content for EVERY entry in `target_tree` (including entries already
    // matching in preflight and therefore skipped from `to_write`) so final publication
    // verification catches any post-preflight mutation or deletion across the entire tree.
    let mut final_expected_targets: Vec<(String, ExpectedFileContent)> =
        Vec::with_capacity(target_tree.len());

    for ts in target_states {
        if !ts.exists {
            to_write.push(PlannedWrite {
                rel: ts.rel,
                target_mode: ts.target_entry.mode,
                target_oid: ts.target_entry.oid,
                expectation: WriteExpectation::Absent,
            });
            continue;
        }
        match mode {
            SyncMode::Normal => {
                let Some(old_entry) = old_tree.get(&ts.rel) else {
                    return Err(GitError::UnsafePath {
                        path: ts.rel.clone(),
                        reason: format!(
                            "refusing to overwrite unmanaged file {:?} in repository working tree",
                            ts.rel
                        ),
                    });
                };
                if !matches!(old_entry.mode.as_str(), "100644" | "100755" | "120000") {
                    return Err(GitError::InvalidMapping(format!(
                        "refusing to overwrite unsupported tracked entry {:?} (mode {})",
                        ts.rel, old_entry.mode
                    )));
                }
                old_checks.push(OldPreflightCheck {
                    rel: ts.rel,
                    old_entry: old_entry.clone(),
                    is_target_overwrite: true,
                    target_expected: Some(ts.target_expected),
                    matches_new: ts.matches_new,
                });
            }
            SyncMode::Recovery => {
                if ts.matches_new {
                    // Already written by the interrupted sync (or unchanged): still verify
                    // at final publication time before advancing HEAD/index.
                    final_expected_targets.push((ts.rel, ts.target_expected));
                } else if let Some(old_entry) = old_tree.get(&ts.rel) {
                    if !matches!(old_entry.mode.as_str(), "100644" | "100755" | "120000") {
                        return Err(GitError::InvalidMapping(format!(
                            "refusing pending recovery on unsupported tracked entry {:?} (mode {})",
                            ts.rel, old_entry.mode
                        )));
                    }
                    old_checks.push(OldPreflightCheck {
                        rel: ts.rel,
                        old_entry: old_entry.clone(),
                        is_target_overwrite: true,
                        target_expected: Some(ts.target_expected),
                        matches_new: false,
                    });
                } else {
                    return Err(GitError::UnsafePath {
                        path: ts.rel.clone(),
                        reason: format!(
                            "refusing to overwrite unmanaged file {:?} in repository working tree",
                            ts.rel
                        ),
                    });
                }
            }
        }
    }

    for (old_rel, old_entry) in &old_tree {
        if target_tree.contains_key(old_rel) {
            continue;
        }
        validate_relative_path(old_rel)?;
        let is_tracked_symlink = old_entry.mode == "120000";
        let full = if is_tracked_symlink {
            resolve_safe_path_allow_leaf_symlink(clean_repo, old_rel)?
        } else {
            resolve_safe_path(clean_repo, old_rel)?
        };
        match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if mode == SyncMode::Normal {
                    return Err(GitError::InvalidMapping(format!(
                        "refusing worktree sync: previously tracked file {old_rel:?} was locally \
                         deleted"
                    )));
                }
                // In recovery mode, the interrupted sync may already have removed this file.
            }
            Err(e) => return Err(GitError::io(&full, e)),
            Ok(meta) => {
                if meta.file_type().is_symlink() && !is_tracked_symlink {
                    return Err(GitError::UnsafePath {
                        path: old_rel.clone(),
                        reason: "tracked path in repository must not be a symlink".into(),
                    });
                }
                if !matches!(old_entry.mode.as_str(), "100644" | "100755" | "120000") {
                    return Err(GitError::InvalidMapping(format!(
                        "refusing to remove unsupported tracked entry {old_rel:?} (mode {})",
                        old_entry.mode
                    )));
                }
                old_checks.push(OldPreflightCheck {
                    rel: old_rel.clone(),
                    old_entry: old_entry.clone(),
                    is_target_overwrite: false,
                    target_expected: None,
                    matches_new: false,
                });
            }
        }
    }

    let mut to_remove: Vec<PlannedRemoval> = Vec::new();
    if !old_checks.is_empty() {
        let old_oids: Vec<&str> = old_checks
            .iter()
            .map(|c| c.old_entry.oid.as_str())
            .collect();
        stream_git_blobs(clean_repo, &old_oids, |idx, _, blob_size, blob_reader| {
            let check = &old_checks[idx];
            let rel = &check.rel;
            let (matches_old, sha256) = stream_compare_and_hash_worktree_entry(
                clean_repo,
                rel,
                &check.old_entry,
                blob_size,
                blob_reader,
                check_filemode,
            )?;
            let old_expected = ExpectedFileContent {
                mode: check.old_entry.mode.clone(),
                len: blob_size,
                sha256,
            };
            if check.is_target_overwrite {
                if !matches_old {
                    return Err(GitError::InvalidMapping(match mode {
                        SyncMode::Normal => {
                            format!("refusing to overwrite locally modified tracked file {rel:?}")
                        }
                        SyncMode::Recovery => format!(
                            "refusing pending recovery: tracked file {rel:?} matches neither \
                             pre-sync nor post-sync state"
                        ),
                    }));
                }
                if !check.matches_new {
                    let target_entry = &target_tree[rel];
                    to_write.push(PlannedWrite {
                        rel: rel.clone(),
                        target_mode: target_entry.mode.clone(),
                        target_oid: target_entry.oid.clone(),
                        expectation: WriteExpectation::Existing {
                            old: old_expected,
                            recovery_target: if mode == SyncMode::Recovery {
                                check.target_expected.clone()
                            } else {
                                None
                            },
                        },
                    });
                } else {
                    // Already at desired bytes in Normal mode: still verify at final
                    // publication time before advancing HEAD/index.
                    final_expected_targets.push((
                        rel.clone(),
                        check
                            .target_expected
                            .clone()
                            .expect("target_expected set for target overwrite"),
                    ));
                }
            } else {
                if !matches_old {
                    return Err(GitError::InvalidMapping(format!(
                        "refusing to remove locally modified tracked file {rel:?}"
                    )));
                }
                to_remove.push(PlannedRemoval {
                    rel: rel.clone(),
                    expected: old_expected,
                });
            }
            Ok(())
        })?;
    }

    #[cfg(test)]
    test_hooks::before_worktree_mutations(clean_repo);

    // Stream and install every changed tracked blob byte-exact without Git checkout/smudge
    // filters, holding verified directory handles and checking ownership at each mutation
    // boundary. On Unix, anchor staging directly from the verified `git_dir_handle` via
    // step-by-step `O_NOFOLLOW` traversal so a replaced `<git-dir>/sparkles` ancestor can
    // never redirect staging outside `<git-dir>`.
    #[cfg(unix)]
    let staging_dir = {
        #[cfg(test)]
        test_hooks::before_open_checkout_staging(git_dir);
        git_dir_handle
            .open_subpath_dir(
                &[DEFAULT_SPARKLES_GIT_SUBDIR, DEFAULT_STAGING_SUBDIR],
                true,
                ".git/sparkles/staging",
            )?
            .expect("create=true always yields a verified staging directory")
    };
    #[cfg(not(unix))]
    let staging_parent = {
        let sparkles_dir = ensure_child_dir_no_symlink(git_dir, DEFAULT_SPARKLES_GIT_SUBDIR)?;
        ensure_child_dir_no_symlink(&sparkles_dir, DEFAULT_STAGING_SUBDIR)?
    };

    if !to_write.is_empty() {
        let write_oids: Vec<&str> = to_write.iter().map(|w| w.target_oid.as_str()).collect();
        stream_git_blobs(clean_repo, &write_oids, |idx, _, _, blob_reader| {
            let planned = &to_write[idx];
            #[cfg(unix)]
            {
                let staged = staging_dir.create_staged_file(
                    "worktree-",
                    &planned.target_mode,
                    blob_reader,
                )?;
                let target_expected = staged.expected.clone();
                #[cfg(test)]
                test_hooks::after_blob_staged_before_parent_open(clean_repo, &planned.rel);
                let (parent_dir, leaf) = root_dir
                    .open_parent_for_rel(&planned.rel, true)?
                    .expect("create=true always yields a verified parent handle");
                #[cfg(test)]
                test_hooks::after_parent_open_before_install(clean_repo, &planned.rel);
                match &planned.expectation {
                    WriteExpectation::Absent => {
                        unix_worktree::install_absent_noclobber_at(
                            staged,
                            &parent_dir,
                            &leaf,
                            &planned.rel,
                            &planned.target_mode,
                        )?;
                    }
                    WriteExpectation::Existing {
                        old,
                        recovery_target,
                    } => {
                        unix_worktree::replace_existing_preserving_concurrent_edits_at(
                            staged,
                            unix_worktree::ReplaceEntryAt {
                                parent: &parent_dir,
                                leaf: &leaf,
                                staging_dir: &staging_dir,
                                rel: &planned.rel,
                                target_mode: &planned.target_mode,
                                old,
                                recovery_target: recovery_target.as_ref(),
                                lock_token,
                                check_filemode,
                            },
                        )?;
                    }
                }
                final_expected_targets.push((planned.rel.clone(), target_expected));
            }
            #[cfg(not(unix))]
            {
                let (temp_path, target_expected) =
                    stage_blob_into_temp(&staging_parent, &planned.target_mode, blob_reader)?;
                let full = resolve_safe_path(clean_repo, &planned.rel)?;
                let parent = effective_parent(&full)?;
                ensure_dir_no_symlink(&parent)?;
                match &planned.expectation {
                    WriteExpectation::Absent => {
                        install_absent_noclobber(
                            temp_path,
                            &full,
                            &parent,
                            &planned.rel,
                            &planned.target_mode,
                        )?;
                    }
                    WriteExpectation::Existing {
                        old,
                        recovery_target,
                    } => {
                        replace_existing_preserving_concurrent_edits(
                            temp_path,
                            ReplaceEntryNonUnix {
                                full: &full,
                                parent: &parent,
                                staging_dir: &staging_parent,
                                rel: &planned.rel,
                                target_mode: &planned.target_mode,
                                old,
                                recovery_target: recovery_target.as_ref(),
                                lock_token,
                                check_filemode,
                            },
                        )?;
                    }
                }
                final_expected_targets.push((planned.rel.clone(), target_expected));
            }
            #[cfg(test)]
            if idx == 0 {
                test_hooks::after_first_worktree_blob_write()?;
            }
            Ok(())
        })?;
    }

    // Remove verified previously tracked files absent from the target commit, holding
    // verified directory handles and preserving any concurrent edit or recreated entry.
    let mut removed_count = 0usize;
    for planned in &to_remove {
        #[cfg(unix)]
        let removed = {
            match root_dir.open_parent_for_rel(&planned.rel, false)? {
                None => {
                    if mode == SyncMode::Recovery {
                        false
                    } else {
                        return Err(GitError::InvalidMapping(format!(
                            "refusing to remove missing tracked file {:?}",
                            planned.rel
                        )));
                    }
                }
                Some((parent_dir, leaf)) => {
                    unix_worktree::remove_verified_preserving_concurrent_edits_at(
                        unix_worktree::RemoveEntryAt {
                            parent: &parent_dir,
                            leaf: &leaf,
                            staging_dir: &staging_dir,
                            rel: &planned.rel,
                            expected: &planned.expected,
                            lock_token,
                            mode,
                            check_filemode,
                        },
                    )?
                }
            }
        };
        #[cfg(not(unix))]
        let removed = {
            let is_tracked_symlink = planned.expected.mode == "120000";
            let full = if is_tracked_symlink {
                resolve_safe_path_allow_leaf_symlink(clean_repo, &planned.rel)?
            } else {
                resolve_safe_path(clean_repo, &planned.rel)?
            };
            remove_verified_preserving_concurrent_edits(
                &full,
                &staging_parent,
                &planned.rel,
                &planned.expected,
                lock_token,
                mode,
                check_filemode,
            )?
        };
        if removed {
            removed_count += 1;
            #[cfg(test)]
            if removed_count == 1 {
                test_hooks::after_first_worktree_removal()?;
            }
        }
    }
    let _ = removed_count;

    #[cfg(unix)]
    let prepared = {
        verify_identity()?;
        #[cfg(test)]
        test_hooks::after_index_staging_precheck_before_read_tree(git_dir);
        let index = PreparedIndex::build(&git_dir_handle, commit_sha, &target_tree)?;
        let fresh_staging = git_dir_handle.open_subpath_dir(
            &[DEFAULT_SPARKLES_GIT_SUBDIR, DEFAULT_STAGING_SUBDIR],
            false,
            ".git/sparkles/staging",
        )?;
        if !fresh_staging
            .map(|s| s.same_dir(&staging_dir))
            .transpose()?
            .unwrap_or(false)
        {
            return Err(GitError::UnsafePath {
                path: staging_dir.display_path.display().to_string(),
                reason: "checkout staging directory changed during index construction".into(),
            });
        }
        index
    };
    #[cfg(not(unix))]
    let tmp_index_path = {
        let tmp_index = tempfile::Builder::new()
            .prefix("sync-index-")
            .tempfile_in(&staging_parent)
            .map_err(|e| GitError::io(&staging_parent, e))?;
        let tmp_index_path = tmp_index.into_temp_path();
        let _ = fs::remove_file(&tmp_index_path);
        let tmp_index_str = tmp_index_path.to_string_lossy().into_owned();
        let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];
        run_git(clean_repo, &["read-tree", commit_sha], &idx_env)?;

        tmp_index_path
    };

    // All potentially blocking index construction precedes the final worktree checks.
    debug_assert_eq!(final_expected_targets.len(), target_tree.len());
    #[cfg(unix)]
    {
        verify_identity()?;
        for (rel, expected) in &final_expected_targets {
            let Some((parent_dir, leaf)) = root_dir.open_parent_for_rel(rel, false)? else {
                return Err(GitError::InvalidMapping(format!(
                    "refusing index publication: tracked target file {rel:?} is no longer \
                     reachable at its verified worktree path"
                )));
            };
            if !unix_worktree::verify_at_matches_expected(
                &parent_dir,
                &leaf,
                rel,
                expected,
                check_filemode,
            )? {
                return Err(GitError::InvalidMapping(format!(
                    "refusing index publication: tracked target file {rel:?} is missing or \
                     modified at its verified worktree path"
                )));
            }
        }
    }
    #[cfg(not(unix))]
    {
        for (rel, expected) in &final_expected_targets {
            let full = resolve_safe_path(clean_repo, rel)?;
            if !verify_path_matches_expected(&full, rel, expected, check_filemode)? {
                return Err(GitError::InvalidMapping(format!(
                    "refusing index publication: tracked target file {rel:?} is missing or \
                     modified at its verified worktree path"
                )));
            }
        }
    }
    verify_stale_absences(
        clean_repo,
        &old_tree,
        &target_tree,
        #[cfg(unix)]
        &root_dir,
    )?;
    // Unix syncs the containing directory at mkdir. Windows also needs this
    // walk on the first checkout to persist new directories in the worktree root.
    if cfg!(windows) || mode == SyncMode::Recovery {
        sync_target_dirs()?;
    }
    #[cfg(unix)]
    {
        verify_identity()?;
        index_lock.verify_ownership()?;
        prepared.verify_inode(&prepared.dir)?;
        if git_dir_handle.has_leaf(c"index")? {
            git_dir_handle.open_regular_file_at(c"index", "Git index destination")?;
        }
        run_git_at(
            &git_dir_handle,
            &[
                "-c",
                "core.fsync=reference",
                "symbolic-ref",
                "HEAD",
                &ref_name,
            ],
            CheckoutIndex::Repository,
        )?;
        #[cfg(test)]
        test_hooks::after_symbolic_ref_before_index()?;
        index_lock.commit_prepared_index(&git_dir_handle, &prepared)?;
        verify_identity()?;
    }
    #[cfg(not(unix))]
    {
        run_git(clean_repo, &["symbolic-ref", "HEAD", &ref_name], &[])?;
        #[cfg(test)]
        test_hooks::after_symbolic_ref_before_index()?;
        index_lock.commit_index_from_path(git_dir, &tmp_index_path)?;
    }
    Ok(())
}
