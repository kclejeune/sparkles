//! Unix `dirfd`-based worktree verification, atomic replacement/removal, and move-out recovery.

use super::dirfd::{MAX_SYMLINK_TARGET_BYTES, StagedAtFile, VerifiedDir};
use super::*;
use std::ffi::{CStr, CString};

pub(super) fn stream_compare_and_hash_worktree_entry_at(
    root_dir: &VerifiedDir,
    rel: &str,
    expected: &TreeBlobEntry,
    blob_size: u64,
    blob_reader: &mut dyn Read,
    check_filemode: bool,
) -> GitResult<(bool, String)> {
    let mut hasher = Sha256Stream::new();
    if expected.mode == "120000" {
        if blob_size > MAX_SYMLINK_TARGET_BYTES as u64 {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
        let mut target_blob = Vec::with_capacity(blob_size as usize);
        blob_reader
            .read_to_end(&mut target_blob)
            .map_err(|e| GitError::GitCommand {
                args: vec!["cat-file".into(), "--batch".into()],
                status: None,
                stderr: e.to_string(),
            })?;
        hasher.update(&target_blob);
        let digest = hasher.finalize_hex();
        let Some((parent, leaf)) = root_dir.open_parent_for_rel(rel, false)? else {
            return Ok((false, digest));
        };
        let st = match parent.lstat_at(&leaf) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((false, digest)),
            Err(e) => return Err(GitError::io(parent.child_display(&leaf), e)),
        };
        if (st.st_mode & libc::S_IFMT) != libc::S_IFLNK {
            return Ok((false, digest));
        }
        let Some(raw_target) = parent
            .readlink_at(&leaf)
            .map_err(|e| GitError::io(parent.child_display(&leaf), e))?
        else {
            return Ok((false, digest));
        };
        return Ok((raw_target == target_blob, digest));
    }

    if expected.mode != "100644" && expected.mode != "100755" {
        let _ = drain_and_hash_reader(blob_reader, &mut hasher);
        return Ok((false, hasher.finalize_hex()));
    }

    let Some((parent, leaf)) = root_dir.open_parent_for_rel(rel, false)? else {
        let _ = drain_and_hash_reader(blob_reader, &mut hasher);
        return Ok((false, hasher.finalize_hex()));
    };
    let st = match parent.lstat_at(&leaf) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
        Err(e) => return Err(GitError::io(parent.child_display(&leaf), e)),
    };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        let _ = drain_and_hash_reader(blob_reader, &mut hasher);
        return Ok((false, hasher.finalize_hex()));
    }
    if check_filemode {
        // Git maps regular files to 100755 vs 100644 strictly using the owner execute bit.
        let is_exec = (st.st_mode & 0o100) != 0;
        let expect_exec = expected.mode == "100755";
        if is_exec != expect_exec {
            let _ = drain_and_hash_reader(blob_reader, &mut hasher);
            return Ok((false, hasher.finalize_hex()));
        }
    }
    if st.st_size < 0 || (st.st_size as u64) != blob_size {
        let _ = drain_and_hash_reader(blob_reader, &mut hasher);
        return Ok((false, hasher.finalize_hex()));
    }
    let (mut file, actual_len) = parent.open_regular_file_at(&leaf, rel)?;
    if actual_len != blob_size {
        let _ = drain_and_hash_reader(blob_reader, &mut hasher);
        return Ok((false, hasher.finalize_hex()));
    }
    stream_compare_open_file_and_blob(&mut file, &parent.child_display(&leaf), blob_reader, hasher)
}

