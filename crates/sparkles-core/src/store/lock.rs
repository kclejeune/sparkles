use std::fs::File;
use std::io::Read;
use std::ops::Deref;
use std::path::Path;

/// The logical owner of an already acquired exclusive file lock.
///
/// Closing only our descriptor does not release a Unix flock while an unrelated
/// forked child retains the same open file description before exec. Unlock that
/// description explicitly when ownership ends, before File closes the descriptor.
/// Copies made with `try_clone` are descriptors, not additional logical owners.
///
/// A forked child shares the open file description and so the lock itself. Only the
/// process that acquired the lock unlocks it, so a child that drops an inherited
/// guard, such as a Python worker started with `fork`, leaves the parent's lock held.
///
/// Every exclusive lock in a database or data directory uses this guard: the store's
/// `sparkles.lock`, the offline restore's hold on that file and the catalog's
/// `catalog.lock`. The file is opened with `O_CLOEXEC`, as the standard library opens
/// every file, so a child that execs does not inherit it at all.
#[derive(Debug)]
pub struct ProcessLock {
    file: File,
    owner: u32,
}

impl ProcessLock {
    /// Report contention on a freshly opened database lock. Windows denies reads
    /// through a second handle while the exclusive byte-range lock is held.
    #[doc(hidden)]
    pub fn contention_error(root: &Path, file: File) -> crate::Error {
        // A decimal u32 and its newline fit in 11 bytes. Reject longer records.
        let mut holder = String::new();
        let pid = match file.take(12).read_to_string(&mut holder) {
            Ok(..12) => holder.trim().parse().ok(),
            _ => None,
        };
        crate::Error::Locked {
            path: root.to_path_buf(),
            pid,
        }
    }

    /// Take ownership of `file`, which the calling process has just locked exclusively.
    pub fn from_locked_file(file: File) -> Self {
        Self {
            file,
            owner: std::process::id(),
        }
    }
}

impl Deref for ProcessLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        if std::process::id() == self.owner {
            let _ = self.file.unlock();
        }
    }
}
