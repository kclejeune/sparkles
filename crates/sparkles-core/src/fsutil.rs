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
use std::path::{Path, PathBuf};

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
pub fn sync_file(path: &Path) -> io::Result<()> {
    open_for_sync(path)?.sync_all()
}

/// Open an existing file with the access that flushing it needs, as [`sync_file`] does.
pub(crate) fn open_for_sync(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    return File::options().write(true).open(path);
    #[cfg(not(windows))]
    File::open(path)
}

/// Move the full-text index directory `dir` to the unused name `aside`, while searches may
/// still read its files. Windows refuses to rename a directory that holds an open file,
/// and a mapped file stays open, so there the files move one at a time.
#[cfg(feature = "text")]
pub(crate) fn set_aside_index(dir: &Path, aside: &Path) -> io::Result<()> {
    #[cfg(test)]
    if DENY_INDEX_RENAME.replace(false) {
        return windows::drain_index(dir, aside);
    }
    match std::fs::rename(dir, aside) {
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => windows::drain_index(dir, aside),
        result => result,
    }
}

/// Sync the directory containing a file, including a bare relative name.
pub fn sync_parent(path: &Path) -> io::Result<()> {
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

#[cfg(unix)]
fn directory_path(dir: &Path) -> &Path {
    if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }
}

/// Flush a directory's entries (created, renamed or removed files) to stable storage.
/// An empty path is the current directory. Directories cannot be opened for syncing on
/// Windows, where this is a no-op.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = directory_path(dir);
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
    /// Treat this thread's next [`set_aside_index`] rename as refused, as Windows does
    /// while a search holds a file of the index open.
    #[cfg(feature = "text")]
    pub(crate) static DENY_INDEX_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(unix)]
    pub(crate) static FAIL_DIR_SYNC: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    /// Whether [`replace_together`] fails to lock its directory on this thread.
    #[cfg(unix)]
    static FAIL_DIR_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    sync_parent(path)
}

/// Replace a settings file. Only an error before publication can be
/// reported to a client as a storage refusal.
pub fn write_setting(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_via(path, &path.with_extension("tmp"), bytes)?;
    sync_settings_dir(path.parent().unwrap_or(Path::new(".")))
}

pub(crate) fn sync_settings_dir(dir: &Path) -> io::Result<()> {
    sync_dir(dir).map_err(settings_sync_error)
}

/// A failed sync after publication cannot be reported as a refused write.
pub fn settings_sync_error(error: io::Error) -> io::Error {
    io::Error::other(format!(
        "settings published but directory sync failed: {error}"
    ))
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
    sync_parent(path)
}

/// Stream and sync a replacement before renaming it. The caller syncs the directory.
pub fn replace_with(
    path: &Path,
    tmp: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    replace(path, tmp, |file| {
        write(file)?;
        file.sync_all()
    })
}

/// Atomically replace a rebuildable cache through a sibling temporary file.
/// Neither the file nor its directory is synced. The caller must tolerate
/// losing the cache after a crash.
pub fn replace_cache(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    replace(path, tmp, |file| file.write_all(bytes))
}

fn replace(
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
    let file = match opts.open(tmp) {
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
    publish(path, tmp, file, write)
}

/// Durably replace a file using a temporary name that must be unused.
/// A collision never truncates or removes another writer's temporary file.
pub fn write_atomic_new(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    publish(path, tmp, File::create_new(tmp)?, |file| {
        file.write_all(bytes)?;
        file.sync_all()
    })?;
    sync_parent(path)
}

fn publish(
    path: &Path,
    tmp: &Path,
    mut file: File,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let written = (|| {
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("temporary file {} is not a regular file", tmp.display()),
            ));
        }
        write(&mut file)?;
        drop(file);
        std::fs::rename(tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    written
}

/// A file of [`replace_together`]. Its temporary files are removed when it is dropped.
struct Pending {
    path: PathBuf,
    /// the new contents, until they are renamed to `path`
    new: PathBuf,
    /// what `path` was before, once it has been set aside
    old: PathBuf,
    published: bool,
    keep_old: bool,
}

impl Pending {
    /// Put the new file at `path`, and keep the one that was there at `old`.
    fn publish(&mut self) -> io::Result<()> {
        if replaceable(&self.path)? {
            match std::fs::hard_link(&self.path, &self.old) {
                Ok(()) => {}
                // a file system without hard links leaves the name free for a moment
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    std::fs::rename(&self.path, &self.old)?;
                }
                Err(e) => return Err(e),
            }
        }
        // from here on `path` has to be put back when a later step fails
        self.published = true;
        std::fs::rename(&self.new, &self.path)
    }

    /// Put back what `path` was before [`publish`](Self::publish).
    fn restore(&mut self) -> io::Result<()> {
        if !self.published {
            return Ok(());
        }
        self.published = false;
        match std::fs::rename(&self.old, &self.path) {
            // nothing was set aside, so there was no file
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match std::fs::remove_file(&self.path) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            }
            restored => {
                // the only copy of the earlier file stays when it cannot be put back
                self.keep_old = restored.is_err();
                restored
            }
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.new);
        if !self.keep_old {
            let _ = std::fs::remove_file(&self.old);
        }
    }
}

