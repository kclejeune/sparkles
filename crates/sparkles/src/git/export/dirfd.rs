//! Unix `openat`/`*at` directory-descriptor primitives for symlink-safe worktree operations.

use super::*;
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

pub(super) const MAX_SYMLINK_TARGET_BYTES: usize = 64 * 1024;

/// Verified directory file descriptor pinned via `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
/// All descendant traversals and leaf mutations execute relative to this descriptor so a
/// concurrent parent-directory symlink swap cannot escape the verified worktree.
pub(super) struct VerifiedDir {
    fd: OwnedFd,
    pub(super) display_path: PathBuf,
}

impl VerifiedDir {
    pub(super) fn open_root(path: &Path) -> GitResult<Self> {
        let cpath =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| GitError::UnsafePath {
                path: path.display().to_string(),
                reason: "directory path contains NUL".into(),
            })?;
        // SAFETY: `cpath` is a valid NUL-terminated path passed to `open`.
        let raw = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(GitError::UnsafePath {
                    path: path.display().to_string(),
                    reason: "directory root must not be a symlink".into(),
                });
            }
            return Err(GitError::io(path, err));
        }
        // SAFETY: `raw` is a newly opened valid file descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Self {
            fd,
            display_path: path.to_path_buf(),
        })
    }

    pub(super) fn try_clone(&self) -> GitResult<Self> {
        let fd = self
            .fd
            .try_clone()
            .map_err(|e| GitError::io(&self.display_path, e))?;
        Ok(Self {
            fd,
            display_path: self.display_path.clone(),
        })
    }

    pub(super) fn dev_ino(&self) -> GitResult<(u64, u64)> {
        // SAFETY: `libc::stat` is a plain C struct for which all-zero bytes are valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `self.fd` is a valid open directory fd and `st` is valid writable memory.
        let rc = unsafe { libc::fstat(self.fd.as_raw_fd(), &mut st) };
        if rc != 0 {
            return Err(GitError::io(&self.display_path, io::Error::last_os_error()));
        }
        #[allow(clippy::unnecessary_cast)]
        Ok((st.st_dev as u64, st.st_ino as u64))
    }

    pub(super) fn dev(&self) -> GitResult<u64> {
        Ok(self.dev_ino()?.0)
    }

    pub(super) fn same_dir(&self, other: &Self) -> GitResult<bool> {
        Ok(self.dev_ino()? == other.dev_ino()?)
    }

    pub(super) fn open_git_dir(
        root_dir: &VerifiedDir,
        clean_repo: &Path,
        git_dir: &Path,
    ) -> GitResult<Self> {
        if let Ok(rel) = git_dir.strip_prefix(clean_repo) {
            let mut segments = Vec::new();
            let mut all_normal = true;
            for comp in rel.components() {
                match comp {
                    std::path::Component::Normal(s) => match s.to_str() {
                        Some(seg) => segments.push(seg),
                        None => {
                            all_normal = false;
                            break;
                        }
                    },
                    std::path::Component::CurDir => {}
                    _ => {
                        all_normal = false;
                        break;
                    }
                }
            }
            if all_normal && !segments.is_empty() {
                let label = git_dir.display().to_string();
                return root_dir
                    .open_subpath_dir(&segments, false, &label)?
                    .ok_or_else(|| {
                        GitError::io(
                            git_dir,
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "git directory not found inside repository",
                            ),
                        )
                    });
            }
        }
        verify_existing_dir_no_symlink(git_dir, &git_dir.display().to_string())?;
        Self::open_root(git_dir)
    }

    pub(super) fn open_subpath_dir(
        &self,
        segments: &[&str],
        create: bool,
        label: &str,
    ) -> GitResult<Option<Self>> {
        let mut cur = self.try_clone()?;
        for &seg in segments {
            let Some(next) = cur.open_child_dir(seg, create, label)? else {
                return Ok(None);
            };
            cur = next;
        }
        Ok(Some(cur))
    }

    pub(super) fn create_private_dir(&self, name: &CStr) -> GitResult<Self> {
        // SAFETY: name is a single generated component and the parent fd is live.
        if unsafe { libc::mkdirat(self.raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(GitError::io(
                self.child_display(name),
                io::Error::last_os_error(),
            ));
        }
        self.open_slot_dir(name)?
            .ok_or_else(|| GitError::io(self.child_display(name), io::ErrorKind::NotFound.into()))
    }

    pub(super) fn open_slot_dir(&self, name: &CStr) -> GitResult<Option<Self>> {
        let name = name.to_str().expect("generated ASCII directory name");
        self.open_child_dir(name, false, name)
    }

    pub(super) fn remove_private_dir(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: both arguments are live, and AT_REMOVEDIR only removes an empty directory.
        if unsafe { libc::unlinkat(self.raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn create_exclusive(&self, name: &CStr) -> GitResult<File> {
        // SAFETY: the fd and name are live. O_EXCL creates a new directory entry.
        let raw = unsafe {
            libc::openat(
                self.raw_fd(),
                name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(GitError::io(
                self.child_display(name),
                io::Error::last_os_error(),
            ));
        }
        // SAFETY: openat returned a newly owned descriptor.
        Ok(unsafe { File::from_raw_fd(raw) })
    }

    pub(super) fn has_leaf(&self, name: &CStr) -> GitResult<bool> {
        match self.lstat_at(name) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(GitError::io(self.child_display(name), e)),
        }
    }

    pub(super) fn open_receipt(&self, name: &CStr) -> GitResult<Option<File>> {
        if !self.has_leaf(name)? {
            return Ok(None);
        }
        self.open_regular_file_at(name, "move-out receipt")
            .map(|(file, _)| Some(file))
    }

    pub(super) fn names_file(&self, name: &CStr, file: &File) -> GitResult<bool> {
        let path = self.child_display(name);
        let meta = file.metadata().map_err(|e| GitError::io(&path, e))?;
        let st = self.lstat_at(name).map_err(|e| GitError::io(&path, e))?;
        #[allow(clippy::unnecessary_cast)]
        Ok((meta.dev(), meta.ino()) == (st.st_dev as u64, st.st_ino as u64))
    }

    pub(super) fn same_regular_leaf(
        &self,
        name: &CStr,
        other: &Self,
        other_name: &CStr,
    ) -> GitResult<bool> {
        let left = match self.lstat_at(name) {
            Ok(st) => st,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(GitError::io(self.child_display(name), e)),
        };
        let right = other
            .lstat_at(other_name)
            .map_err(|e| GitError::io(other.child_display(other_name), e))?;
        Ok(left.st_mode & libc::S_IFMT == libc::S_IFREG
            && (left.st_dev, left.st_ino) == (right.st_dev, right.st_ino))
    }

    pub(super) fn raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }

    pub(super) fn sync_io(&self) -> io::Result<()> {
        // SAFETY: `self.fd` is a valid open directory descriptor.
        let rc = unsafe { libc::fsync(self.fd.as_raw_fd()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn sync(&self) -> GitResult<()> {
        #[cfg(test)]
        test_hooks::before_directory_sync(&self.display_path)
            .map_err(|e| GitError::io(&self.display_path, e))?;
        self.sync_io()
            .map_err(|e| GitError::io(&self.display_path, e))
    }

    fn open_child_dir(
        &self,
        segment: &str,
        create: bool,
        rel_for_err: &str,
    ) -> GitResult<Option<Self>> {
        let cname = CString::new(segment.as_bytes()).map_err(|_| GitError::UnsafePath {
            path: rel_for_err.to_string(),
            reason: "path segment contains NUL".into(),
        })?;
        let open_once = || {
            // SAFETY: `self.fd` is a valid directory fd and `cname` is a NUL-terminated segment.
            unsafe {
                libc::openat(
                    self.fd.as_raw_fd(),
                    cname.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            }
        };
        let mut raw = open_once();
        if raw < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ELOOP) => {
                    return Err(GitError::UnsafePath {
                        path: rel_for_err.to_string(),
                        reason: format!("symlink component {segment:?} is not allowed"),
                    });
                }
                Some(libc::ENOTDIR) => {
                    return Err(GitError::UnsafePath {
                        path: rel_for_err.to_string(),
                        reason: format!("ancestor component {segment:?} is not a directory"),
                    });
                }
                Some(libc::ENOENT) => {
                    if !create {
                        return Ok(None);
                    }
                    // SAFETY: `self.fd` is a valid directory fd and `cname` is NUL-terminated.
                    let mrc = unsafe { libc::mkdirat(self.fd.as_raw_fd(), cname.as_ptr(), 0o777) };
                    if mrc == 0 {
                        self.sync()?;
                    } else {
                        let merr = io::Error::last_os_error();
                        if merr.kind() != io::ErrorKind::AlreadyExists {
                            return Err(GitError::io(self.display_path.join(segment), merr));
                        }
                    }
                    raw = open_once();
                    if raw < 0 {
                        let err2 = io::Error::last_os_error();
                        return match err2.raw_os_error() {
                            Some(libc::ELOOP) => Err(GitError::UnsafePath {
                                path: rel_for_err.to_string(),
                                reason: format!("symlink component {segment:?} is not allowed"),
                            }),
                            Some(libc::ENOTDIR) => Err(GitError::UnsafePath {
                                path: rel_for_err.to_string(),
                                reason: format!(
                                    "ancestor component {segment:?} is not a directory"
                                ),
                            }),
                            _ => Err(GitError::io(self.display_path.join(segment), err2)),
                        };
                    }
                }
                _ => return Err(GitError::io(self.display_path.join(segment), err)),
            }
        }
        // SAFETY: `raw` is a newly opened valid directory fd.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Some(Self {
            fd,
            display_path: self.display_path.join(segment),
        }))
    }

    pub(super) fn open_parent_for_rel(
        &self,
        rel: &str,
        create: bool,
    ) -> GitResult<Option<(Self, CString)>> {
        validate_relative_path(rel)?;
        let segments: Vec<&str> = rel.split('/').collect();
        let (leaf, ancestors) = segments.split_last().ok_or_else(|| GitError::UnsafePath {
            path: rel.to_string(),
            reason: "relative path must not be empty".into(),
        })?;
        let leaf_c = CString::new(leaf.as_bytes()).map_err(|_| GitError::UnsafePath {
            path: rel.to_string(),
            reason: "file name contains NUL".into(),
        })?;
        let mut cur = self.try_clone()?;
        for &seg in ancestors {
            let Some(next) = cur.open_child_dir(seg, create, rel)? else {
                return Ok(None);
            };
            cur = next;
        }
        Ok(Some((cur, leaf_c)))
    }

    pub(super) fn lstat_at(&self, name: &CStr) -> io::Result<libc::stat> {
        // SAFETY: `libc::stat` is a plain C struct for which all-zero bytes are valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `self.fd` is a valid directory fd, `name` is NUL-terminated, `st` is writable.
        let rc = unsafe {
            libc::fstatat(
                self.fd.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 {
            Ok(st)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn open_regular_file_at(&self, name: &CStr, label: &str) -> GitResult<(File, u64)> {
        // SAFETY: `self.fd` is a valid directory fd and `name` is NUL-terminated.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(GitError::UnsafePath {
                    path: label.to_string(),
                    reason: "symlink is not allowed".into(),
                });
            }
            return Err(GitError::io(self.child_display(name), err));
        }
        // SAFETY: `raw` is a newly opened valid file descriptor.
        let file = unsafe { File::from_raw_fd(raw) };
        let meta = file
            .metadata()
            .map_err(|e| GitError::io(self.child_display(name), e))?;
        if !meta.file_type().is_file() {
            return Err(GitError::UnsafePath {
                path: label.to_string(),
                reason: "path must be a regular file".into(),
            });
        }
        Ok((file, meta.len()))
    }

    pub(super) fn readlink_at(&self, name: &CStr) -> io::Result<Option<Vec<u8>>> {
        let mut cap = 256usize;
        loop {
            let mut buf = vec![0u8; cap];
            // SAFETY: `self.fd` is a valid directory fd, `name` is NUL-terminated, and
            // `buf` has length `cap`.
            let n = unsafe {
                libc::readlinkat(
                    self.fd.as_raw_fd(),
                    name.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(Some(buf));
            }
            if cap > MAX_SYMLINK_TARGET_BYTES {
                return Ok(None);
            }
            cap = (cap * 2).min(MAX_SYMLINK_TARGET_BYTES + 1);
        }
    }

    pub(super) fn create_staged_file(
        &self,
        prefix: &str,
        target_mode: &str,
        blob_reader: &mut dyn Read,
    ) -> GitResult<StagedAtFile> {
        let name_str = format!("{prefix}{}", Uuid::new_v4());
        let cname = CString::new(name_str.as_bytes()).map_err(|_| GitError::UnsafePath {
            path: name_str.clone(),
            reason: "staging name contains NUL".into(),
        })?;
        // SAFETY: `self.fd` is a valid directory fd and `cname` is NUL-terminated.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o666 as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(GitError::io(
                self.display_path.join(&name_str),
                io::Error::last_os_error(),
            ));
        }
        // SAFETY: `raw` is a newly created valid file descriptor.
        let mut file = unsafe { File::from_raw_fd(raw) };
        let staged_dir = self.try_clone()?;
        let mut handle = StagedAtFile {
            dir: staged_dir,
            name: cname,
            expected: ExpectedFileContent {
                mode: target_mode.to_string(),
                len: 0,
                sha256: String::new(),
            },
            auto_unlink: true,
        };
        let mut hasher = Sha256Stream::new();
        let mut written = 0u64;
        {
            let mut bw = BufWriter::with_capacity(64 * 1024, &mut file);
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = blob_reader
                    .read(&mut buf)
                    .map_err(|e| GitError::io(&self.display_path, e))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                written = written.saturating_add(n as u64);
                bw.write_all(&buf[..n])
                    .map_err(|e| GitError::io(&self.display_path, e))?;
            }
            bw.flush()
                .map_err(|e| GitError::io(&self.display_path, e))?;
        }
        if target_mode == "100755" {
            file.set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(|e| GitError::io(self.display_path.join(&name_str), e))?;
        }
        file.sync_all()
            .map_err(|e| GitError::io(self.display_path.join(&name_str), e))?;
        handle.expected.len = written;
        handle.expected.sha256 = hasher.finalize_hex();
        drop(file);
        Ok(handle)
    }

    pub(super) fn link_at(
        &self,
        old_name: &CStr,
        new_dir: &VerifiedDir,
        new_name: &CStr,
    ) -> io::Result<()> {
        // SAFETY: Both directory fds are valid and both names are NUL-terminated.
        let rc = unsafe {
            libc::linkat(
                self.fd.as_raw_fd(),
                old_name.as_ptr(),
                new_dir.fd.as_raw_fd(),
                new_name.as_ptr(),
                0,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn rename_at(
        &self,
        old_name: &CStr,
        new_dir: &VerifiedDir,
        new_name: &CStr,
    ) -> io::Result<()> {
        // SAFETY: Both directory fds are valid and both names are NUL-terminated.
        let rc = unsafe {
            libc::renameat(
                self.fd.as_raw_fd(),
                old_name.as_ptr(),
                new_dir.fd.as_raw_fd(),
                new_name.as_ptr(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn rename_noreplace_at(
        &self,
        old_name: &CStr,
        new_dir: &VerifiedDir,
        new_name: &CStr,
    ) -> io::Result<()> {
        #[cfg(test)]
        if test_hooks::disable_moveout_rename() {
            return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        }
        #[cfg(all(test, target_os = "linux"))]
        if test_hooks::crosses_simulated_mount(&self.display_path, &new_dir.display_path) {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: Both directory fds are valid and both names are NUL-terminated.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    self.fd.as_raw_fd(),
                    old_name.as_ptr(),
                    new_dir.fd.as_raw_fd(),
                    new_name.as_ptr(),
                    libc::RENAME_NOREPLACE as libc::c_uint,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: Both directory fds are valid and both names are NUL-terminated.
            let rc = unsafe {
                libc::renameatx_np(
                    self.fd.as_raw_fd(),
                    old_name.as_ptr(),
                    new_dir.fd.as_raw_fd(),
                    new_name.as_ptr(),
                    libc::RENAME_EXCL,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (old_name, new_dir, new_name);
            Err(io::Error::from_raw_os_error(libc::ENOSYS))
        }
    }

    pub(super) fn unlink_at(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: `self.fd` is a valid directory fd and `name` is NUL-terminated.
        let rc = unsafe { libc::unlinkat(self.fd.as_raw_fd(), name.as_ptr(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn child_display(&self, name: &CStr) -> PathBuf {
        self.display_path
            .join(std::ffi::OsStr::from_bytes(name.to_bytes()))
    }
}

pub(super) struct StagedAtFile {
    pub(super) dir: VerifiedDir,
    pub(super) name: CString,
    pub(super) expected: ExpectedFileContent,
    auto_unlink: bool,
}

impl StagedAtFile {
    pub(super) fn disarm(&mut self) {
        self.auto_unlink = false;
    }
}

impl Drop for StagedAtFile {
    fn drop(&mut self) {
        if self.auto_unlink {
            let _ = self.dir.unlink_at(&self.name);
        }
    }
}
