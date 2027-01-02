//! Native-filesystem marker CAS simulation. Never used for injected object stores.
use super::{repository, slots};
use crate::{BackupError, Code, Ctl, LockObject, RepoType, Repository, Result, layout, lock};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The canonical root of a native filesystem repository. On Unix it holds the directory
/// open, which pins its identity and syncs its entries. `File::open` refuses a directory on
/// Windows and such a handle could not be flushed there, so other platforms hold none and
/// identify the root by its canonical path alone.
#[derive(Clone)]
pub(crate) struct NativeRoot {
    path: PathBuf,
    directory: Option<std::sync::Arc<File>>,
}
impl NativeRoot {
    pub(crate) fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::fs::canonicalize(path)?;
        #[cfg(unix)]
        {
            let directory = Some(std::sync::Arc::new(File::open(&path)?));
            Ok(Self { path, directory })
        }
        #[cfg(not(unix))]
        Self::without_handle(path)
    }
    /// The root at the canonical `path` on a platform that cannot open a directory. Tests
    /// build it on every platform.
    #[cfg(any(not(unix), test))]
    pub(crate) fn without_handle(path: PathBuf) -> io::Result<Self> {
        if !std::fs::metadata(&path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            path,
            directory: None,
        })
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    /// Whether the path still names the opened directory. Without a handle there is no
    /// identity to compare.
    pub(crate) fn is_unchanged(&self) -> io::Result<bool> {
        match &self.directory {
            Some(directory) => still_names(&self.path, directory),
            None => Ok(true),
        }
    }
}

/// Whether `path` still names the opened `file`, by device and inode. Only Unix compares
/// them, and other platforms always agree.
fn still_names(path: &Path, file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let original = file.metadata()?;
        let current = std::fs::symlink_metadata(path)?;
        Ok(original.dev() == current.dev() && original.ino() == current.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (path, file);
        Ok(true)
    }
}