pub(super) fn verify_at_matches_expected(
    dir: &VerifiedDir,
    name: &CStr,
    rel: &str,
    expected: &ExpectedFileContent,
    check_filemode: bool,
) -> GitResult<bool> {
    let st = match dir.lstat_at(name) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(GitError::io(dir.child_display(name), e)),
    };
    let ftype = st.st_mode & libc::S_IFMT;
    if expected.mode == "120000" {
        if ftype != libc::S_IFLNK {
            return Ok(false);
        }
        let Some(raw) = dir
            .readlink_at(name)
            .map_err(|e| GitError::io(dir.child_display(name), e))?
        else {
            return Ok(false);
        };
        return Ok(raw.len() as u64 == expected.len && sha256_hex(&raw) == expected.sha256);
    }
    if expected.mode != "100644" && expected.mode != "100755" {
        return Ok(false);
    }
    if ftype != libc::S_IFREG {
        return Ok(false);
    }
    if check_filemode {
        let is_exec = (st.st_mode & 0o100) != 0;
        let expect_exec = expected.mode == "100755";
        if is_exec != expect_exec {
            return Ok(false);
        }
    }
    if st.st_size < 0 || (st.st_size as u64) != expected.len {
        return Ok(false);
    }
    let (mut file, actual_len) = dir.open_regular_file_at(name, rel)?;
    if actual_len != expected.len {
        return Ok(false);
    }
    let mut hasher = Sha256Stream::new();
    let total = drain_and_hash_reader(&mut file, &mut hasher)
        .map_err(|e| GitError::io(dir.child_display(name), e))?;
    Ok(total == expected.len && hasher.finalize_hex() == expected.sha256)
}

fn restage_staged_into_dir(
    staged: StagedAtFile,
    dest_dir: &VerifiedDir,
    target_mode: &str,
    rel: &str,
) -> GitResult<StagedAtFile> {
    let (mut src, _) = staged.dir.open_regular_file_at(&staged.name, rel)?;
    let next = dest_dir.create_staged_file(".sparkles-wt-", target_mode, &mut src)?;
    drop(src);
    drop(staged);
    Ok(next)
}

fn is_unsupported_os_err(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
    ) || e.kind() == io::ErrorKind::Unsupported
}

fn move_to_slot(
    parent: &VerifiedDir,
    leaf: &CStr,
    base: &VerifiedDir,
    receipt: &CStr,
) -> GitResult<moveout::Slot> {
    let attempt = |base: &VerifiedDir| {
        let slot = moveout::Slot::create(base, receipt)?;
        #[cfg(test)]
        test_hooks::before_slot_capture(&slot.dir.child_display(moveout::ENTRY));
        if let Err(e) = parent.rename_noreplace_at(leaf, &slot.dir, moveout::ENTRY) {
            slot.release_claim()?;
            return Err(GitError::io(parent.child_display(leaf), e));
        }
        Ok(slot)
    };
    match attempt(base) {
        Err(GitError::Io { source, .. }) if source.kind() == io::ErrorKind::CrossesDevices => {
            attempt(parent)
        }
        result => result,
    }
}

fn sync_before_retirement(parent: &VerifiedDir) -> GitResult<()> {
    #[cfg(test)]
    if test_hooks::take_fail_install_parent_sync() {
        return Err(GitError::io(
            &parent.display_path,
            io::Error::other("injected post-install parent sync failure"),
        ));
    }
    parent.sync()
}

