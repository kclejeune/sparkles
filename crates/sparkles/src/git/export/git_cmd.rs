//! Git subprocess invocation, repository locking, and `.git/index.lock` management.

use super::*;

// ------------------------------------------------------------ git subprocesses -----

/// Build a `git` command targeting `repo_dir` with all repository/index override environment
/// variables scrubbed and deterministic config flags applied.
pub(super) fn apply_git_command_defaults(cmd: &mut Command) {
    for var in GIT_ENV_SCRUB {
        cmd.env_remove(var);
    }
    cmd.args([
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.eol=lf",
        "-c",
        "core.safecrlf=false",
        "-c",
        "core.quotepath=false",
        "-c",
        "core.attributesFile=/dev/null",
    ]);
    #[cfg(unix)]
    cmd.args(["-c", "core.hooksPath=/dev/null"]);
}

pub(super) fn git_command(repo_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_dir);
    apply_git_command_defaults(&mut cmd);
    cmd
}

#[cfg(unix)]
pub(super) enum CheckoutIndex<'a> {
    Repository,
    Build(&'a str),
    Inspect(&'a File),
}

/// Run repository plumbing from the pinned Git directory. Relative index names and
/// GIT_DIR both resolve from the child's inherited directory, even after a rename.
#[cfg(unix)]
pub(super) fn run_git_at(
    git_dir: &dirfd::VerifiedDir,
    args: &[&str],
    index: CheckoutIndex<'_>,
) -> GitResult<Vec<u8>> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new("git");
    apply_git_command_defaults(&mut cmd);
    cmd.env("GIT_DIR", ".").args(args);
    match index {
        CheckoutIndex::Repository => {}
        CheckoutIndex::Build(name) => {
            cmd.env("GIT_INDEX_FILE", name);
        }
        CheckoutIndex::Inspect(file) => {
            let input = file
                .try_clone()
                .map_err(|e| GitError::io(&git_dir.display_path, e))?;
            cmd.stdin(input).env("GIT_INDEX_FILE", "/dev/fd/0");
        }
    }
    let fd = git_dir.raw_fd();
    // SAFETY: fchdir is async-signal-safe and the borrowed fd remains open until exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fchdir(fd) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    let failed = |status, stderr| GitError::GitCommand {
        args: args.iter().map(|s| s.to_string()).collect(),
        status,
        stderr,
    };
    let out = cmd.output().map_err(|e| failed(None, e.to_string()))?;
    if !out.status.success() {
        return Err(failed(
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(out.stdout)
}

/// Probe whether `clean_repo` itself is already a bare Git repository without walking into
/// enclosing parent repositories.
pub(super) fn is_bare_git_repo_at(clean_repo: &Path) -> GitResult<bool> {
    let canon = fs::canonicalize(clean_repo).map_err(|e| GitError::io(clean_repo, e))?;
    let mut cmd = git_command(&canon);
    if let Some(parent) = canon.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    let out = cmd
        .args(["rev-parse", "--is-bare-repository"])
        .output()
        .map_err(|e| GitError::GitCommand {
            args: vec!["rev-parse".into(), "--is-bare-repository".into()],
            status: None,
            stderr: e.to_string(),
        })?;
    Ok(out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true")
}

/// Ensure `repo_dir` is a standalone non-bare Git repository root (never an ancestor
/// repository, linked worktree, bare repository, or symlink) and return `(clean_repo, git_dir)`.
pub(super) fn ensure_standalone_git_repo(
    repo_dir: &Path,
    git_branch: &str,
) -> GitResult<(PathBuf, PathBuf)> {
    let clean_repo = ensure_dir_no_symlink(repo_dir)?;
    let dot_git = clean_repo.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GitError::UnsafePath {
                    path: dot_git.display().to_string(),
                    reason: "repository .git entry must not be a symlink".into(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(GitError::InvalidMapping(format!(
                    "{} uses a .git gitfile (linked worktree or submodule); standalone Git \
                     repository required",
                    clean_repo.display()
                )));
            }
            let git_dir = resolve_exact_git_dir(&clean_repo)?;
            Ok((clean_repo, git_dir))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if is_bare_git_repo_at(&clean_repo)? {
                return Err(GitError::InvalidMapping(format!(
                    "{} is a bare Git repository; export requires a standalone non-bare \
                     repository",
                    clean_repo.display()
                )));
            }
            // Initialize a brand-new standalone repository directly inside `clean_repo`,
            // even if `clean_repo` is nested inside an enclosing Git working tree.
            run_git(&clean_repo, &["init", "-q", "-b", git_branch], &[])?;
            let git_dir = resolve_exact_git_dir(&clean_repo)?;
            Ok((clean_repo, git_dir))
        }
        Err(e) => Err(GitError::io(&dot_git, e)),
    }
}

/// Verify that `repo_dir` itself is the exact top-level working tree of a standalone
/// non-bare Git repository (not a linked worktree, submodule, bare repo, or symlink) and
/// return its resolved `.git` directory.
pub(super) fn resolve_exact_git_dir(repo_dir: &Path) -> GitResult<PathBuf> {
    let clean_repo = verify_existing_dir_no_symlink(repo_dir, &repo_dir.display().to_string())?;
    let dot_git = clean_repo.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(GitError::UnsafePath {
                path: dot_git.display().to_string(),
                reason: "repository .git entry must not be a symlink".into(),
            });
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            return Err(GitError::InvalidMapping(format!(
                "{} uses a .git gitfile (linked worktree or submodule); standalone Git \
                 repository required",
                clean_repo.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(GitError::InvalidMapping(format!(
                "{} is not a Git repository root (no .git directory)",
                clean_repo.display()
            )));
        }
        Err(e) => return Err(GitError::io(&dot_git, e)),
    }

    let is_bare = run_git(&clean_repo, &["rev-parse", "--is-bare-repository"], &[])?;
    if is_bare.trim() != "false" {
        return Err(GitError::InvalidMapping(format!(
            "{} is a bare Git repository",
            clean_repo.display()
        )));
    }
    let inside = run_git(&clean_repo, &["rev-parse", "--is-inside-work-tree"], &[])?;
    if inside.trim() != "true" {
        return Err(GitError::InvalidMapping(format!(
            "{} is not a non-bare Git working tree",
            clean_repo.display()
        )));
    }
    let toplevel = run_git(&clean_repo, &["rev-parse", "--show-toplevel"], &[])?;
    let canon_top = fs::canonicalize(toplevel.trim()).map_err(|e| GitError::io(&clean_repo, e))?;
    let canon_repo = fs::canonicalize(&clean_repo).map_err(|e| GitError::io(&clean_repo, e))?;
    if canon_top != canon_repo {
        return Err(GitError::InvalidMapping(format!(
            "{} is not the Git repository root (top-level is {})",
            clean_repo.display(),
            canon_top.display()
        )));
    }

    let git_dir_raw = run_git(&clean_repo, &["rev-parse", "--git-dir"], &[])?;
    let git_dir = PathBuf::from(git_dir_raw.trim());
    let resolved = if git_dir.is_absolute() {
        git_dir
    } else {
        clean_repo.join(git_dir)
    };
    let resolved = verify_existing_dir_no_symlink(&resolved, &resolved.display().to_string())?;

    let common_raw = run_git(&clean_repo, &["rev-parse", "--git-common-dir"], &[])?;
    let common_dir = PathBuf::from(common_raw.trim());
    let resolved_common = if common_dir.is_absolute() {
        common_dir
    } else {
        clean_repo.join(common_dir)
    };
    let canon_git = fs::canonicalize(&resolved).map_err(|e| GitError::io(&resolved, e))?;
    let canon_common =
        fs::canonicalize(&resolved_common).map_err(|e| GitError::io(&resolved_common, e))?;
    if canon_git != canon_common {
        return Err(GitError::InvalidMapping(format!(
            "{} is a linked Git worktree (git-dir {} != git-common-dir {}); standalone Git \
             repository required",
            clean_repo.display(),
            canon_git.display(),
            canon_common.display()
        )));
    }
    Ok(canon_git)
}

pub(super) struct ExportLock {
    pub(super) _file: File,
}

pub(super) fn acquire_export_lock(git_dir: &Path) -> GitResult<ExportLock> {
    let sparkles_dir = ensure_child_dir_no_symlink(git_dir, DEFAULT_SPARKLES_GIT_SUBDIR)?;
    let lock_path = sparkles_dir.join("export.lock");
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(GitError::UnsafePath {
                path: lock_path.display().to_string(),
                reason: "export lock file must not be a symlink".into(),
            });
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(GitError::io(&lock_path, e)),
    }
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| GitError::io(&lock_path, e))?;
    file.lock().map_err(|e| GitError::io(&lock_path, e))?;
    Ok(ExportLock { _file: file })
}

pub(super) fn ensure_no_in_progress_git_op(git_dir: &Path) -> GitResult<()> {
    for marker in GIT_IN_PROGRESS_MARKERS {
        let p = git_dir.join(marker);
        match fs::symlink_metadata(&p) {
            Ok(_) => {
                return Err(GitError::InvalidMapping(format!(
                    "refusing to export into a Git repository with an in-progress operation \
                     ({marker} present)"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::io(&p, e)),
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TreeBlobEntry {
    pub(super) mode: String,
    pub(super) oid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SyncMode {
    Normal,
    Recovery,
}

pub(super) fn index_lock_payload(token: &str) -> Vec<u8> {
    format!("{INDEX_LOCK_PREFIX}{token}\n").into_bytes()
}

/// Exclusive lock on `<git-dir>/index.lock` following Git's lockfile protocol so external
/// `git add`/`git rm`/`git checkout` cannot race with index inspection, worktree sync, or
/// the atomic swap of `.git/index`.
///
/// The lock file contains a unique per-publication ownership token (`sparkles-git-index-lock-v1:<token>\n`)
/// and is also held with an OS advisory lock (`File::try_lock`), installed atomically via
/// `hard_link` from `<git-dir>/sparkles/staging/`. If a process crashes abruptly while
/// holding `.git/index.lock`, recovery under [`SyncMode::Recovery`] verifies both exact
/// token ownership and that no live process holds the OS lock before reclaiming it, while
/// refusing any active or foreign `.git/index.lock`.
pub(super) struct GitIndexLock {
    #[cfg(unix)]
    pub(super) dir: dirfd::VerifiedDir,
    pub(super) lock_path: PathBuf,
    pub(super) _file: Option<File>,
    pub(super) committed: bool,
}

impl GitIndexLock {
    pub(super) fn stage_initialized_lock_file(
        dir: &Path,
        payload: &[u8],
    ) -> GitResult<tempfile::NamedTempFile> {
        let mut tmp = tempfile::Builder::new()
            .prefix(".sparkles-index-lock-")
            .tempfile_in(dir)
            .map_err(|e| GitError::io(dir, e))?;
        tmp.as_file_mut()
            .write_all(payload)
            .map_err(|e| GitError::io(tmp.path(), e))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| GitError::io(tmp.path(), e))?;
        tmp.as_file()
            .try_lock()
            .map_err(|e| GitError::io(tmp.path(), io::Error::other(e.to_string())))?;
        Ok(tmp)
    }

    pub(super) fn try_hard_link_lock(src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(test)]
        if test_hooks::simulate_index_lock_hard_link_unsupported() {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        fs::hard_link(src, dst)
    }

    pub(super) fn try_rename_noreplace_lock(src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(test)]
        if test_hooks::simulate_index_lock_noreplace_unsupported() {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        #[cfg(target_os = "linux")]
        {
            renameat2_noreplace_path(src, dst)
        }
        #[cfg(windows)]
        {
            rename_path_noreplace(src, dst)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (src, dst);
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    pub(super) fn acquire(
        git_dir: &Path,
        lock_token: &str,
        allow_reclaim: bool,
    ) -> GitResult<Self> {
        #[cfg(unix)]
        let dir = dirfd::VerifiedDir::open_root(git_dir)?;
        let lock_path = git_dir.join("index.lock");
        let payload = index_lock_payload(lock_token);
        let sparkles_dir = ensure_child_dir_no_symlink(git_dir, DEFAULT_SPARKLES_GIT_SUBDIR)?;
        let staging_dir = ensure_child_dir_no_symlink(&sparkles_dir, DEFAULT_STAGING_SUBDIR)?;

        // Stage the ownership payload into a temp file, sync it, and lock its inode BEFORE
        // publishing it into `.git/index.lock` so `.git/index.lock` is never visible empty or
        // unlocked.
        let mut tmp = Self::stage_initialized_lock_file(&staging_dir, &payload)?;
        let mut link_res = Self::try_hard_link_lock(tmp.path(), &lock_path);
        if let Err(ref e) = link_res
            && e.kind() == io::ErrorKind::CrossesDevices
        {
            drop(tmp);
            tmp = Self::stage_initialized_lock_file(git_dir, &payload)?;
            link_res = Self::try_hard_link_lock(tmp.path(), &lock_path);
        }

        match link_res {
            Ok(()) => {
                let (file, tmp_path) = tmp.into_parts();
                // Arm the guard immediately on publication so a later `sync_dir` error still
                // cleans up our owned `.git/index.lock`.
                let guard = Self {
                    #[cfg(unix)]
                    dir,
                    lock_path,
                    _file: Some(file),
                    committed: false,
                };
                let _ = fs::remove_file(&tmp_path);
                checkout_sync_dir(git_dir).map_err(|e| GitError::io(git_dir, e))?;
                Ok(guard)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                drop(tmp);
                if allow_reclaim {
                    Self::try_reclaim(
                        &lock_path,
                        &payload,
                        #[cfg(unix)]
                        dir,
                    )
                } else {
                    Err(Self::busy_error(&lock_path))
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                ) =>
            {
                // Fallback only via atomic no-replace publication of the ALREADY written,
                // synced, and locked inode. Never create an empty unlocked `.git/index.lock`.
                let mut rename_res = Self::try_rename_noreplace_lock(tmp.path(), &lock_path);
                if let Err(ref e2) = rename_res
                    && e2.kind() == io::ErrorKind::CrossesDevices
                {
                    drop(tmp);
                    tmp = Self::stage_initialized_lock_file(git_dir, &payload)?;
                    rename_res = Self::try_rename_noreplace_lock(tmp.path(), &lock_path);
                }
                match rename_res {
                    Ok(()) => {
                        let (file, tmp_path) = tmp.into_parts();
                        let _ = tmp_path.keep();
                        let guard = Self {
                            #[cfg(unix)]
                            dir,
                            lock_path,
                            _file: Some(file),
                            committed: false,
                        };
                        checkout_sync_dir(git_dir).map_err(|err| GitError::io(git_dir, err))?;
                        Ok(guard)
                    }
                    Err(e2) if e2.kind() == io::ErrorKind::AlreadyExists => {
                        drop(tmp);
                        if allow_reclaim {
                            Self::try_reclaim(
                                &lock_path,
                                &payload,
                                #[cfg(unix)]
                                dir,
                            )
                        } else {
                            Err(Self::busy_error(&lock_path))
                        }
                    }
                    Err(e2) => {
                        drop(tmp);
                        Err(GitError::InvalidMapping(format!(
                            "cannot atomically publish initialized Git index lock at {} without \
                             hard links ({e}) or RENAME_NOREPLACE ({e2})",
                            lock_path.display()
                        )))
                    }
                }
            }
            Err(e) => Err(GitError::io(&lock_path, e)),
        }
    }

    pub(super) fn try_reclaim(
        lock_path: &Path,
        expected_payload: &[u8],
        #[cfg(unix)] dir: dirfd::VerifiedDir,
    ) -> GitResult<Self> {
        let lmeta = match fs::symlink_metadata(lock_path) {
            Ok(m) => m,
            Err(e) => return Err(GitError::io(lock_path, e)),
        };
        if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
            return Err(Self::busy_error(lock_path));
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = match opts.open(lock_path) {
            Ok(f) => f,
            Err(_) => return Err(Self::busy_error(lock_path)),
        };
        let fmeta = file.metadata().map_err(|e| GitError::io(lock_path, e))?;
        if !fmeta.file_type().is_file() {
            return Err(Self::busy_error(lock_path));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (fmeta.dev(), fmeta.ino()) != (lmeta.dev(), lmeta.ino()) {
                return Err(Self::busy_error(lock_path));
            }
        }
        // Refuse if any live process still holds the OS lock on this inode.
        if file.try_lock().is_err() {
            return Err(Self::busy_error(lock_path));
        }
        let mut buf = Vec::with_capacity(expected_payload.len() + 1);
        Read::by_ref(&mut file)
            .take((expected_payload.len() as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| GitError::io(lock_path, e))?;
        if buf != expected_payload {
            return Err(Self::busy_error(lock_path));
        }
        // Confirm the directory entry still refers to the exact inode we locked and verified.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let lmeta2 = fs::symlink_metadata(lock_path).map_err(|e| GitError::io(lock_path, e))?;
            if lmeta2.file_type().is_symlink()
                || (fmeta.dev(), fmeta.ino()) != (lmeta2.dev(), lmeta2.ino())
            {
                return Err(Self::busy_error(lock_path));
            }
        }
        Ok(Self {
            #[cfg(unix)]
            dir,
            lock_path: lock_path.to_path_buf(),
            _file: Some(file),
            committed: false,
        })
    }

    pub(super) fn busy_error(lock_path: &Path) -> GitError {
        GitError::InvalidMapping(format!(
            "refusing to modify Git index while {} exists (another Git operation is in progress)",
            lock_path.display()
        ))
    }

    /// Atomically install the already-built `staged_index_path` into `<git-dir>/index`
    /// while `.git/index.lock` continues to hold our ownership token, then release the lock.
    #[cfg(any(not(unix), test))]
    pub(super) fn commit_index_from_path(
        mut self,
        git_dir: &Path,
        staged_index_path: &Path,
    ) -> GitResult<()> {
        let f = File::open(staged_index_path).map_err(|e| GitError::io(staged_index_path, e))?;
        f.sync_all()
            .map_err(|e| GitError::io(staged_index_path, e))?;
        drop(f);

        let index_path = git_dir.join("index");
        check_dest_file_not_symlink(&index_path)?;
        match fs::rename(staged_index_path, &index_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                let bytes = fs::read(staged_index_path)
                    .map_err(|err| GitError::io(staged_index_path, err))?;
                crate::git::profile::write_atomic_safe(&index_path, &bytes)?;
                let _ = fs::remove_file(staged_index_path);
            }
            Err(e) => return Err(GitError::io(&index_path, e)),
        }
        checkout_sync_dir(git_dir).map_err(|e| GitError::io(git_dir, e))?;
        match fs::remove_file(&self.lock_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::io(&self.lock_path, e)),
        }
        // Retire lock-guard authority immediately once `.git/index.lock` is unlinked so a
        // post-unlink `sync_dir` failure cannot unlink a successor lock acquired by Git.
        self.committed = true;
        self._file.take();
        #[cfg(test)]
        test_hooks::after_index_lock_unlink_before_sync(&self.lock_path)?;
        checkout_sync_dir(git_dir).map_err(|e| GitError::io(git_dir, e))?;
        Ok(())
    }

    #[cfg(unix)]
    pub(super) fn verify_ownership(&self) -> GitResult<()> {
        let owned = self._file.as_ref().expect("active index lock");
        if self.dir.names_file(c"index.lock", owned)? {
            Ok(())
        } else {
            Err(Self::busy_error(&self.lock_path))
        }
    }

    #[cfg(unix)]
    pub(super) fn commit_prepared_index(
        mut self,
        git_dir: &dirfd::VerifiedDir,
        prepared: &PreparedIndex<'_>,
    ) -> GitResult<()> {
        self.verify_ownership()?;
        prepared.verify_inode(&prepared.dir)?;
        prepared
            .dir
            .rename_at(c"index", git_dir, c"index")
            .map_err(|e| GitError::io(git_dir.child_display(c"index"), e))?;
        git_dir.sync()?;
        prepared.verify_inode(git_dir)?;
        self.verify_ownership()?;
        let lock_name = c"index.lock";
        match git_dir.unlink_at(lock_name) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::io(&self.lock_path, e)),
        }
        // Retire lock-guard authority immediately once `.git/index.lock` is unlinked so a
        // post-unlink `sync_dir` failure cannot unlink a successor lock acquired by Git.
        self.committed = true;
        self._file.take();
        #[cfg(test)]
        test_hooks::after_index_lock_unlink_before_sync(&self.lock_path)?;
        git_dir.sync()?;
        Ok(())
    }
}

impl Drop for GitIndexLock {
    fn drop(&mut self) {
        if !self.committed {
            #[cfg(unix)]
            {
                if self.verify_ownership().is_ok() {
                    let _ = self.dir.unlink_at(c"index.lock");
                    let _ = self.dir.sync();
                }
            }
            #[cfg(not(unix))]
            {
                let _ = fs::remove_file(&self.lock_path);
                if let Some(parent) = self.lock_path.parent() {
                    let _ = checkout_sync_dir(parent);
                }
            }
        }
        self._file.take();
    }
}

pub(super) fn git_rev_parse_opt(repo_dir: &Path, rev: &str) -> GitResult<Option<String>> {
    let out = git_command(repo_dir)
        .args(["rev-parse", "--verify", "--quiet", rev])
        .output()
        .map_err(|e| GitError::GitCommand {
            args: vec!["rev-parse".into(), rev.into()],
            status: None,
            stderr: e.to_string(),
        })?;
    if out.status.success() {
        Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ))
    } else {
        Ok(None)
    }
}

pub(super) fn run_git(repo_dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> GitResult<String> {
    let bytes = run_git_bytes(repo_dir, args, envs)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn run_git_bytes(
    repo_dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> GitResult<Vec<u8>> {
    let clean = normalize_dir_for_lstat(repo_dir)?;
    let mut cmd = git_command(&clean);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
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

pub(super) fn run_git_with_stdin(
    repo_dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_bytes: &[u8],
) -> GitResult<String> {
    let bytes = run_git_bytes_with_stdin(repo_dir, args, envs, stdin_bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn run_git_bytes_with_stdin(
    repo_dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_bytes: &[u8],
) -> GitResult<Vec<u8>> {
    let clean = normalize_dir_for_lstat(repo_dir)?;
    let mut cmd = git_command(&clean);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| GitError::GitCommand {
        args: args.iter().map(|s| (*s).to_string()).collect(),
        status: None,
        stderr: e.to_string(),
    })?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let (write_res, stdout_res, stderr_res) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> io::Result<()> {
            if let Some(mut s) = stdin
                && let Err(e) = s.write_all(stdin_bytes)
                && e.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(e);
            }
            Ok(())
        });
        let err_reader = scope.spawn(move || -> io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            stderr.read_to_end(&mut buf)?;
            Ok(buf)
        });
        let mut out_buf = Vec::new();
        let stdout_res = stdout.read_to_end(&mut out_buf).map(|_| out_buf);
        let write_res = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("git stdin writer panicked")));
        let stderr_res = err_reader
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("git stderr reader panicked")));
        (write_res, stdout_res, stderr_res)
    });

    let status = child.wait().map_err(|e| GitError::GitCommand {
        args: args.iter().map(|s| (*s).to_string()).collect(),
        status: None,
        stderr: e.to_string(),
    })?;
    let stderr_bytes = stderr_res.unwrap_or_default();
    if let Err(e) = write_res {
        return Err(GitError::GitCommand {
            args: args.iter().map(|s| (*s).to_string()).collect(),
            status: status.code(),
            stderr: e.to_string(),
        });
    }
    let stdout_bytes = stdout_res.map_err(|e| GitError::GitCommand {
        args: args.iter().map(|s| (*s).to_string()).collect(),
        status: status.code(),
        stderr: e.to_string(),
    })?;
    if !status.success() {
        return Err(GitError::GitCommand {
            args: args.iter().map(|s| (*s).to_string()).collect(),
            status: status.code(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        });
    }
    Ok(stdout_bytes)
}