/// Whether there is a file at `path` to replace. Anything but a regular file is refused.
fn replaceable(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Replace the files `names` of `dir`, which belong together. `write` streams the contents
/// of each, given its position in `names`. Every file is written and synced under a new
/// name of its own before the first one is replaced, and a failure puts back the files that
/// were replaced already, so an error leaves the files of before and no others. A failure to
/// sync `dir` after the renames counts as one. An earlier file that cannot be put back is
/// kept under the name that the error gives.
///
/// On Unix a second call for `dir` waits while the files are replaced, so that the files of
/// two calls are not mixed, and nothing is replaced when `dir` cannot be locked. A crash
/// between two renames can still leave files of different calls.
pub fn replace_together(
    dir: &Path,
    names: &[&str],
    mut write: impl FnMut(usize, &mut File) -> io::Result<()>,
) -> io::Result<()> {
    for name in names {
        replaceable(&dir.join(name))?;
    }
    let id = uuid::Uuid::new_v4().simple();
    let mut files = Vec::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        let new = dir.join(format!(".{name}.{id}.tmp"));
        // Only a file that this call created is removed when the call fails.
        let mut file = File::create_new(&new)?;
        files.push(Pending {
            path: dir.join(name),
            new,
            old: dir.join(format!(".{name}.{id}.old")),
            published: false,
            keep_old: false,
        });
        write(i, &mut file)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    let _one = lock_dir(dir)?;
    // The earlier files are kept until the directory is synced, because a failed sync says
    // that the new ones may not last.
    let published = files
        .iter_mut()
        .try_for_each(Pending::publish)
        .and_then(|()| sync_dir(dir));
    let Err(mut failed) = published else {
        return Ok(());
    };
    for file in files.iter_mut().rev() {
        if let Err(e) = file.restore() {
            failed = io::Error::new(
                failed.kind(),
                format!(
                    "{failed}; the earlier {} is kept as {}, because it could not be put \
                     back: {e}",
                    file.path.display(),
                    file.old.display()
                ),
            );
        }
    }
    // The first error is the one to report, also when this sync fails as well.
    let _ = sync_dir(dir);
    Err(failed)
}

/// Wait for the lock of a directory, which is held until the handle is dropped.
#[cfg(unix)]
fn lock_dir(dir: &Path) -> io::Result<File> {
    let path = directory_path(dir);
    let lock = || {
        #[cfg(test)]
        if FAIL_DIR_LOCK.with(|fail| fail.get()) {
            return Err(io::Error::other("injected directory lock failure"));
        }
        let handle = File::open(path)?;
        loop {
            match handle.lock() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                locked => return locked.map(|()| handle),
            }
        }
    };
    lock().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("the directory {} cannot be locked: {e}", path.display()),
        )
    })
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
    fn a_bare_name_syncs_the_current_directory_after_rename() {
        // Avoid changing the process-wide working directory in a parallel test.
        let file = tempfile::NamedTempFile::new_in(".")
            .unwrap()
            .into_temp_path();
        let path = Path::new(file.file_name().unwrap());
        assert_eq!(path.parent(), Some(Path::new("")));
        sync_dir(Path::new("")).unwrap();
        take_dir_syncs();
        write_atomic(path, b"published").unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"published");
        let syncs = take_dir_syncs();
        #[cfg(unix)]
        {
            assert_eq!(syncs.len(), 1);
            assert_eq!(syncs[0].0, Path::new("."));
            assert!(syncs[0].1.contains(&path.to_string_lossy().into_owned()));
            assert!(!path.with_extension("tmp").exists());
        }
        #[cfg(not(unix))]
        assert!(syncs.is_empty());
    }

    #[test]
    fn exclusive_publication_preserves_a_competing_temp_and_cache_skips_sync() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let tmp = dir.path().join("state.tmp");
        replace_cache(&path, &tmp, b"old").unwrap();
        assert!(take_dir_syncs().is_empty());
        std::fs::write(&tmp, b"other").unwrap();
        assert_eq!(
            write_atomic_new(&path, &tmp, b"new").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&tmp).unwrap(), b"other");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        std::fs::remove_file(&tmp).unwrap();
        write_atomic_new(&path, &tmp, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(!tmp.exists());
    }

    #[cfg(unix)]
    #[test]
    fn settings_sync_failure_follows_publication() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        FAIL_DIR_SYNC.set(Some(dir.path().to_owned()));
        let error = write_setting(&path, b"{}").unwrap_err();
        FAIL_DIR_SYNC.set(None);
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("settings published"));
        assert_eq!(std::fs::read(path).unwrap(), b"{}");
    }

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

    /// The files of `dir` with their contents, sorted by name.
    fn contents(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .map(|path| {
                let name = path.file_name().unwrap().to_str().unwrap().to_string();
                (name, std::fs::read_to_string(&path).unwrap())
            })
            .collect();
        files.sort();
        files
    }

    fn pairs(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    }

    #[test]
    fn files_are_replaced_together_and_others_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        // names that a fixed temporary file would take
        std::fs::write(dir.path().join("a.tmp"), "mine").unwrap();
        std::fs::write(dir.path().join("b.tmp"), "mine").unwrap();
        for text in ["one", "two"] {
            replace_together(dir.path(), &["a.x", "b.x"], |i, file| {
                write!(file, "{text} {i}")
            })
            .unwrap();
            assert_eq!(
                contents(dir.path()),
                pairs(&[
                    ("a.tmp", "mine"),
                    ("a.x", format!("{text} 0").as_str()),
                    ("b.tmp", "mine"),
                    ("b.x", format!("{text} 1").as_str()),
                ])
            );
        }
    }

    #[test]
    fn a_failure_leaves_the_files_of_before() {
        let dir = tempfile::tempdir().unwrap();
        let replace = |fail: &dyn Fn(usize) -> io::Result<()>| {
            replace_together(dir.path(), &["a.x", "b.x"], |i, file| {
                write!(file, "new {i}")?;
                fail(i)
            })
        };
        let second_fails = |i| match i {
            0 => Ok(()),
            _ => Err(io::Error::other("the second table fails")),
        };
        // without files of before there are none afterwards
        assert!(replace(&second_fails).is_err());
        assert!(contents(dir.path()).is_empty());
        // a directory takes the second name after it was checked, so its rename fails
        // when the first file is in place already
        let taken = dir.path().join("b.x");
        let name_is_taken = |i| match i {
            0 => Ok(()),
            _ => std::fs::create_dir(&taken),
        };
        assert!(replace(&name_is_taken).is_err());
        assert!(contents(dir.path()).is_empty());
        std::fs::remove_dir(&taken).unwrap();

        let before = pairs(&[("a.x", "old 0"), ("b.x", "old 1")]);
        for (name, text) in &before {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        assert!(replace(&second_fails).is_err());
        assert_eq!(contents(dir.path()), before);
        std::fs::remove_file(&taken).unwrap();
        assert!(replace(&name_is_taken).is_err());
        assert_eq!(contents(dir.path()), before[..1]);
        // a name that is not a file is refused before anything is written
        assert!(replace(&|_| panic!("nothing is written")).is_err());
        assert_eq!(contents(dir.path()), before[..1]);
        std::fs::remove_dir(&taken).unwrap();
        replace(&|_| Ok(())).unwrap();
        assert_eq!(
            contents(dir.path()),
            pairs(&[("a.x", "new 0"), ("b.x", "new 1")])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_directory_sync_or_lock_leaves_the_files_of_before() {
        let dir = tempfile::tempdir().unwrap();
        let replace = || {
            replace_together(dir.path(), &["a.x", "b.x"], |i, file| {
                write!(file, "new {i}")
            })
        };
        let sync_fails = |fail: bool| {
            let path = fail.then(|| dir.path().to_owned());
            FAIL_DIR_SYNC.with(|f| f.replace(path));
        };
        let lock_fails = |fail: bool| FAIL_DIR_LOCK.with(|f| f.set(fail));
        // no file of before, one of them, and both
        let before = pairs(&[("a.x", "old 0"), ("b.x", "old 1")]);
        for kept in 0..=before.len() {
            for (name, text) in &before[..kept] {
                std::fs::write(dir.path().join(name), text).unwrap();
            }
            sync_fails(true);
            let failed = replace().unwrap_err();
            sync_fails(false);
            assert!(failed.to_string().contains("directory sync"), "{failed}");
            assert_eq!(contents(dir.path()), before[..kept]);
            lock_fails(true);
            let failed = replace().unwrap_err();
            lock_fails(false);
            assert!(failed.to_string().contains("cannot be locked"), "{failed}");
            assert_eq!(contents(dir.path()), before[..kept]);
        }
        replace().unwrap();
        assert_eq!(
            contents(dir.path()),
            pairs(&[("a.x", "new 0"), ("b.x", "new 1")])
        );
    }

    #[test]
    fn files_of_two_calls_are_not_mixed() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for call in 0..4 {
                let dir = dir.path();
                scope.spawn(move || {
                    for round in 0..20 {
                        replace_together(dir, &["a.x", "b.x"], |_, file| {
                            write!(file, "{call} {round}")
                        })
                        .unwrap();
                    }
                });
            }
        });
        let files = contents(dir.path());
        assert_eq!(files.len(), 2, "{files:?}");
        #[cfg(unix)]
        assert_eq!(files[0].1, files[1].1);
    }

    #[test]
    fn sync_file_flushes_an_existing_file_and_creates_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copied");
        assert_eq!(
            sync_file(&path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!path.exists());
        std::fs::write(&path, b"bytes").unwrap();
        sync_file(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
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
