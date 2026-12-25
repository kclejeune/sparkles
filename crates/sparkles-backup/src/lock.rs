//! Repository locks: lease objects `locks/<uuid>.json` ([`LockObject`]).
//!
//! * **shared** (create, delete, restore, verify): `PUT` the own lock
//!   (`PutMode::Create`), then `LIST locks/`; a non-stale exclusive lock means: delete
//!   the own lock, back off with jitter (1 s → 30 s), retry up to `lockWait`, then
//!   `409 repository-locked` naming the holder.
//! * **exclusive** (GC's sweep): the same, conflicting with any other non-stale lock.
//! * **refresh** every [`REFRESH`] with a conditional update, an open-inode touch
//!   on the filesystem, or an overwrite in single-writer object stores.
//! * **stale**: `last_modified` (the storage server's clock, from LIST; the file mtime
//!   for `fs`) older than [`STALE`]: ignored by acquirers, removed by GC and
//!   `break_lock`.
//! * **release**: `DELETE` the own key, best effort (a leftover goes stale).
//! * Read-only repositories take no locks: [`acquire`] returns a guard that holds none.
//!
//! Staleness never compares the storage server's clock with this host's: an acquirer
//! measures other locks' ages against the `last_modified` of the lock object it has
//! just written, which is the storage server's "now".