pub(super) fn install_absent_noclobber_at(
    mut staged: StagedAtFile,
    parent: &VerifiedDir,
    leaf: &CStr,
    rel: &str,
    target_mode: &str,
) -> GitResult<()> {
    let try_once = |s: &mut StagedAtFile| -> io::Result<()> {
        match s.dir.rename_noreplace_at(&s.name, parent, leaf) {
            Ok(()) => {
                s.disarm();
                return Ok(());
            }
            Err(e) if is_unsupported_os_err(&e) => {}
            Err(e) => return Err(e),
        }
        s.dir.link_at(&s.name, parent, leaf)?;
        let _ = s.dir.unlink_at(&s.name);
        s.disarm();
        Ok(())
    };

    let mut res = try_once(&mut staged);
    if let Err(ref e) = res
        && e.kind() == io::ErrorKind::CrossesDevices
    {
        staged = restage_staged_into_dir(staged, parent, target_mode, rel)?;
        res = try_once(&mut staged);
    }
    match res {
        Ok(()) => {
            parent.sync()?;
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(GitError::UnsafePath {
            path: rel.to_string(),
            reason: format!(
                "refusing to overwrite file created concurrently at {rel:?} in repository \
                 working tree"
            ),
        }),
        Err(e) => Err(GitError::io(parent.child_display(leaf), e)),
    }
}

pub(super) struct ReplaceEntryAt<'a> {
    pub(super) parent: &'a VerifiedDir,
    pub(super) leaf: &'a CStr,
    pub(super) staging_dir: &'a VerifiedDir,
    pub(super) rel: &'a str,
    pub(super) target_mode: &'a str,
    pub(super) old: &'a ExpectedFileContent,
    pub(super) recovery_target: Option<&'a ExpectedFileContent>,
    pub(super) lock_token: &'a str,
    pub(super) check_filemode: bool,
}

pub(super) fn replace_existing_preserving_concurrent_edits_at(
    mut staged: StagedAtFile,
    req: ReplaceEntryAt<'_>,
) -> GitResult<()> {
    let ReplaceEntryAt {
        parent,
        leaf,
        staging_dir,
        rel,
        target_mode,
        old,
        recovery_target,
        lock_token,
        check_filemode,
    } = req;
    // 1. Mutation-boundary ownership re-check BEFORE touching `(parent, leaf)`.
    if let Some(rt) = recovery_target
        && verify_at_matches_expected(parent, leaf, rel, rt, check_filemode)?
    {
        return Ok(());
    }
    if !verify_at_matches_expected(parent, leaf, rel, old, check_filemode)? {
        return Err(GitError::InvalidMapping(format!(
            "refusing to overwrite locally modified tracked file {rel:?}"
        )));
    }

    #[cfg(test)]
    test_hooks::before_existing_replace_mutation(&parent.display_path, leaf);

    let parent_dev = parent.dev()?;
    if staged.dir.dev()? != parent_dev {
        staged = restage_staged_into_dir(staged, parent, target_mode, rel)?;
    }
    let receipt = CString::new(replacement_moveout_name(lock_token, rel)).unwrap();
    let base = if staging_dir.dev()? == parent_dev {
        staging_dir
    } else {
        parent
    };
    let slot = move_to_slot(parent, leaf, base, &receipt)?;
    let backup_dir = &slot.dir;
    let backup_name = moveout::ENTRY;
    // Establish durable move-out directory boundary before proceeding; on failure, try to
    // restore without clobbering and never unlink the move-out.
    let moveout_sync_res = {
        #[cfg(test)]
        let injected = test_hooks::take_fail_moveout_sync();
        #[cfg(not(test))]
        let injected = false;
        if injected {
            Err(GitError::io(
                &backup_dir.display_path,
                io::Error::other("injected move-out directory sync failure"),
            ))
        } else {
            backup_dir.sync()
        }
    };
    if let Err(sync_err) = moveout_sync_res {
        if backup_dir
            .rename_noreplace_at(backup_name, parent, leaf)
            .is_ok()
        {
            let _ = parent.sync();
            let _ = backup_dir.sync();
        }
        return Err(sync_err);
    }

    #[cfg(test)]
    test_hooks::after_move_out_before_verify(leaf)?;

    // `backup_dir/backup_name` now holds whatever was at `(parent, leaf)` at rename time
    // and is NEVER auto-unlinked until verified unmodified.
    let backup_matches = || {
        let matches = |expected| {
            matches!(
                verify_at_matches_expected(backup_dir, backup_name, rel, expected, check_filemode),
                Ok(true)
            )
        };
        matches(old) || recovery_target.is_some_and(matches)
    };
    if !backup_matches() {
        match backup_dir.rename_noreplace_at(backup_name, parent, leaf) {
            Ok(()) => {
                let _ = parent.sync();
                let _ = backup_dir.sync();
                return Err(GitError::InvalidMapping(format!(
                    "refusing to overwrite concurrently modified tracked file {rel:?}"
                )));
            }
            Err(restore_err) => {
                let preserved = backup_dir.child_display(backup_name);
                let _ = parent.sync();
                return Err(GitError::InvalidMapping(format!(
                    "refusing to overwrite concurrently modified tracked file {rel:?}; \
                     could not restore without clobbering ({restore_err}), displaced file \
                     preserved at {}",
                    preserved.display()
                )));
            }
        }
    }

    #[cfg(test)]
    test_hooks::after_move_out_before_install(&parent.display_path, leaf);

    let install = |s: &StagedAtFile| s.dir.rename_noreplace_at(&s.name, parent, leaf);
    let mut result = install(&staged);
    if let Err(e) = &result
        && e.kind() == io::ErrorKind::CrossesDevices
    {
        // Bind mounts can share st_dev. The old file remains in its receipted
        // slot if restaging fails, so recovery can restore it without clobbering.
        staged = restage_staged_into_dir(staged, parent, target_mode, rel)?;
        result = install(&staged);
    }
    let collided = match result {
        Ok(()) => {
            staged.disarm();
            false
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
        Err(e) => {
            let _ = backup_dir.rename_noreplace_at(backup_name, parent, leaf);
            parent.sync()?;
            backup_dir.sync()?;
            return Err(GitError::io(parent.child_display(leaf), e));
        }
    };

    sync_before_retirement(parent)?;
    #[cfg(test)]
    test_hooks::after_displaced_parent_sync(&backup_dir.child_display(backup_name));
    if !backup_matches() {
        // Keep the receipt and its entry together so every retry can report the save.
        let preserved = backup_dir.child_display(backup_name);
        return Err(GitError::InvalidMapping(format!(
            "refusing to discard tracked file {rel:?} modified during replacement; preserved at {}",
            preserved.display()
        )));
    }
    backup_dir
        .unlink_at(backup_name)
        .map_err(|e| GitError::io(backup_dir.child_display(backup_name), e))?;
    slot.retire()?;
    if collided {
        return Err(GitError::InvalidMapping(format!(
            "refusing to overwrite concurrently replaced tracked file {rel:?}"
        )));
    }
    Ok(())
}

pub(super) struct RemoveEntryAt<'a> {
    pub(super) parent: &'a VerifiedDir,
    pub(super) leaf: &'a CStr,
    pub(super) staging_dir: &'a VerifiedDir,
    pub(super) rel: &'a str,
    pub(super) expected: &'a ExpectedFileContent,
    pub(super) lock_token: &'a str,
    pub(super) mode: SyncMode,
    pub(super) check_filemode: bool,
}

