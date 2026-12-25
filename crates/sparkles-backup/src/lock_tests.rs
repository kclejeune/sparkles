use super::*;
use crate::fixture;
use futures::stream::BoxStream;
use object_store::{
    CopyOptions, ListResult, MultipartUpload, PutMultipartOptions, PutOptions, PutResult,
};

#[derive(Debug)]
struct LeaseStore {
    inner: Arc<dyn ObjectStore>,
    hide_locks: bool,
    disable_conditionals: bool,
}

impl std::fmt::Display for LeaseStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LeaseStore({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for LeaseStore {
    async fn put_opts(
        &self,
        key: &Key,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if self.disable_conditionals && !matches!(opts.mode, PutMode::Overwrite) {
            return Err(object_store::Error::NotImplemented {
                operation: "conditional put".into(),
                implementer: "LeaseStore".into(),
            });
        }
        self.inner.put_opts(key, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        key: &Key,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(key, opts).await
    }

    async fn get_opts(&self, key: &Key, opts: GetOptions) -> object_store::Result<GetResult> {
        self.inner.get_opts(key, opts).await
    }

    fn delete_stream(
        &self,
        keys: BoxStream<'static, object_store::Result<Key>>,
    ) -> BoxStream<'static, object_store::Result<Key>> {
        self.inner.delete_stream(keys)
    }

    fn list(&self, prefix: Option<&Key>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if self.hide_locks && prefix.is_some_and(|key| key.as_ref() == LOCKS) {
            return Box::pin(futures::stream::empty());
        }
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Key>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Key, to: &Key, opts: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

async fn wait_for_renewal(guard: &LockGuard, previous: LeaseClock) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = guard.renewed.lock().unwrap().expect("lease was lost");
            if current.monotonic > previous.monotonic {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("lease was not renewed");
}

#[tokio::test]
async fn single_writer_s3_lease_renews_without_conditional_put() {
    let store = Arc::new(LeaseStore {
        inner: fixture::memory_store(),
        hide_locks: false,
        disable_conditionals: true,
    });
    let repo = fixture::repo_with(store, |config| {
        config.kind = RepoType::S3;
        config.conditional_writes = false;
    })
    .await;
    let guard = acquire_with_refresh(
        &repo,
        LockKind::Exclusive,
        LockOperation::Gc,
        &Ctl::default(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    wait_for_renewal(&guard, guard.acquired_at).await;
    let head = repo
        .store
        .head(&lock_key(guard.id().unwrap()))
        .await
        .unwrap();
    assert!(head.last_modified > guard.server_time().unwrap());
    guard.check_live().await.unwrap();
    guard.release().await.unwrap();
}

#[tokio::test]
async fn acquisition_deletes_a_lease_missing_from_the_listing() {
    let inner = fixture::memory_store();
    let repo = fixture::repo_with(
        Arc::new(LeaseStore {
            inner: inner.clone(),
            hide_locks: true,
            disable_conditionals: false,
        }),
        |_| {},
    )
    .await;
    let error = acquire(
        &repo,
        LockKind::Exclusive,
        LockOperation::Gc,
        &Ctl::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Code::RepositoryLocked);
    assert!(error.message().contains("not visible in the lock listing"));
    assert!(error.body().get("lock").is_none());
    assert!(list_locks(inner.as_ref()).await.unwrap().is_empty());
}

#[tokio::test]
async fn conditional_renewal_recovers_after_an_unacknowledged_write() {
    let repo = fixture::memory_repo().await;
    let guard = acquire_with_refresh(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    // Advance the ETag without advancing the version known to the refresh task.
    let key = lock_key(guard.id().unwrap());
    let first = repo.store.get(&key).await.unwrap();
    let original = first.meta.e_tag.clone();
    let unacknowledged = repo
        .store
        .put(&key, first.bytes().await.unwrap().into())
        .await
        .unwrap();
    assert_ne!(unacknowledged.e_tag, original);
    wait_for_renewal(&guard, guard.acquired_at).await;
    assert_ne!(
        repo.store.head(&key).await.unwrap().e_tag,
        unacknowledged.e_tag
    );
    guard.check_live().await.unwrap();
    guard.release().await.unwrap();
}

#[tokio::test]
async fn removed_lease_refuses_to_publish() {
    let repo = crate::fixture::memory_repo().await;
    let guard = acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap();
    guard.check_live().await.unwrap();
    repo.store
        .delete(&lock_key(guard.id().unwrap()))
        .await
        .unwrap();
    assert_eq!(
        guard.check_live().await.unwrap_err().code(),
        Code::RepositoryLocked
    );
    guard.release().await.unwrap();
}

#[tokio::test]
async fn refresh_cannot_recreate_a_broken_lease() {
    let store = fixture::memory_store();
    let key = lock_key(&Uuid::new_v4().to_string());
    let body = PutPayload::from(plant(LockKind::Shared));
    let version = store.put(&key, body.clone()).await.unwrap().into();
    store.delete(&key).await.unwrap();
    let renewed = Arc::new(Mutex::new(Some(LeaseClock::now())));
    tokio::time::timeout(
        Duration::from_secs(1),
        refresh_lock(
            store.clone(),
            key.clone(),
            body,
            version,
            false,
            renewed.clone(),
            Duration::ZERO,
        ),
    )
    .await
    .expect("a failed precondition stops renewal");
    assert!(renewed.lock().unwrap().is_none());
    assert!(matches!(
        store.head(&key).await,
        Err(object_store::Error::NotFound { .. })
    ));
}

#[tokio::test]
async fn stale_lease_stays_lost_even_if_the_key_still_exists() {
    let repo = fixture::memory_repo().await;
    let guard = acquire(
        &repo,
        LockKind::Exclusive,
        LockOperation::Gc,
        &Ctl::default(),
    )
    .await
    .unwrap();
    guard.check_live().await.unwrap();
    let mut clock = LeaseClock::now();
    clock.wall -= STALE;
    *guard.renewed.lock().unwrap() = Some(clock);
    assert_eq!(
        guard.check_live().await.unwrap_err().code(),
        Code::RepositoryLocked
    );
    assert!(guard.renewed.lock().unwrap().is_none());
    assert!(
        repo.store
            .head(&lock_key(guard.id().unwrap()))
            .await
            .is_ok()
    );
    guard.release().await.unwrap();
}

/// The renewal that Windows uses, which opens the lease by name each time.
#[cfg(feature = "fs")]
#[test]
fn a_renewal_by_name_touches_only_the_validated_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("lease");
    let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let create = |path: &std::path::Path| {
        std::fs::write(path, b"lease").unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
    };
    let modified = |path: &std::path::Path| path.metadata().unwrap().modified().unwrap();
    create(&path);
    let lease = FileLease::new(std::fs::File::open(&path).unwrap(), path.clone()).unwrap();
    lease.touch_by_name(|| {}).unwrap();
    assert!(modified(&path) > old);
    assert_eq!(std::fs::read(&path).unwrap(), b"lease");

    // another file takes the name between the validation and the opening
    let other = temp.path().join("other");
    create(&other);
    let replaced = lease.touch_by_name(|| std::fs::rename(&other, &path).unwrap());
    assert!(matches!(
        replaced,
        Err(object_store::Error::NotFound { .. })
    ));
    assert_eq!(modified(&path), old);

    let removed = lease.touch_by_name(|| std::fs::remove_file(&path).unwrap());
    assert!(matches!(removed, Err(object_store::Error::NotFound { .. })));
    assert!(!path.exists());
}

/// Without POSIX deletion, as on FAT volumes and some network shares, Windows keeps the name
/// of a deleted file until its last handle closes and refuses to open it until then.
#[cfg(all(feature = "fs", windows))]
#[test]
fn a_renewal_by_name_reports_a_pending_deletion_as_lost() {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("lease");
    std::fs::write(&path, b"lease").unwrap();
    let lease = FileLease::new(std::fs::File::open(&path).unwrap(), path.clone()).unwrap();

    // a refused opening alone is not a loss
    let set_readonly = |readonly| {
        let mut permissions = path.metadata().unwrap().permissions();
        permissions.set_readonly(readonly);
        std::fs::set_permissions(&path, permissions).unwrap();
    };
    set_readonly(true);
    let refused = lease.touch_by_name(|| {});
    set_readonly(false);
    assert!(matches!(refused, Err(object_store::Error::Generic { .. })));
    lease.touch_by_name(|| {}).unwrap();

    // `remove_file` deletes with POSIX semantics where it can, so ask for the other kind
    let deleted = std::fs::File::options()
        .access_mode(DELETE)
        .open(&path)
        .unwrap();
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle is open, and the class FileDispositionInfo reads exactly the
    // FILE_DISPOSITION_INFO passed here.
    let ok = unsafe {
        SetFileInformationByHandle(
            deleted.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    drop(deleted);
    assert_eq!(
        std::fs::File::open(&path).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(matches!(
        lease.touch_by_name(|| {}),
        Err(object_store::Error::NotFound { .. })
    ));
    drop(lease);
    assert!(!path.exists());
}

/// Acquirers judge a lease by the times in a directory listing, so a renewal has to show
/// there while its holder still has the lease.
#[cfg(feature = "fs")]
#[tokio::test]
async fn a_held_lease_is_renewed_in_the_listing_of_another_repository() {
    let temp = tempfile::tempdir().unwrap();
    let config = crate::RepoConfig {
        name: "local".into(),
        kind: RepoType::Fs,
        path: Some(temp.path().display().to_string()),
        conditional_writes: true,
        ..Default::default()
    };
    let env = crate::OpenEnv::default();
    let repo = Repository::open(&config, &env).await.unwrap();
    let other = Repository::open(&config, &env).await.unwrap();
    let guard = acquire_with_refresh(
        &repo,
        LockKind::Shared,
        LockOperation::Restore,
        &Ctl::default(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    wait_for_renewal(&guard, guard.acquired_at).await;
    let key = lock_key(guard.id().unwrap());
    let started = SystemTime::now();
    let old = started - 2 * STALE;
    std::fs::File::options()
        .write(true)
        .open(temp.path().join(key.as_ref()))
        .unwrap()
        .set_modified(old)
        .unwrap();
    wait_for_renewal(&guard, LeaseClock::now()).await;
    let listed: Vec<ObjectMeta> = other
        .store
        .list(Some(&Key::from(LOCKS)))
        .try_collect()
        .await
        .unwrap();
    let lease = listed.iter().find(|m| m.location == key).unwrap();
    assert!(
        SystemTime::from(lease.last_modified) + Duration::from_secs(60) > started,
        "the listing shows {}",
        lease.last_modified
    );
    guard.check_live().await.unwrap();
    guard.release().await.unwrap();
}

#[cfg(feature = "fs")]
#[tokio::test]
async fn filesystem_renewal_touches_only_the_original_inode() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Repository::open(
        &crate::RepoConfig {
            name: "local".into(),
            kind: RepoType::Fs,
            path: Some(temp.path().display().to_string()),
            conditional_writes: true,
            ..Default::default()
        },
        &crate::OpenEnv::default(),
    )
    .await
    .unwrap();
    let guard = acquire_with_refresh(
        &repo,
        LockKind::Shared,
        LockOperation::Restore,
        &Ctl::default(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    let key = lock_key(guard.id().unwrap());
    let path = temp.path().join(key.as_ref());
    let file = std::fs::File::open(&path).unwrap();
    let initial = file.metadata().unwrap().modified().unwrap();
    wait_for_renewal(&guard, guard.acquired_at).await;
    assert!(file.metadata().unwrap().modified().unwrap() > initial);
    guard.check_live().await.unwrap();
    std::fs::remove_file(&path).unwrap();
    if cfg!(windows) {
        // the renewal opens the name, so it finds the lease lost instead
        tokio::time::timeout(Duration::from_secs(5), async {
            while guard.renewed.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the removed lease was not reported as lost");
        // the last handle, which can keep the name of the deleted file in place
        drop(file);
    } else {
        let unlinked = file.metadata().unwrap().modified().unwrap();
        wait_for_renewal(&guard, LeaseClock::now()).await;
        assert!(file.metadata().unwrap().modified().unwrap() > unlinked);
    }
    assert!(!path.exists());
    assert_eq!(
        guard.check_live().await.unwrap_err().code(),
        Code::RepositoryLocked
    );
    guard.release().await.unwrap();
}

#[cfg(feature = "fs")]
#[tokio::test]
async fn restore_and_verify_stop_reading_after_their_lease_is_broken() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let source = temp.path().join("source");
    let restored = temp.path().join("restored");
    let mut repo = fixture::fs_repo(&root).await;
    repo.config.max_concurrency = Some(1);
    fixture::make_db(&source);
    let manifest = fixture::put_backup(&repo, &source, "backup").await;
    assert!(
        manifest
            .files
            .iter()
            .filter(|file| !file.blobs.is_empty())
            .count()
            > 1
    );
    let progress = Arc::new(AtomicUsize::new(0));
    let break_on_first_read = |prefix: &'static str| Ctl {
        progress: Some(Arc::new({
            let lock_dir = root.join(LOCKS);
            let progress = progress.clone();
            move |_, message: &str| {
                if message.starts_with(prefix) && progress.fetch_add(1, Ordering::Relaxed) == 0 {
                    let mut entries = std::fs::read_dir(&lock_dir).unwrap();
                    let lease = entries.next().unwrap().unwrap();
                    assert!(entries.next().is_none());
                    std::fs::remove_file(lease.path()).unwrap();
                }
            }
        })),
        ..Default::default()
    };
    let error = repo
        .restore(
            "backup",
            &restored,
            &crate::RestoreOptions {
                ctl: break_on_first_read("downloading "),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::RepositoryLocked);
    assert_eq!(progress.swap(0, Ordering::Relaxed), 1);
    assert!(!restored.exists());

    let error = repo
        .verify(
            &["backup".into()],
            &crate::VerifyOptions {
                level: crate::VerifyLevel::Data,
                ctl: break_on_first_read("checking "),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::RepositoryLocked);
    assert_eq!(progress.load(Ordering::Relaxed), 1);
    assert_eq!(lock_count(&repo).await, 0);
}

fn plant(kind: LockKind) -> Vec<u8> {
    serde_json::to_vec(&LockObject {
        kind,
        holder: LockHolder {
            host: "elsewhere".into(),
            pid: 42,
            server: "abc".into(),
            version: "0.0.1".into(),
        },
        operation: LockOperation::Gc,
        created: "2026-09-30T14:00:00.000Z".into(),
    })
    .unwrap()
}

async fn lock_count(repo: &Repository) -> usize {
    list_locks(repo.store.as_ref()).await.unwrap().len()
}

#[tokio::test]
async fn a_shared_lock_exists_while_held_and_is_gone_after() {
    let repo = fixture::memory_repo().await;
    let ctl = Ctl::default();
    let g = acquire(&repo, LockKind::Shared, LockOperation::Create, &ctl)
        .await
        .unwrap();
    assert!(g.id().is_some() && g.server_time().is_some());
    let locks = repo.locks().await.unwrap();
    assert_eq!(locks.len(), 1);
    assert_eq!(locks[0].id, g.id().unwrap());
    assert_eq!(
        (locks[0].kind, locks[0].operation, locks[0].stale),
        (LockKind::Shared, LockOperation::Create, false)
    );
    assert_eq!(locks[0].holder.pid, std::process::id());
    // shared locks do not exclude each other
    let g2 = acquire(&repo, LockKind::Shared, LockOperation::Restore, &ctl)
        .await
        .unwrap();
    assert_eq!(lock_count(&repo).await, 2);
    g.release().await.unwrap();
    g2.release().await.unwrap();
    assert_eq!(lock_count(&repo).await, 0);
}

#[tokio::test]
async fn dropping_a_guard_deletes_the_lock_in_the_background() {
    let repo = fixture::memory_repo().await;
    let g = acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Verify,
        &Ctl::default(),
    )
    .await
    .unwrap();
    drop(g);
    for _ in 0..50 {
        if lock_count(&repo).await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the lock object was not deleted");
}

#[tokio::test]
async fn read_only_repositories_take_no_locks() {
    let repo = fixture::repo_with(fixture::memory_store(), |c| c.readonly = true).await;
    let g = acquire(
        &repo,
        LockKind::Exclusive,
        LockOperation::Gc,
        &Ctl::default(),
    )
    .await
    .unwrap();
    assert!(g.id().is_none());
    assert_eq!(lock_count(&repo).await, 0);
    assert_eq!(
        repo.break_lock("x").await.unwrap_err().code(),
        Code::RepositoryReadOnly
    );
}

#[tokio::test]
async fn a_fresh_exclusive_lock_blocks_until_lock_wait() {
    let store = fixture::memory_store();
    let repo = fixture::repo_with(store.clone(), |_| {}).await;
    let mut repo = repo;
    repo.env.lock_wait = Duration::from_secs(2);
    store
        .put(&lock_key("x"), PutPayload::from(plant(LockKind::Exclusive)))
        .await
        .unwrap();
    let t0 = Instant::now();
    let e = acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Code::RepositoryLocked);
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    assert_eq!(e.body()["holder"]["host"], "elsewhere");
    assert_eq!(e.body()["lock"], "x");
    // the waiter's own lock is gone
    assert_eq!(lock_count(&repo).await, 1);

    // an exclusive acquirer conflicts with a shared lock too
    store.delete(&lock_key("x")).await.unwrap();
    store
        .put(&lock_key("s"), PutPayload::from(plant(LockKind::Shared)))
        .await
        .unwrap();
    repo.env.lock_wait = Duration::ZERO;
    let e = acquire(
        &repo,
        LockKind::Exclusive,
        LockOperation::Gc,
        &Ctl::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Code::RepositoryLocked);
    acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap()
    .release()
    .await
    .unwrap();
}

#[tokio::test]
async fn waiting_can_be_cancelled() {
    let store = fixture::memory_store();
    let mut repo = fixture::repo_with(store.clone(), |_| {}).await;
    repo.env.lock_wait = Duration::from_secs(60);
    store
        .put(&lock_key("x"), PutPayload::from(plant(LockKind::Exclusive)))
        .await
        .unwrap();
    let ctl = Ctl::default();
    let c = ctl.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let e = acquire(&repo, LockKind::Shared, LockOperation::Create, &ctl)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::Cancelled);
}

#[cfg(feature = "fs")]
#[tokio::test]
async fn stale_locks_are_ignored_listed_and_broken() {
    // an `fs` repository, so the planted lock's mtime can be set in the past
    let dir = tempfile::tempdir().unwrap();
    let mut repo = fixture::fs_repo(dir.path()).await;
    repo.env.lock_wait = Duration::from_secs(2);
    let path = dir.path().join("locks").join("x.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, plant(LockKind::Exclusive)).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(31 * 60);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let t0 = Instant::now();
    let g = acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(1));
    let locks = repo.locks().await.unwrap();
    assert_eq!(locks.len(), 2);
    let planted = locks.iter().find(|l| l.id == "x").unwrap();
    assert!(planted.stale);
    assert_eq!(planted.kind, LockKind::Exclusive);
    assert!(!locks.iter().find(|l| l.id != "x").unwrap().stale);

    // breaking the stale lock, the own lock, then a missing one
    assert!(repo.break_lock("x").await.unwrap());
    assert_eq!(repo.locks().await.unwrap().len(), 1);
    let own = g.id().unwrap().to_string();
    assert!(repo.break_lock(&own).await.unwrap());
    assert!(!repo.break_lock(&own).await.unwrap());
    assert!(!repo.break_lock("../sparkles-repo").await.unwrap());
    g.release().await.unwrap();

    // a fresh exclusive lock on fs blocks
    std::fs::write(&path, plant(LockKind::Exclusive)).unwrap();
    let e = acquire(
        &repo,
        LockKind::Shared,
        LockOperation::Create,
        &Ctl::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Code::RepositoryLocked);
}

#[cfg(feature = "fs")]
#[tokio::test]
async fn a_create_holds_one_shared_lock_and_honours_exclusive_ones() {
    use crate::{CreateOptions, Source};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let mut repo = fixture::fs_repo(&root).await;
    repo.env.lock_wait = Duration::from_secs(2);
    let src = dir.path().join("src");
    fixture::make_db(&src);
    let locks = root.join("locks");
    std::fs::create_dir_all(&locks).unwrap();
    let planted = locks.join("x.json");
    std::fs::write(&planted, plant(LockKind::Exclusive)).unwrap();

    // the most lock objects besides the planted one seen during the create
    let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (m2, l2) = (most.clone(), locks.clone());
    let opts = |name: &str| CreateOptions {
        name: name.into(),
        dataset_name: "ds".into(),
        ctl: Ctl {
            progress: Some(Arc::new({
                let (m2, l2) = (m2.clone(), l2.clone());
                move |_, _: &str| {
                    let n = std::fs::read_dir(&l2)
                        .unwrap()
                        .filter(|e| e.as_ref().unwrap().file_name() != "x.json")
                        .count();
                    m2.fetch_max(n, std::sync::atomic::Ordering::SeqCst);
                }
            })),
            ..Default::default()
        },
        ..Default::default()
    };
    let e = repo
        .create(Source::from_closed_dir(&src).unwrap(), &opts("b1"))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Code::RepositoryLocked);

    let old = std::time::SystemTime::now() - Duration::from_secs(31 * 60);
    std::fs::File::options()
        .write(true)
        .open(&planted)
        .unwrap()
        .set_modified(old)
        .unwrap();
    repo.create(Source::from_closed_dir(&src).unwrap(), &opts("b1"))
        .await
        .unwrap();
    assert_eq!(most.load(std::sync::atomic::Ordering::SeqCst), 1);
    // afterwards only the planted lock is left
    assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 1);
}

#[test]
fn staleness_and_jitter() {
    let now = Utc::now();
    assert!(!is_stale(now, now));
    assert!(!is_stale(now - chrono::Duration::minutes(29), now));
    assert!(is_stale(now - chrono::Duration::minutes(31), now));
    // a lock written "after" the reference (clock granularity) is fresh
    assert!(!is_stale(now + chrono::Duration::seconds(1), now));
    for _ in 0..100 {
        let j = jitter(Duration::from_secs(4));
        assert!(j >= Duration::from_secs(2) && j <= Duration::from_secs(4));
    }
}