use crate::error::Result;
use crate::layout::{LOCKS, lock_id_of, lock_key};
use crate::{
    BackupError, Code, Ctl, LockHolder, LockInfo, LockKind, LockObject, LockOperation, RepoType,
    Repository,
};
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt, TryStreamExt};
use object_store::path::Path as Key;
use object_store::{
    GetOptions, GetResult, ObjectMeta, ObjectStore, ObjectStoreExt, PutMode, PutPayload,
    UpdateVersion,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

/// How often a held lock is re-written.
pub const REFRESH: Duration = Duration::from_secs(5 * 60);
/// Age (by `last_modified`) after which a lock is ignored.
pub const STALE: Duration = Duration::from_secs(30 * 60);
/// Default `lockWait`.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(10 * 60);
/// First and largest back-off between acquisition attempts (jittered).
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
struct LeaseClock {
    monotonic: Instant,
    wall: SystemTime,
}

impl LeaseClock {
    fn now() -> Self {
        Self {
            monotonic: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn elapsed(self) -> Duration {
        // The wall clock also advances when the host is suspended.
        self.monotonic
            .elapsed()
            .max(self.wall.elapsed().unwrap_or(STALE))
    }
}

type Renewal = Arc<Mutex<Option<LeaseClock>>>;

/// A held lock (or none, for read-only repositories). Release it with
/// [`release`](LockGuard::release); dropping it stops the refresh and deletes the lock
/// object in the background when a Tokio runtime is available (else it goes stale).
#[derive(Debug)]
pub struct LockGuard {
    /// the `<uuid>` of `locks/<uuid>.json`; `None` when nothing is held
    pub(crate) id: Option<String>,
    /// the store holding the lock object (`None` when nothing is held)
    store: Option<Arc<dyn ObjectStore>>,
    /// the lock object's `last_modified` when it was acquired: the storage server's
    /// clock, the reference for other objects' ages (GC's grace period)
    server_time: Option<DateTime<Utc>>,
    acquired_at: LeaseClock,
    renewed: Renewal,
    /// the task re-writing the lock every [`REFRESH`]
    refresh: Option<tokio::task::JoinHandle<()>>,
}

impl LockGuard {
    /// A guard that holds nothing.
    pub fn none() -> LockGuard {
        LockGuard {
            id: None,
            store: None,
            server_time: None,
            acquired_at: LeaseClock::now(),
            renewed: Arc::new(Mutex::new(None)),
            refresh: None,
        }
    }

    /// The lock id, if a lock is held.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The storage server's time when the lock was acquired (its `last_modified`), if
    /// a lock is held: the clock that ages locks and blobs.
    pub fn server_time(&self) -> Option<DateTime<Utc>> {
        self.server_time
    }

    pub(crate) fn estimated_server_time(&self) -> Option<DateTime<Utc>> {
        let elapsed = chrono::Duration::from_std(self.acquired_at.elapsed()).ok()?;
        self.server_time?.checked_add_signed(elapsed)
    }

    /// Operations may use the protected objects only while their lease is live.
    pub(crate) async fn check_live(&self) -> Result<()> {
        self.live_head(GetOptions::default()).await?;
        Ok(())
    }

    /// Check the lease before admitting each batch of reader requests.
    pub(crate) fn read_batches<I: IntoIterator>(
        &self,
        requests: I,
        batch_size: usize,
        ctl: &Ctl,
    ) -> impl Stream<Item = Result<I::Item>> {
        futures::stream::iter(requests.into_iter().enumerate()).then(
            move |(index, request)| async move {
                if index.is_multiple_of(batch_size) {
                    ctl.check()?;
                    self.check_live().await?;
                }
                Ok(request)
            },
        )
    }

    async fn live_head(&self, mut options: GetOptions) -> Result<Option<GetResult>> {
        let (Some(id), Some(store)) = (self.id(), &self.store) else {
            return Ok(None);
        };
        let check = || {
            let mut renewed = self.renewed.lock().unwrap();
            if renewed.is_some_and(|clock| clock.elapsed() < STALE) {
                Ok(())
            } else {
                *renewed = None;
                Err(lost_lease(id))
            }
        };
        check()?;
        options.head = true;
        let found = store.get_opts(&lock_key(id), options).await;
        check()?;
        match found {
            Ok(head)
                if self
                    .estimated_server_time()
                    .is_none_or(|now| !is_stale(head.meta.last_modified, now)) =>
            {
                Ok(Some(head))
            }
            Ok(_) | Err(object_store::Error::NotFound { .. }) => {
                *self.renewed.lock().unwrap() = None;
                Err(lost_lease(id))
            }
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(feature = "s3")]
    pub(crate) async fn fresh_server_time(&self) -> Result<Option<DateTime<Utc>>> {
        let Some(head) = self
            .live_head(crate::storage::RetentionHead::options())
            .await?
        else {
            return Ok(None);
        };
        let now = head
            .extensions
            .get::<crate::storage::RetentionHead>()
            .map(crate::storage::RetentionHead::server_time)
            .transpose()?;
        if now.is_some_and(|now| is_stale(head.meta.last_modified, now)) {
            *self.renewed.lock().unwrap() = None;
            return Err(lost_lease(self.id().expect("lease HEAD has an id")));
        }
        Ok(now)
    }

    /// Delete the lock object (best effort: a failure is logged, the lock goes stale).
    pub async fn release(mut self) -> Result<()> {
        if let Some(t) = self.refresh.take() {
            t.abort();
        }
        if let (Some(id), Some(store)) = (self.id.take(), self.store.take()) {
            delete_quietly(store.as_ref(), &id).await;
        }
        Ok(())
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if let Some(t) = self.refresh.take() {
            t.abort();
        }
        if let (Some(id), Some(store)) = (self.id.take(), self.store.take())
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            h.spawn(async move { delete_quietly(store.as_ref(), &id).await });
        }
    }
}

async fn delete_quietly(store: &dyn ObjectStore, id: &str) {
    match store.delete(&lock_key(id)).await {
        Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
        Err(e) => tracing::warn!(
            target: "sparkles::backup",
            lock = id,
            error = %BackupError::from(e),
            "could not delete a repository lock; it goes stale"
        ),
    }
}

/// This process as a lock holder.
fn holder(server: &str) -> LockHolder {
    LockHolder {
        host: hostname(),
        pid: std::process::id(),
        server: server.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[cfg(unix)]
fn hostname() -> String {
    match rustix::system::uname().nodename().to_str() {
        Ok(name) if !name.is_empty() => name.to_string(),
        _ => "unknown".into(),
    }
}

#[cfg(not(unix))]
fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown".into())
}

/// Whether a lock last written at `modified` is stale at the storage server's `now`.
pub(crate) fn is_stale(modified: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    (now - modified).to_std().is_ok_and(|age| age > STALE)
}

/// A jittered back-off: a uniformly random duration in `[d/2, d]`.
fn jitter(d: Duration) -> Duration {
    let r = (Uuid::new_v4().as_u128() % 1000) as u32;
    d / 2 + d / 2 * r / 1000
}

/// Wait `d`, in slices of at most 100 ms, failing as soon as `ctl` is cancelled.
pub(crate) async fn sleep_cancellable(d: Duration, ctl: &Ctl) -> Result<()> {
    let end = Instant::now() + d;
    loop {
        ctl.check()?;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(left.min(Duration::from_millis(100))).await;
    }
}

/// Every object under `locks/`.
pub(crate) async fn list_locks(store: &dyn ObjectStore) -> Result<Vec<ObjectMeta>> {
    Ok(store
        .list(Some(&Key::from(LOCKS)))
        .try_collect::<Vec<_>>()
        .await?)
}

/// The lock object at `key` (`None` if it is gone, or does not parse: `Some(None)`).
async fn read_lock(store: &dyn ObjectStore, key: &Key) -> Result<Option<Option<LockObject>>> {
    match store.get(key).await {
        Ok(g) => {
            let b = g.bytes().await?;
            Ok(Some(serde_json::from_slice(&b).ok()))
        }
        Err(object_store::Error::NotFound { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Acquire a `kind` lock on `repo` for `op`, waiting up to the repository's
/// `lock_wait` (`409 repository-locked` with a `holder` field after that; `cancelled`
/// when `ctl` is cancelled while waiting). Read-only repositories get
/// [`LockGuard::none`] without any request.
pub async fn acquire(
    repo: &Repository,
    kind: LockKind,
    op: LockOperation,
    ctl: &Ctl,
) -> Result<LockGuard> {
    acquire_with_refresh(repo, kind, op, ctl, REFRESH).await
}

async fn acquire_with_refresh(
    repo: &Repository,
    kind: LockKind,
    op: LockOperation,
    ctl: &Ctl,
    refresh_delay: Duration,
) -> Result<LockGuard> {
    ctl.check()?;
    if repo.readonly() {
        return Ok(LockGuard::none());
    }
    let store = repo.store.clone();
    let id = Uuid::new_v4().to_string();
    let key = lock_key(&id);
    let body = serde_json::to_vec_pretty(&LockObject {
        kind,
        holder: holder(&repo.env.server_id),
        operation: op,
        created: crate::now_rfc3339(),
    })
    .expect("a lock object serializes");
    let t0 = Instant::now();
    let mut backoff = BACKOFF_MIN;
    // lock objects never change their content, so their kinds are read once
    let mut kinds: HashMap<String, Option<LockObject>> = HashMap::new();
    loop {
        ctl.check()?;
        // a fresh key: a conditional create only guards against a colliding id, and a
        // backend without conditional creates (single writer) gets a plain put
        let mode = if repo.single_writer() {
            PutMode::Overwrite
        } else {
            PutMode::Create
        };
        let acquired_at = LeaseClock::now();
        let version = match store
            .put_opts(&key, PutPayload::from(body.clone()), mode.into())
            .await
        {
            Err(object_store::Error::NotImplemented { .. }) => {
                repo.no_conditional_writes();
                store.put(&key, PutPayload::from(body.clone())).await?
            }
            result => result?,
        }
        .into();
        let listed = match list_locks(store.as_ref()).await {
            Ok(l) => l,
            Err(e) => {
                delete_quietly(store.as_ref(), &id).await;
                return Err(e);
            }
        };
        let Some(now) = listed
            .iter()
            .find(|m| m.location == key)
            .map(|m| m.last_modified)
        else {
            delete_quietly(store.as_ref(), &id).await;
            return Err(BackupError::new(
                Code::RepositoryLocked,
                "the new repository lease was not visible in the lock listing",
            ));
        };
        let mut conflict = None;
        for m in &listed {
            let Some(other) = lock_id_of(&m.location) else {
                continue;
            };
            if other == id || is_stale(m.last_modified, now) {
                continue;
            }
            if !kinds.contains_key(other) {
                match read_lock(store.as_ref(), &m.location).await {
                    // released meanwhile
                    Ok(None) => continue,
                    Ok(Some(obj)) => {
                        kinds.insert(other.to_string(), obj);
                    }
                    Err(e) => {
                        delete_quietly(store.as_ref(), &id).await;
                        return Err(e);
                    }
                }
            }
            let obj = &kinds[other];
            // an unreadable lock object counts as exclusive until it goes stale
            let conflicts = kind == LockKind::Exclusive
                || obj.as_ref().is_none_or(|o| o.kind == LockKind::Exclusive);
            if conflicts {
                conflict = Some((other.to_string(), obj.clone()));
                break;
            }
        }
        let Some((other, obj)) = conflict else {
            let renewed = Arc::new(Mutex::new(Some(acquired_at)));
            let overwrite = repo.config.kind != RepoType::Fs && repo.single_writer();
            let refresh = tokio::runtime::Handle::try_current().ok().map(|h| {
                h.spawn(refresh_lock(
                    store.clone(),
                    key.clone(),
                    PutPayload::from(body.clone()),
                    version,
                    overwrite,
                    renewed.clone(),
                    refresh_delay,
                ))
            });
            return Ok(LockGuard {
                id: Some(id),
                store: Some(store),
                server_time: Some(now),
                acquired_at,
                renewed,
                refresh,
            });
        };
        delete_quietly(store.as_ref(), &id).await;
        let waited = t0.elapsed();
        if waited >= repo.env.lock_wait {
            return Err(locked(&other, obj.as_ref()));
        }
        let pause = jitter(backoff).min(repo.env.lock_wait - waited);
        tracing::debug!(
            target: "sparkles::backup",
            lock = %other,
            wait_ms = pause.as_millis() as u64,
            "repository locked; retrying"
        );
        sleep_cancellable(pause, ctl).await?;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

async fn refresh_lock(
    store: Arc<dyn ObjectStore>,
    key: Key,
    body: PutPayload,
    mut version: UpdateVersion,
    overwrite: bool,
    renewed: Renewal,
    delay: Duration,
) {
    #[cfg(feature = "fs")]
    let mut file = None;
    loop {
        tokio::time::sleep(delay).await;
        let Some(previous) = *renewed.lock().unwrap() else {
            return;
        };
        let started = LeaseClock::now();
        // Leave room for storage's second-resolution timestamps and stop an
        // in-flight retry before the preceding lease can go stale.
        let budget = (STALE - Duration::from_secs(1)).saturating_sub(previous.elapsed());
        if budget.is_zero() {
            break;
        }
        let update = async {
            #[cfg(feature = "fs")]
            if let Some(file) = &file {
                return touch_lease(file).await.map(|()| None);
            }
            if overwrite {
                // Single-writer stores cannot make this check atomic with the PUT.
                store.head(&key).await?;
                store.put(&key, body.clone()).await?;
                return Ok(None);
            }
            let mut result = store
                .put_opts(&key, body.clone(), PutMode::Update(version.clone()).into())
                .await;
            if matches!(result, Err(object_store::Error::Precondition { .. })) {
                // This UUID is written only by its holder. A previous renewal
                // may have committed even though its response was lost.
                let head = store.head(&key).await?;
                version = UpdateVersion {
                    e_tag: head.e_tag,
                    version: head.version,
                };
                result = store
                    .put_opts(&key, body.clone(), PutMode::Update(version.clone()).into())
                    .await;
            }
            match result {
                Ok(result) => Ok(Some(result.into())),
                #[cfg(feature = "fs")]
                Err(error @ object_store::Error::NotImplemented { .. }) => {
                    // LocalFileSystem has no conditional PUT. Touch the validated
                    // file so a concurrent unlink cannot recreate the key.
                    let get = store
                        .get_opts(
                            &key,
                            GetOptions {
                                if_match: version.e_tag.clone(),
                                head: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                    let object_store::GetResultPayload::File(handle, path) = get.payload else {
                        return Err(error);
                    };
                    let lease = Arc::new(FileLease::new(handle, path)?);
                    touch_lease(&lease).await?;
                    file = Some(lease);
                    Ok(None)
                }
                Err(error) => Err(error),
            }
        };
        match tokio::time::timeout(budget, update).await {
            Ok(Ok(next)) if previous.elapsed() < STALE => {
                let mut lease = renewed.lock().unwrap();
                if lease.is_none() {
                    return;
                }
                *lease = Some(started);
                if let Some(next) = next {
                    version = next;
                }
            }
            Ok(Err(error)) => {
                let lost = matches!(error, object_store::Error::NotFound { .. });
                let unsupported = matches!(error, object_store::Error::NotImplemented { .. });
                tracing::warn!(
                    target: "sparkles::backup",
                    error = %BackupError::from(error),
                    "could not refresh a repository lock"
                );
                if lost {
                    break;
                }
                if unsupported {
                    // Keep the original lease until it expires. There is no safe overwrite.
                    return;
                }
            }
            _ => break,
        }
    }
    // Close the lease before reporting it lost. On Windows this handle can keep the name of
    // a deleted lease in place.
    #[cfg(feature = "fs")]
    drop(file);
    *renewed.lock().unwrap() = None;
}

/// The file of a held lease in a filesystem repository.
#[cfg(feature = "fs")]
struct FileLease {
    /// the read-only handle whose ETag was checked. It stays open, so that no other file
    /// can take its identity while the lease is held
    file: same_file::Handle,
    path: std::path::PathBuf,
}

#[cfg(feature = "fs")]
impl FileLease {
    fn new(file: std::fs::File, path: std::path::PathBuf) -> object_store::Result<Self> {
        let file = same_file::Handle::from_file(file).map_err(lease_error)?;
        Ok(Self { file, path })
    }

    fn touch(&self) -> object_store::Result<()> {
        if cfg!(windows) {
            self.touch_by_name(|| {})
        } else {
            self.file
                .as_file()
                .set_modified(SystemTime::now())
                .map_err(lease_error)
        }
    }

    /// Renew through a writable handle that is closed again before this returns. Windows
    /// sets times only through such a handle, and a directory listing, which acquirers
    /// judge the lease by, may show the new time only once the handle is closed. The name
    /// is opened without creating it, and a file other than the validated one is left
    /// alone, so a lease that was removed or replaced is reported as lost. Where a deleted
    /// file keeps its name until its last handle closes, `file` would keep it there and
    /// every opening would be refused, so a refused opening asks `file` about a deletion.
    fn touch_by_name(&self, before_open: impl FnOnce()) -> object_store::Result<()> {
        before_open();
        let lost = |source: std::io::Error| object_store::Error::NotFound {
            path: self.path.display().to_string(),
            source: Box::new(source),
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => lost(e),
                _ if delete_pending(self.file.as_file()) => lost(e),
                _ => lease_error(e),
            })?;
        let current = same_file::Handle::from_file(file).map_err(lease_error)?;
        if current != self.file {
            return Err(lost(std::io::Error::other("the lease file was replaced")));
        }
        current
            .as_file()
            .set_modified(SystemTime::now())
            .map_err(lease_error)
    }
}

/// Whether the open `file` is deleted once its last handle closes. A failed query counts as
/// no deletion, so the caller keeps its own error.
#[cfg(all(feature = "fs", windows))]
fn delete_pending(file: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };

    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: the handle stays open during the call, and the class FileStandardInfo writes
    // exactly the FILE_STANDARD_INFO passed here.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    ok != 0 && info.DeletePending
}

/// Elsewhere a deleted file loses its name at once, and opening it finds nothing.
#[cfg(all(feature = "fs", not(windows)))]
fn delete_pending(_: &std::fs::File) -> bool {
    false
}

#[cfg(feature = "fs")]
fn lease_error(source: std::io::Error) -> object_store::Error {
    object_store::Error::Generic {
        store: "filesystem",
        source: Box::new(source),
    }
}

#[cfg(feature = "fs")]
async fn touch_lease(lease: &Arc<FileLease>) -> object_store::Result<()> {
    let lease = lease.clone();
    tokio::task::spawn_blocking(move || lease.touch()).await?
}

/// `409 repository-locked` naming the lock `id` and its holder.
fn locked(id: &str, obj: Option<&LockObject>) -> BackupError {
    match obj {
        Some(o) => BackupError::new(
            Code::RepositoryLocked,
            format!(
                "the repository is locked ({} lock {id} for {} by {} pid {}, since {})",
                kind_name(o.kind),
                op_name(o.operation),
                o.holder.host,
                o.holder.pid,
                o.created
            ),
        )
        .with("lock", id)
        .with(
            "holder",
            serde_json::to_value(&o.holder).expect("a holder serializes"),
        ),
        None => BackupError::new(
            Code::RepositoryLocked,
            format!("the repository is locked (unreadable lock object {id})"),
        )
        .with("lock", id),
    }
}

fn lost_lease(id: &str) -> BackupError {
    BackupError::new(
        Code::RepositoryLocked,
        format!("the repository lease {id} was lost or expired"),
    )
    .with("lock", id)
}

fn kind_name(k: LockKind) -> &'static str {
    match k {
        LockKind::Shared => "shared",
        LockKind::Exclusive => "exclusive",
    }
}

fn op_name(o: LockOperation) -> &'static str {
    match o {
        LockOperation::Create => "create",
        LockOperation::Restore => "restore",
        LockOperation::Verify => "verify",
        LockOperation::Delete => "delete",
        LockOperation::Gc => "gc",
        #[cfg(feature = "encryption")]
        LockOperation::KeyAdd => "keyadd",
        #[cfg(feature = "encryption")]
        LockOperation::KeyRemove => "keyremove",
        #[cfg(feature = "encryption")]
        LockOperation::KeyRotate => "keyrotate",
        #[cfg(feature = "encryption")]
        LockOperation::KeyRetire => "keyretire",
    }
}

impl Repository {
    /// Every lock object, with staleness (`GET /$/repositories/{repo}/locks`), oldest
    /// first. Staleness is judged by this host's clock here (listing writes nothing);
    /// lock objects that do not parse are left out.
    pub async fn locks(&self) -> Result<Vec<LockInfo>> {
        let now = Utc::now();
        let mut out = Vec::new();
        for m in list_locks(self.store.as_ref()).await? {
            let Some(id) = lock_id_of(&m.location) else {
                continue;
            };
            let Some(Some(o)) = read_lock(self.store.as_ref(), &m.location).await? else {
                continue;
            };
            out.push(LockInfo {
                id: id.to_string(),
                kind: o.kind,
                operation: o.operation,
                holder: o.holder,
                created: o.created,
                last_modified: m
                    .last_modified
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                stale: is_stale(m.last_modified, now),
            });
        }
        out.sort_by(|a, b| a.last_modified.cmp(&b.last_modified).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Delete lock `id` (audited by the caller). `Ok(false)` if it did not exist;
    /// `409 repository-read-only` on a read-only repository.
    pub async fn break_lock(&self, id: &str) -> Result<bool> {
        if self.readonly() {
            return Err(BackupError::new(
                Code::RepositoryReadOnly,
                format!("repository {} is read-only", self.config.name),
            ));
        }
        let key = lock_key(id);
        if id.is_empty() || lock_id_of(&key) != Some(id) {
            return Ok(false);
        }
        match self.store.head(&key).await {
            Ok(_) => {}
            Err(object_store::Error::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        match self.store.delete(&key).await {
            Ok(()) => {
                tracing::warn!(target: "sparkles::backup", lock = id, repository = %self.config.name, "repository lock broken");
                Ok(true)
            }
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
#[path = "lock_tests.rs"]
mod tests;