pub(super) fn remove_verified_preserving_concurrent_edits_at(
    req: RemoveEntryAt<'_>,
) -> GitResult<bool> {
    let RemoveEntryAt {
        parent,
        leaf,
        staging_dir,
        rel,
        expected,
        lock_token,
        mode,
        check_filemode,
    } = req;
    match parent.lstat_at(leaf) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if mode == SyncMode::Recovery {
                return Ok(false);
            }
            return Err(GitError::InvalidMapping(format!(
                "refusing to remove missing tracked file {rel:?}"
            )));
        }
        Err(e) => return Err(GitError::io(parent.child_display(leaf), e)),
        Ok(_) => {}
    }

    // 1. Mutation-boundary ownership re-check BEFORE moving `(parent, leaf)`.
    if !verify_at_matches_expected(parent, leaf, rel, expected, check_filemode)? {
        return Err(GitError::InvalidMapping(format!(
            "refusing to remove locally modified tracked file {rel:?}"
        )));
    }

    #[cfg(test)]
    test_hooks::before_removal_move(&parent.display_path, leaf);

    // 2. Atomically move `(parent, leaf)` into `staging_dir` (or same-filesystem temp in
    //    `parent` on `EXDEV`, never falling back to verify-then-unlink-by-name), verify the
    //    moved entry, and restore strictly without clobbering any newly created entry.
    let receipt = CString::new(removal_moveout_name(lock_token, rel)).unwrap();
    let base = if staging_dir.dev()? == parent.dev()? {
        staging_dir
    } else {
        parent
    };
    let slot = match move_to_slot(parent, leaf, base, &receipt) {
        Err(GitError::Io { source, .. })
            if source.kind() == io::ErrorKind::NotFound && mode == SyncMode::Recovery =>
        {
            return Ok(false);
        }
        result => result?,
    };
    let trash_dir = &slot.dir;
    let trash_name = moveout::ENTRY;
    let trash_sync_res = {
        #[cfg(test)]
        let injected = test_hooks::take_fail_moveout_sync();
        #[cfg(not(test))]
        let injected = false;
        if injected {
            Err(GitError::io(
                &trash_dir.display_path,
                io::Error::other("injected move-out directory sync failure"),
            ))
        } else {
            trash_dir.sync()
        }
    };
    if let Err(sync_err) = trash_sync_res {
        if trash_dir
            .rename_noreplace_at(trash_name, parent, leaf)
            .is_ok()
        {
            let _ = parent.sync();
            let _ = trash_dir.sync();
        }
        return Err(sync_err);
    }

    #[cfg(test)]
    test_hooks::after_removal_move_before_verify(&parent.display_path, leaf);

    parent.sync()?;
    #[cfg(test)]
    test_hooks::after_displaced_parent_sync(&trash_dir.child_display(trash_name));
    let still_matches = matches!(
        verify_at_matches_expected(trash_dir, trash_name, rel, expected, check_filemode),
        Ok(true)
    );
    if !still_matches {
        match trash_dir.rename_noreplace_at(trash_name, parent, leaf) {
            Ok(()) => {
                let _ = parent.sync();
                let _ = trash_dir.sync();
                return Err(GitError::InvalidMapping(format!(
                    "refusing to remove concurrently modified tracked file {rel:?}"
                )));
            }
            Err(restore_err) => {
                let preserved = trash_dir.child_display(trash_name);
                let _ = parent.sync();
                return Err(GitError::InvalidMapping(format!(
                    "refusing to remove concurrently modified tracked file {rel:?}; could \
                     not restore without overwriting new entry ({restore_err}), displaced \
                     file preserved at {}",
                    preserved.display()
                )));
            }
        }
    }

    match trash_dir.unlink_at(trash_name) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(GitError::io(trash_dir.child_display(trash_name), e)),
    }
    slot.retire()?;
    Ok(true)
}