#[derive(Clone)]
pub(super) struct Guard {
    root: NativeRoot,
    configured: PathBuf,
    // Keep the exclusive lock for the lifetime of every clone.
    file: std::sync::Arc<File>,
}
impl Guard {
    pub async fn acquire(repo: &Repository, ctl: &Ctl) -> Result<Option<Self>> {
        if repo.config.kind != RepoType::Fs || repo.env.store.is_some() {
            return Ok(None);
        }
        let root = repo
            .native_root
            .as_ref()
            .ok_or_else(|| slots::config("native filesystem root identity missing"))?;
        if std::fs::canonicalize(
            repo.config
                .path
                .as_ref()
                .ok_or_else(|| slots::config("filesystem repository path missing"))?,
        )? != root.path()
        {
            return Err(slots::config(
                "configured filesystem repository root changed",
            ));
        }
        let root = root.clone();
        let configured = PathBuf::from(repo.config.path.as_ref().expect("validated native path"));
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(root.path().join("sparkles-key-management.lock"))?;
        if !file.metadata()?.is_file() {
            return Err(slots::config("key management lock is not a regular file"));
        }
        let start = Instant::now();
        loop {
            ctl.check()?;
            match file.try_lock() {
                Ok(()) => {
                    let guard = Self {
                        root,
                        configured,
                        file: std::sync::Arc::new(file),
                    };
                    guard.check_identity()?;
                    return Ok(Some(guard));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    if start.elapsed() >= repo.env.lock_wait {
                        return Err(BackupError::new(
                            Code::RepositoryLocked,
                            "filesystem key management is locked",
                        ));
                    }
                    lock::sleep_cancellable(Duration::from_millis(25), ctl).await?;
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
    fn check_identity(&self) -> Result<()> {
        if std::fs::canonicalize(&self.configured)? != self.root.path() {
            return Err(slots::config(
                "configured filesystem repository root changed",
            ));
        }
        let lock = self.root.path().join("sparkles-key-management.lock");
        if !self.root.is_unchanged()? || !still_names(&lock, &self.file)? {
            return Err(slots::config(
                "filesystem key management root or lock changed",
            ));
        }
        Ok(())
    }
    pub async fn verify_lease(
        &self,
        repo: &Repository,
        lease: &lock::LockGuard,
        expected: &LockObject,
    ) -> Result<()> {
        self.check_identity()?;
        let key = layout::lock_key(
            lease
                .id()
                .ok_or_else(|| slots::config("exclusive key lease is missing"))?,
        );
        let objects = lock::list_locks(repo.store.as_ref()).await?;
        let own = objects
            .iter()
            .find(|object| object.location == key)
            .ok_or_else(|| slots::config("exclusive key lease was lost"))?;
        let now = chrono::Utc::now();
        if lock::is_stale(own.last_modified, now)
            || objects
                .iter()
                .any(|object| object.location != key && !lock::is_stale(object.last_modified, now))
        {
            return Err(slots::config(
                "exclusive key lease expired or conflicts with another lease",
            ));
        }
        let bytes =
            repository::read_bounded(&repo.store, &key, slots::MAX_SLOT_BYTES as u64).await?;
        let actual: LockObject = serde_json::from_slice(&bytes)
            .map_err(|_| slots::config("invalid exclusive key lease"))?;
        if &actual != expected {
            return Err(slots::config("exclusive key lease ownership changed"));
        }
        Ok(())
    }
    pub async fn prepare(&self, next: &layout::Marker, ctl: &Ctl) -> Result<Prepared> {
        let guard = self.clone();
        let bytes = next.to_bytes();
        wait(
            tokio::task::spawn_blocking(move || guard.prepare_blocking(&bytes)),
            ctl,
        )
        .await
    }
    fn prepare_blocking(self, bytes: &[u8]) -> Result<Prepared> {
        self.check_identity()?;
        let staging = self
            .root
            .path()
            .join(format!(".sparkles-marker-{}.tmp", uuid::Uuid::new_v4()));
        let prepared = Prepared {
            guard: self,
            path: staging,
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&prepared.path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(test)]
        let pause = pauses().lock().unwrap().remove(prepared.guard.root.path());
        #[cfg(test)]
        if let Some(pause) = pause {
            let _ = pause.entered.send(());
            pause
                .release
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| slots::config("native preparation test barrier timed out"))?;
        }
        Ok(prepared)
    }
}

pub(super) struct Prepared {
    guard: Guard,
    path: PathBuf,
}
impl Prepared {
    pub async fn publish(self, ctl: &Ctl, lease: std::sync::Arc<lock::LockGuard>) -> Result<()> {
        self.guard.check_identity()?;
        ctl.check()?;
        std::fs::rename(
            &self.path,
            self.guard.root.path().join(layout::marker_key().as_ref()),
        )?;
        let result: Result<()> = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            sync_directory(&self.guard.root)?;
            // Retain the entire Prepared capability until sync completes.
            drop(self);
            Ok(())
        })
        .await
        .map_err(|_| BackupError::new(Code::Internal, "native directory sync worker failed"))?;
        // After rename, keep the object lease and heartbeat until sync finishes.
        // Report cancellation afterwards, retaining the recovery intent.
        result?;
        ctl.check()
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
/// Make the published entries of `root` durable. A platform without directory handles has
/// nothing to flush, as in `sparkles_core::fsutil::sync_dir`.
pub(crate) fn sync_directory(root: &NativeRoot) -> Result<()> {
    #[cfg(test)]
    let pause = sync_pauses().lock().unwrap().remove(root.path());
    #[cfg(test)]
    if let Some(pause) = pause {
        let _ = pause.entered.send(());
        pause
            .release
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| slots::config("native sync test barrier timed out"))?;
        if pause.fail {
            return Err(slots::config("native directory sync test failure"));
        }
    }
    if let Some(directory) = &root.directory {
        directory.sync_all()?;
    }
    Ok(())
}
async fn wait<T>(mut task: tokio::task::JoinHandle<Result<T>>, ctl: &Ctl) -> Result<T> {
    loop {
        ctl.check()?;
        tokio::select! {
            result=&mut task => return result.map_err(|_| BackupError::new(Code::Internal,"native marker worker failed"))?,
            _=tokio::time::sleep(Duration::from_millis(25)) => {},
        }
    }
}

#[cfg(test)]
struct Pause {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
    fail: bool,
}
#[cfg(test)]
fn pauses() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Pause>> {
    static PAUSES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, Pause>>,
    > = std::sync::OnceLock::new();
    PAUSES.get_or_init(Default::default)
}
#[cfg(all(test, unix))]
pub(super) fn pause(
    root: &std::path::Path,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, continuing) = std::sync::mpsc::channel();
    pauses().lock().unwrap().insert(
        // The backend pins a canonical root, including Darwin's /private aliases.
        std::fs::canonicalize(root).expect("canonical native test root"),
        Pause {
            entered,
            release: continuing,
            fail: false,
        },
    );
    (waiting, release)
}
#[cfg(test)]
fn sync_pauses() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Pause>> {
    static PAUSES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, Pause>>,
    > = std::sync::OnceLock::new();
    PAUSES.get_or_init(Default::default)
}
#[cfg(all(test, unix))]
pub(crate) fn pause_sync(
    root: &std::path::Path,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    pause_sync_inner(root, false)
}
#[cfg(all(test, unix))]
pub(crate) fn pause_sync_failure(
    root: &std::path::Path,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    pause_sync_inner(root, true)
}
#[cfg(all(test, unix))]
fn pause_sync_inner(
    root: &std::path::Path,
    fail: bool,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, continuing) = std::sync::mpsc::channel();
    sync_pauses().lock().unwrap().insert(
        // The backend pins a canonical root, including Darwin's /private aliases.
        std::fs::canonicalize(root).expect("canonical native test root"),
        Pause {
            entered,
            release: continuing,
            fail,
        },
    );
    (waiting, release)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_opens_checks_and_syncs_with_or_without_a_directory_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(tmp.path()).unwrap();
        let opened = NativeRoot::open(tmp.path()).unwrap();
        assert_eq!(opened.directory.is_some(), cfg!(unix));
        let bare = NativeRoot::without_handle(canonical.clone()).unwrap();
        assert!(bare.directory.is_none());
        for root in [opened, bare] {
            assert_eq!(root.path(), canonical);
            assert!(root.is_unchanged().unwrap());
            sync_directory(&root).unwrap();
        }
    }

    #[test]
    fn a_root_without_a_handle_must_be_an_existing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        std::fs::write(&file, b"not a repository").unwrap();
        let refused = |path: PathBuf| NativeRoot::without_handle(path).err().unwrap().kind();
        assert_eq!(refused(file), io::ErrorKind::NotADirectory);
        assert_eq!(refused(tmp.path().join("absent")), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_root_is_noticed_through_its_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("repository");
        std::fs::create_dir(&path).unwrap();
        let root = NativeRoot::open(&path).unwrap();
        // The moved directory keeps its inode, so the new one cannot reuse it.
        std::fs::rename(&path, tmp.path().join("moved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(!root.is_unchanged().unwrap());
    }
}
