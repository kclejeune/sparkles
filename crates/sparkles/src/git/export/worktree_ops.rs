//! Clean-state verification, preflight checks, and non-Unix worktree mutation helpers.

use super::*;

#[cfg(not(unix))]
pub(super) fn verify_path_matches_expected(
    full: &Path,
    rel: &str,
    expected: &ExpectedFileContent,
    _check_filemode: bool,
) -> GitResult<bool> {
    let meta = match fs::symlink_metadata(full) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(GitError::io(full, e)),
    };
    if expected.mode == "120000" {
        if !meta.file_type().is_symlink() {
            return Ok(false);
        }
        let target = fs::read_link(full).map_err(|e| GitError::io(full, e))?;
        let raw = target.as_os_str().as_encoded_bytes();
        return Ok(raw.len() as u64 == expected.len && sha256_hex(raw) == expected.sha256);
    }
    if expected.mode != "100644" && expected.mode != "100755" {
        return Ok(false);
    }
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(false);
    }
    if meta.len() != expected.len {
        return Ok(false);
    }
    let (mut file, actual_len) = open_regular_file_no_symlink(full, rel)?;
    if actual_len != expected.len {
        return Ok(false);
    }
    let mut hasher = Sha256Stream::new();
    let total = drain_and_hash_reader(&mut file, &mut hasher).map_err(|e| GitError::io(full, e))?;
    Ok(total == expected.len && hasher.finalize_hex() == expected.sha256)
}

/// Verify that the repository has no in-progress Git operation, that `.git/index` matches
/// `HEAD` exactly (never running `.gitattributes` clean/smudge filters), and that every
/// tracked working-tree file matches its raw `HEAD` blob bytes and mode.
pub(super) fn ensure_clean_git_state(repo_dir: &Path, git_dir: &Path) -> GitResult<()> {
    ensure_no_in_progress_git_op(git_dir)?;
    let head_sha = git_rev_parse_opt(repo_dir, "HEAD")?;
    let expected_tree = read_commit_tree_entries(repo_dir, head_sha.as_deref())?;
    let index_entries = read_index_entries(repo_dir)?;
    if index_entries != expected_tree {
        if head_sha.is_none() {
            return Err(GitError::InvalidMapping(
                "refusing to export into an unborn Git repository with pre-existing staged files \
                 in the index"
                    .into(),
            ));
        }
        return Err(GitError::InvalidMapping(
            "refusing to export into a Git repository with pre-existing staged changes in the \
             index"
                .into(),
        ));
    }
    if expected_tree.is_empty() {
        return Ok(());
    }
    let mut items: Vec<(&str, &TreeBlobEntry)> = Vec::with_capacity(expected_tree.len());
    let mut oids: Vec<&str> = Vec::with_capacity(expected_tree.len());
    for (rel, entry) in &expected_tree {
        if !matches!(entry.mode.as_str(), "100644" | "100755" | "120000") {
            return Err(GitError::InvalidMapping(format!(
                "refusing to export into a Git repository with unsupported tracked entry {rel:?} \
                 (mode {})",
                entry.mode
            )));
        }
        items.push((rel.as_str(), entry));
        oids.push(entry.oid.as_str());
    }
    let check_filemode = git_core_filemode(repo_dir);
    stream_git_blobs(repo_dir, &oids, |idx, _, blob_size, blob_reader| {
        let (rel, entry) = items[idx];
        let (matched, _) = stream_compare_and_hash_worktree_entry(
            repo_dir,
            rel,
            entry,
            blob_size,
            blob_reader,
            check_filemode,
        )?;
        if !matched {
            return Err(GitError::InvalidMapping(
                "refusing to export into a Git repository with uncommitted modifications to \
                 tracked files"
                    .into(),
            ));
        }
        Ok(())
    })
}