/// Reconcile verified private move-out directories left by an abrupt exit
/// during replacement or removal before recovery preflight inspects the working
/// tree. Missing destinations are restored without clobbering so unmodified files proceed
/// cleanly and modified/unreadable files are preserved at their original path and refused.
pub(super) fn reconcile_interrupted_moveouts_at(
    clean_repo: &Path,
    root_dir: &VerifiedDir,
    existing_staging: Option<&VerifiedDir>,
    old_tree: &BTreeMap<String, TreeBlobEntry>,
    target_tree: &BTreeMap<String, TreeBlobEntry>,
    lock_token: &str,
    check_filemode: bool,
) -> GitResult<()> {
    struct PendingMoveoutCheck<'a> {
        rel: &'a str,
        slot: moveout::Slot,
        parent: VerifiedDir,
        old_entry: &'a TreeBlobEntry,
        target_entry: Option<&'a TreeBlobEntry>,
    }

    let mut need_verify: Vec<PendingMoveoutCheck<'_>> = Vec::new();
    for (rel, old_entry) in old_tree {
        validate_relative_path(rel)?;
        let target_entry = target_tree.get(rel);
        let moveout_name_str = if target_entry.is_some() {
            replacement_moveout_name(lock_token, rel)
        } else {
            removal_moveout_name(lock_token, rel)
        };
        let moveout_name =
            CString::new(moveout_name_str.as_bytes()).map_err(|_| GitError::UnsafePath {
                path: moveout_name_str.clone(),
                reason: "move-out name contains NUL".into(),
            })?;

        let parent_opt = root_dir.open_parent_for_rel(rel, false)?;
        let mut candidate_dirs: Vec<VerifiedDir> = Vec::new();
        if let Some(s) = existing_staging {
            match s.lstat_at(&moveout_name) {
                Ok(_) => candidate_dirs.push(s.try_clone()?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(GitError::io(s.child_display(&moveout_name), e)),
            }
        }
        if let Some((ref p, _)) = parent_opt
            && !existing_staging.is_some_and(|s| s.same_dir(p).unwrap_or(false))
        {
            match p.lstat_at(&moveout_name) {
                Ok(_) => candidate_dirs.push(p.try_clone()?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(GitError::io(p.child_display(&moveout_name), e)),
            }
        }

        for base in candidate_dirs {
            let Some(slot) = moveout::Slot::recover(&base, &moveout_name)? else {
                continue;
            };
            let (parent, leaf) = root_dir
                .open_parent_for_rel(rel, true)?
                .expect("created parent");
            if !slot.has_entry()? {
                parent.sync()?;
                slot.retire()?;
                continue;
            }
            if !parent.has_leaf(&leaf)? {
                match slot.dir.rename_noreplace_at(moveout::ENTRY, &parent, &leaf) {
                    Ok(()) => {
                        parent.sync()?;
                        slot.retire()?;
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(GitError::io(parent.child_display(&leaf), e)),
                }
            }
            need_verify.push(PendingMoveoutCheck {
                rel,
                slot,
                parent,
                old_entry,
                target_entry,
            });
        }
    }

    if need_verify.is_empty() {
        return Ok(());
    }

    // Stream the old (and optional target) blobs to verify whether leftover move-outs are
    // unmodified before unlinking them; preserve any modified or unreadable move-out.
    let mut oids: Vec<&str> = Vec::with_capacity(need_verify.len() * 2);
    for item in &need_verify {
        oids.push(item.old_entry.oid.as_str());
        if let Some(te) = item.target_entry {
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
    for item in need_verify {
        let (old_len, old_sha) = hashed_iter
            .next()
            .expect("stream_git_blobs emitted one entry per requested oid");
        let old_expected = ExpectedFileContent {
            mode: item.old_entry.mode.clone(),
            len: old_len,
            sha256: old_sha,
        };
        let target_expected = item.target_entry.map(|te| {
            let (t_len, t_sha) = hashed_iter
                .next()
                .expect("stream_git_blobs emitted one entry per requested oid");
            ExpectedFileContent {
                mode: te.mode.clone(),
                len: t_len,
                sha256: t_sha,
            }
        });
        sync_before_retirement(&item.parent)?;
        let matches_expected = matches!(
            verify_at_matches_expected(
                &item.slot.dir,
                moveout::ENTRY,
                item.rel,
                &old_expected,
                check_filemode,
            ),
            Ok(true)
        ) || target_expected.as_ref().is_some_and(|te| {
            matches!(
                verify_at_matches_expected(
                    &item.slot.dir,
                    moveout::ENTRY,
                    item.rel,
                    te,
                    check_filemode,
                ),
                Ok(true)
            )
        });
        if matches_expected {
            match item.slot.dir.unlink_at(moveout::ENTRY) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(GitError::io(item.slot.dir.child_display(moveout::ENTRY), e));
                }
            }
            item.slot.retire()?;
        } else {
            let preserved = item.slot.dir.child_display(moveout::ENTRY);
            return Err(GitError::InvalidMapping(format!(
                "refusing pending recovery: interrupted move-out for {:?} was modified or \
                 unreadable and preserved at {}",
                item.rel,
                preserved.display()
            )));
        }
    }
    Ok(())
}
