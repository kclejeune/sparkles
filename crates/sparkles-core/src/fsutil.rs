//! The one durable atomic-write helper and the file and directory syncs it is made of.
//! Every crate that replaces a file durably goes through [`write_atomic`] or
//! [`write_atomic_via`].

// Exercise Windows retirement recovery through Store::open in host tests. The module is
// public for the Win32 helpers that the workspace's other crates call.
#[cfg(any(windows, test))]
#[doc(hidden)]
pub mod windows;

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// Write a file and flush its contents to stable storage.
pub fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Windows directory enumeration can report a stale file length until
/// the last writer closes. Query the name without following links.
#[inline]
pub(crate) fn entry_metadata(entry: &std::fs::DirEntry) -> io::Result<std::fs::Metadata> {
    #[cfg(windows)]
    return entry.path().symlink_metadata();
    #[cfg(not(windows))]
    entry.metadata()
}

/// Flush a regular file after copying it. Windows requires write access
/// for FlushFileBuffers even when all writes went through another handle.
pub(crate) fn sync_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let file = File::options().write(true).open(path)?;
    #[cfg(not(windows))]
    let file = File::open(path)?;
    file.sync_all()
}

/// Flush a directory's entries (created, renamed or removed files) to stable storage.
/// An empty path is the current directory. Directories cannot be opened for syncing on
/// Windows, where this is a no-op.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        #[cfg(test)]
        if FAIL_DIR_SYNC
            .try_with(|path| path.borrow().as_deref() == Some(dir))
            .unwrap_or(false)
        {
            return Err(io::Error::other("injected directory sync failure"));
        }
        File::open(dir)?.sync_all()?;
        #[cfg(test)]
        let _ = DIR_SYNCS.try_with(|s| {
            let names = std::fs::read_dir(dir)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            s.borrow_mut().push((dir.to_path_buf(), names));
        });
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
thread_local! {
    #[cfg(unix)]
    pub(crate) static FAIL_DIR_SYNC: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    /// The directories this thread synced, each with the names it held at the time, for
    /// tests of what a sync made durable. [`take_dir_syncs`] drains it.
    pub static DIR_SYNCS: std::cell::RefCell<Vec<(std::path::PathBuf, Vec<String>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The directory syncs of this thread since the last call, oldest first.
#[cfg(test)]
pub fn take_dir_syncs() -> Vec<(std::path::PathBuf, Vec<String>)> {
    DIR_SYNCS.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

/// Replace `path` durably through the temporary file `tmp`, which must be in the same
/// directory: write and sync `tmp`, rename it over `path`, then sync the directory so
/// that the rename itself survives a power loss. A failed write removes `tmp`.
pub fn write_atomic_via(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_via_then(path, tmp, bytes, || {})
}

pub(crate) fn write_atomic_via_then(
    path: &Path,
    tmp: &Path,
    bytes: &[u8],
    before_sync: impl FnOnce(),
) -> io::Result<()> {
    replace_via(path, tmp, bytes)?;
    before_sync();
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

/// Write and sync a temporary file, then rename it into place in the same
/// directory. Callers must sync the parent to make the replacement durable.
/// Returning an error means the replacement was not published.
pub fn replace_via(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, tmp, |file| file.write_all(bytes))
}

/// Stream a durable replacement without first collecting its contents in memory.
pub fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    replace_with(path, &path.with_extension("tmp"), write)?;
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

/// Stream and sync a replacement before renaming it. The caller syncs the directory.
pub fn replace_with(
    path: &Path,
    tmp: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    for (candidate, kind) in [(tmp, "temporary"), (path, "target")] {
        match std::fs::symlink_metadata(candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "{kind} file {} must not be a symbolic link",
                        candidate.display()
                    ),
                ));
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{kind} file {} is not a regular file", candidate.display()),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match opts.open(tmp) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "temporary file {} must not be a symbolic link",
                    tmp.display()
                ),
            ));
        }
        Err(e) => return Err(e),
    };
    let written = (|| {
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("temporary file {} is not a regular file", tmp.display()),
            ));
        }
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    written
}

/// [`write_atomic_via`] through `path` with the extension `tmp` in place of its own
/// (`CURRENT.tmp`, `dataset.tmp`).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_via(path, &path.with_extension("tmp"), bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_file_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"]);
    }

    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        // a directory cannot be renamed over by a file
        let path = dir.path().join("taken");
        std::fs::create_dir_all(path.join("inner")).unwrap();
        let tmp = dir.path().join("taken.tmp");
        assert!(write_atomic_via(&path, &tmp, b"x").is_err());
        assert!(!tmp.exists());
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_refuses_symlinked_tmp_and_replaces_stale_regular_tmp() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel.txt");
        let sentinel_bytes = b"keep-external-sentinel\n";
        std::fs::write(&sentinel, sentinel_bytes).unwrap();

        let path = dir.path().join("branch.json");
        let tmp = dir.path().join("branch.tmp");
        std::fs::write(&path, b"original").unwrap();
        symlink(&sentinel, &tmp).unwrap();
        assert!(write_atomic(&path, b"updated").is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), sentinel_bytes);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");

        // An ordinary stale regular `.tmp` file inside the directory still recovers cleanly.
        std::fs::remove_file(&tmp).unwrap();
        std::fs::write(&tmp, b"stale-temp").unwrap();
        write_atomic(&path, b"updated").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"updated");
        assert!(!tmp.exists());
    }
}