pub(super) fn list_tracked_paths_in_commit(
    clean_repo: &Path,
    commit_sha: Option<&str>,
) -> GitResult<HashSet<String>> {
    let entries = read_commit_tree_entries(clean_repo, commit_sha)?;
    Ok(entries.into_keys().collect())
}

pub(super) fn preflight_worktree_collisions(
    clean_repo: &Path,
    old_tracked: &HashSet<String>,
    new_paths: &[&str],
) -> GitResult<()> {
    for &rel in new_paths {
        let full = resolve_safe_path(clean_repo, rel)?;
        match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::io(&full, e)),
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GitError::UnsafePath {
                        path: rel.to_string(),
                        reason: "destination path in repository must not be a symlink".into(),
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(GitError::UnsafePath {
                        path: rel.to_string(),
                        reason: "destination path in repository is not a regular file".into(),
                    });
                }
                if !old_tracked.contains(rel) {
                    return Err(GitError::UnsafePath {
                        path: rel.to_string(),
                        reason: format!(
                            "refusing to overwrite unmanaged file {rel:?} in repository working tree"
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

pub(super) enum WriteExpectation {
    Absent,
    Existing {
        old: ExpectedFileContent,
        recovery_target: Option<ExpectedFileContent>,
    },
}

pub(super) struct PlannedWrite {
    pub(super) rel: String,
    pub(super) target_mode: String,
    pub(super) target_oid: String,
    pub(super) expectation: WriteExpectation,
}

pub(super) struct PlannedRemoval {
    pub(super) rel: String,
    pub(super) expected: ExpectedFileContent,
}

#[cfg(not(unix))]
pub(super) fn stage_blob_into_temp(
    staging_dir: &Path,
    target_mode: &str,
    blob_reader: &mut dyn Read,
) -> GitResult<(tempfile::TempPath, ExpectedFileContent)> {
    let mut tmp = tempfile::Builder::new()
        .prefix("worktree-")
        .tempfile_in(staging_dir)
        .map_err(|e| GitError::io(staging_dir, e))?;
    let mut hasher = Sha256Stream::new();
    let mut written = 0u64;
    {
        let mut bw = BufWriter::with_capacity(64 * 1024, tmp.as_file_mut());
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = blob_reader
                .read(&mut buf)
                .map_err(|e| GitError::io(staging_dir, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            written = written.saturating_add(n as u64);
            bw.write_all(&buf[..n])
                .map_err(|e| GitError::io(staging_dir, e))?;
        }
        bw.flush().map_err(|e| GitError::io(staging_dir, e))?;
    }
    tmp.as_file()
        .sync_all()
        .map_err(|e| GitError::io(tmp.path(), e))?;
    let expected = ExpectedFileContent {
        mode: target_mode.to_string(),
        len: written,
        sha256: hasher.finalize_hex(),
    };
    Ok((tmp.into_temp_path(), expected))
}

#[cfg(not(unix))]
pub(super) fn restage_temp_in_dir(
    temp_path: tempfile::TempPath,
    dest_dir: &Path,
    target_mode: &str,
) -> GitResult<tempfile::TempPath> {
    let mut src = File::open(&temp_path).map_err(|e| GitError::io(&temp_path, e))?;
    let (next, _) = stage_blob_into_temp(dest_dir, target_mode, &mut src)?;
    drop(temp_path);
    Ok(next)
}

#[cfg(not(unix))]
pub(super) fn install_absent_noclobber(
    temp_path: tempfile::TempPath,
    full: &Path,
    parent: &Path,
    rel: &str,
    target_mode: &str,
) -> GitResult<()> {
    checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
    match temp_path.persist_noclobber(full) {
        Ok(_) => {
            checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
            Ok(())
        }
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Err(GitError::UnsafePath {
            path: rel.to_string(),
            reason: format!(
                "refusing to overwrite file created concurrently at {rel:?} in repository working \
                 tree"
            ),
        }),
        Err(err) if err.error.kind() == io::ErrorKind::CrossesDevices => {
            let local_tmp = restage_temp_in_dir(err.path, parent, target_mode)?;
            match local_tmp.persist_noclobber(full) {
                Ok(_) => {
                    checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
                    Ok(())
                }
                Err(e2) if e2.error.kind() == io::ErrorKind::AlreadyExists => {
                    Err(GitError::UnsafePath {
                        path: rel.to_string(),
                        reason: format!(
                            "refusing to overwrite file created concurrently at {rel:?} in \
                             repository working tree"
                        ),
                    })
                }
                Err(e2) => Err(GitError::io(full, e2.error)),
            }
        }
        Err(err) => Err(GitError::io(full, err.error)),
    }
}

#[cfg(windows)]
pub(super) fn rename_path_noreplace(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }
    let wide = |p: &Path| -> io::Result<Vec<u16>> {
        let mut name: Vec<_> = p.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        name.push(0);
        Ok(name)
    };
    let src = wide(src)?;
    let dst = wide(dst)?;
    // SAFETY: both paths are NUL-terminated and live for the call. Zero flags prohibit
    // replacement and cross-volume copy/delete emulation, including for symlink leaves.
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(windows, unix)))]
pub(super) fn rename_path_noreplace(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(super) fn checkout_sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    test_hooks::before_directory_sync(dir)?;
    platform_sync_dir(dir)
}

#[cfg(unix)]
pub(super) use crate::fsutil::sync_dir as platform_sync_dir;

#[cfg(windows)]
pub(super) fn platform_sync_dir(dir: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS opens a directory handle. File::sync_all calls
    // FlushFileBuffers. Filesystems which refuse a directory flush fail closed.
    OpenOptions::new()
        .write(true)
        .custom_flags(0x0200_0000)
        .open(dir)?
        .sync_all()
}

#[cfg(not(any(unix, windows)))]
pub(super) fn platform_sync_dir(_: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(unix))]
pub(super) fn move_path_noclobber(
    src: &Path,
    parent: &Path,
    preferred_dir: &Path,
    name: &str,
    allow_missing: bool,
) -> GitResult<Option<moveout::Slot>> {
    checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
    let receipt = std::ffi::CString::new(name).expect("generated receipt name");
    let attempt = |base: &Path| {
        let slot = moveout::Slot::create(&moveout::path_ops::Dir(base.into()), &receipt)?;
        let dst = slot.dir.child_display(moveout::ENTRY);
        if let Err(e) = rename_path_noreplace(src, &dst) {
            slot.release_claim()?;
            return Err(GitError::io(src, e));
        }
        checkout_sync_dir(&slot.dir.0).map_err(|e| GitError::io(&slot.dir.0, e))?;
        Ok(slot)
    };
    let res = match attempt(preferred_dir) {
        Err(GitError::Io { source, .. }) if source.kind() == io::ErrorKind::CrossesDevices => {
            attempt(parent)
        }
        other => other,
    };
    match res {
        Err(GitError::Io { source, .. })
            if source.kind() == io::ErrorKind::NotFound && allow_missing =>
        {
            Ok(None)
        }
        other => other.map(Some),
    }
}

#[cfg(not(unix))]
pub(super) fn unlink_displaced(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

#[cfg(not(unix))]
pub(super) fn restore_path_noclobber(
    src: &Path,
    src_dir: &Path,
    dst: &Path,
    dst_parent: &Path,
) -> GitResult<bool> {
    match rename_path_noreplace(src, dst) {
        Ok(()) => {
            checkout_sync_dir(dst_parent).map_err(|e| GitError::io(dst_parent, e))?;
            checkout_sync_dir(src_dir).map_err(|e| GitError::io(src_dir, e))?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(GitError::io(dst, e)),
    }
}

#[cfg(not(unix))]
pub(super) struct ReplaceEntryNonUnix<'a> {
    pub(super) full: &'a Path,
    pub(super) parent: &'a Path,
    pub(super) staging_dir: &'a Path,
    pub(super) rel: &'a str,
    pub(super) target_mode: &'a str,
    pub(super) old: &'a ExpectedFileContent,
    pub(super) recovery_target: Option<&'a ExpectedFileContent>,
    pub(super) lock_token: &'a str,
    pub(super) check_filemode: bool,
}

#[cfg(not(unix))]
pub(super) fn replace_existing_preserving_concurrent_edits(
    mut temp_path: tempfile::TempPath,
    req: ReplaceEntryNonUnix<'_>,
) -> GitResult<()> {
    let ReplaceEntryNonUnix {
        full,
        parent,
        staging_dir,
        rel,
        target_mode,
        old,
        recovery_target,
        lock_token,
        check_filemode,
    } = req;
    if let Some(rt) = recovery_target
        && verify_path_matches_expected(full, rel, rt, check_filemode)?
    {
        return Ok(());
    }
    if !verify_path_matches_expected(full, rel, old, check_filemode)? {
        return Err(GitError::InvalidMapping(format!(
            "refusing to overwrite locally modified tracked file {rel:?}"
        )));
    }
    let backup_name = replacement_moveout_name(lock_token, rel);
    let slot = move_path_noclobber(full, parent, staging_dir, &backup_name, false)?
        .expect("missing source is an error");
    let backup_path = slot.dir.child_display(moveout::ENTRY);
    let backup_dir = &slot.dir.0;
    let backup_matches = |p: &Path| {
        matches!(
            verify_path_matches_expected(p, rel, old, check_filemode),
            Ok(true)
        ) || recovery_target.is_some_and(|rt| {
            matches!(
                verify_path_matches_expected(p, rel, rt, check_filemode),
                Ok(true)
            )
        })
    };
    if !backup_matches(&backup_path) {
        if restore_path_noclobber(&backup_path, backup_dir, full, parent)? {
            return Err(GitError::InvalidMapping(format!(
                "refusing to overwrite concurrently modified tracked file {rel:?}"
            )));
        }
        return Err(GitError::InvalidMapping(format!(
            "refusing to overwrite concurrently modified tracked file {rel:?}; \
             displaced file preserved at {}",
            backup_path.display()
        )));
    }
    let handle_collision = |backup: &Path| -> GitResult<()> {
        checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
        if backup_matches(backup) {
            unlink_displaced(backup).map_err(|e| GitError::io(backup, e))?;
            slot.retire()?;
            Err(GitError::InvalidMapping(format!(
                "refusing to overwrite concurrently replaced tracked file {rel:?}"
            )))
        } else {
            Err(GitError::InvalidMapping(format!(
                "refusing to overwrite concurrently replaced tracked file {rel:?}; \
                 displaced file preserved at {}",
                backup.display()
            )))
        }
    };
    let handle_persist_err = |backup: &Path, err: io::Error| -> GitResult<()> {
        if !restore_path_noclobber(backup, backup_dir, full, parent)? {
            let _ = checkout_sync_dir(parent);
        }
        Err(GitError::io(full, err))
    };
    if let Err(err) = temp_path.persist_noclobber(full) {
        if err.error.kind() == io::ErrorKind::CrossesDevices {
            temp_path = match restage_temp_in_dir(err.path, parent, target_mode) {
                Ok(next) => next,
                Err(restage_err) => {
                    if !restore_path_noclobber(&backup_path, backup_dir, full, parent)? {
                        let _ = checkout_sync_dir(parent);
                    }
                    return Err(restage_err);
                }
            };
            if let Err(e2) = temp_path.persist_noclobber(full) {
                if e2.error.kind() == io::ErrorKind::AlreadyExists {
                    return handle_collision(&backup_path);
                }
                return handle_persist_err(&backup_path, e2.error);
            }
        } else if err.error.kind() == io::ErrorKind::AlreadyExists {
            return handle_collision(&backup_path);
        } else {
            return handle_persist_err(&backup_path, err.error);
        }
    }
    // Establish durable replacement in `parent` BEFORE retiring the move-out backup.
    checkout_sync_dir(parent).map_err(|e| GitError::io(parent, e))?;
    if backup_matches(&backup_path) {
        match unlink_displaced(&backup_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::io(&backup_path, e)),
        }
        slot.retire()
    } else {
        Err(GitError::InvalidMapping(format!(
            "refusing to discard tracked file {rel:?} modified in place during replacement; \
             preserved at {}",
            backup_path.display()
        )))
    }
}

#[cfg(not(unix))]
pub(super) fn remove_verified_preserving_concurrent_edits(
    full: &Path,
    staging_dir: &Path,
    rel: &str,
    expected: &ExpectedFileContent,
    lock_token: &str,
    mode: SyncMode,
    check_filemode: bool,
) -> GitResult<bool> {
    match fs::symlink_metadata(full) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if mode == SyncMode::Recovery {
                return Ok(false);
            }
            return Err(GitError::InvalidMapping(format!(
                "refusing to remove missing tracked file {rel:?}"
            )));
        }
        Err(e) => return Err(GitError::io(full, e)),
        Ok(_) => {}
    }
    if !verify_path_matches_expected(full, rel, expected, check_filemode)? {
        return Err(GitError::InvalidMapping(format!(
            "refusing to remove locally modified tracked file {rel:?}"
        )));
    }
    let parent = effective_parent(full)?;
    let trash_name = removal_moveout_name(lock_token, rel);
    let Some(slot) = move_path_noclobber(
        full,
        &parent,
        staging_dir,
        &trash_name,
        mode == SyncMode::Recovery,
    )?
    else {
        return Ok(false);
    };
    let trash_path = slot.dir.child_display(moveout::ENTRY);
    let trash_dir = &slot.dir.0;
    checkout_sync_dir(&parent).map_err(|e| GitError::io(&parent, e))?;
    let still_matches = matches!(
        verify_path_matches_expected(&trash_path, rel, expected, check_filemode),
        Ok(true)
    );
    if !still_matches {
        if restore_path_noclobber(&trash_path, trash_dir, full, &parent)? {
            return Err(GitError::InvalidMapping(format!(
                "refusing to remove concurrently modified tracked file {rel:?}"
            )));
        }
        return Err(GitError::InvalidMapping(format!(
            "refusing to remove concurrently modified tracked file {rel:?}; \
             displaced file preserved at {}",
            trash_path.display()
        )));
    }
    match unlink_displaced(&trash_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(GitError::io(&trash_path, e)),
    }
    slot.retire()?;
    Ok(true)
}

#[cfg(not(unix))]
pub(super) fn reconcile_interrupted_moveouts_non_unix(
    clean_repo: &Path,
    git_dir: &Path,
    old_tree: &BTreeMap<String, TreeBlobEntry>,
    target_tree: &BTreeMap<String, TreeBlobEntry>,
    lock_token: &str,
    check_filemode: bool,
) -> GitResult<()> {
    let staging_dir = git_dir
        .join(DEFAULT_SPARKLES_GIT_SUBDIR)
        .join(DEFAULT_STAGING_SUBDIR);
    let mut need_verify: Vec<(
        String,
        PathBuf,
        moveout::Slot,
        TreeBlobEntry,
        Option<TreeBlobEntry>,
    )> = Vec::new();
    for (rel, old_entry) in old_tree {
        validate_relative_path(rel)?;
        let target_entry = target_tree.get(rel);
        let moveout_name = if target_entry.is_some() {
            replacement_moveout_name(lock_token, rel)
        } else {
            removal_moveout_name(lock_token, rel)
        };
        let full = if old_entry.mode == "120000" {
            resolve_safe_path_allow_leaf_symlink(clean_repo, rel)?
        } else {
            resolve_safe_path(clean_repo, rel)?
        };
        let parent = effective_parent(&full)?;
        let receipt = std::ffi::CString::new(moveout_name).unwrap();
        let mut candidates = vec![&staging_dir];
        if parent != staging_dir {
            candidates.push(&parent);
        }
        for base in candidates {
            let Some(slot) =
                moveout::Slot::recover(&moveout::path_ops::Dir(base.clone()), &receipt)?
            else {
                continue;
            };
            if !slot.has_entry()? {
                checkout_sync_dir(&parent).map_err(|e| GitError::io(&parent, e))?;
                slot.retire()?;
                continue;
            }
            let candidate = slot.dir.child_display(moveout::ENTRY);
            let dest_missing = match fs::symlink_metadata(&full) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Ok(_) => false,
                Err(e) => return Err(GitError::io(&full, e)),
            };
            if dest_missing {
                ensure_dir_no_symlink(&parent)?;
                match rename_path_noreplace(&candidate, &full) {
                    Ok(()) => {
                        checkout_sync_dir(&parent).map_err(|e| GitError::io(&parent, e))?;
                        slot.retire()?;
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(GitError::io(&full, e)),
                }
            }
            need_verify.push((
                rel.clone(),
                parent.clone(),
                slot,
                old_entry.clone(),
                target_entry.cloned(),
            ));
        }
    }
    if need_verify.is_empty() {
        return Ok(());
    }
    let mut oids: Vec<&str> = Vec::with_capacity(need_verify.len() * 2);
    for (_, _, _, old_entry, target_entry) in &need_verify {
        oids.push(old_entry.oid.as_str());
        if let Some(te) = target_entry {
            oids.push(te.oid.as_str());
        }
    }
    let mut hashed: Vec<(u64, String)> = Vec::with_capacity(oids.len());
    stream_git_blobs(clean_repo, &oids, |_, _, blob_size, blob_reader| {
        let mut hasher = Sha256Stream::new();
        let total =
            drain_and_hash_reader(blob_reader, &mut hasher).map_err(|e| GitError::GitCommand {
                args: vec!["cat-file".into(), "--batch".into()],
                status: None,
                stderr: e.to_string(),
            })?;
        if total != blob_size {
            return Err(GitError::GitCommand {
                args: vec!["cat-file".into(), "--batch".into()],
                status: None,
                stderr: format!("short blob read: expected {blob_size} bytes, got {total}"),
            });
        }
        hashed.push((blob_size, hasher.finalize_hex()));
        Ok(())
    })?;
    let mut hashed_iter = hashed.into_iter();
    for (rel, parent, slot, old_entry, target_entry) in need_verify {
        let candidate = slot.dir.child_display(moveout::ENTRY);
        checkout_sync_dir(&parent).map_err(|e| GitError::io(&parent, e))?;
        let (old_len, old_sha) = hashed_iter
            .next()
            .expect("stream_git_blobs emitted one entry per requested oid");
        let old_expected = ExpectedFileContent {
            mode: old_entry.mode,
            len: old_len,
            sha256: old_sha,
        };
        let target_expected = target_entry.map(|te| {
            let (t_len, t_sha) = hashed_iter
                .next()
                .expect("stream_git_blobs emitted one entry per requested oid");
            ExpectedFileContent {
                mode: te.mode,
                len: t_len,
                sha256: t_sha,
            }
        });
        let ok = matches!(
            verify_path_matches_expected(&candidate, &rel, &old_expected, check_filemode),
            Ok(true)
        ) || target_expected.as_ref().is_some_and(|te| {
            matches!(
                verify_path_matches_expected(&candidate, &rel, te, check_filemode),
                Ok(true)
            )
        });
        if ok {
            match unlink_displaced(&candidate) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(GitError::io(&candidate, e)),
            }
            slot.retire()?;
        } else {
            return Err(GitError::InvalidMapping(format!(
                "refusing pending recovery: interrupted move-out for {rel:?} was modified or \
                 unreadable and preserved at {}",
                candidate.display()
            )));
        }
    }
    Ok(())
}
