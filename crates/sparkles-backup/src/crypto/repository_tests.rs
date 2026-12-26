use super::*;
use futures::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    PutMultipartOptions, PutResult,
};

#[derive(Clone, Copy, Debug)]
enum Pause {
    IntentCreate,
    PrefixValidation,
}

#[derive(Debug)]
struct DelayedIntent {
    inner: Arc<dyn ObjectStore>,
    pause: Pause,
    lists: std::sync::atomic::AtomicUsize,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl std::fmt::Display for DelayedIntent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "delayed intent ({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for DelayedIntent {
    async fn put_opts(
        &self,
        location: &Key,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if matches!(self.pause, Pause::IntentCreate)
            && location == &Key::from(INIT)
            && matches!(opts.mode, PutMode::Create)
        {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Key,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Key,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Key>>,
    ) -> BoxStream<'static, object_store::Result<Key>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Key>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if matches!(self.pause, Pause::PrefixValidation)
            && self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
        {
            let (inner, prefix, entered, release) = (
                self.inner.clone(),
                prefix.cloned(),
                self.entered.clone(),
                self.release.clone(),
            );
            return futures::stream::once(async move {
                entered.notify_one();
                release.notified().await;
                inner.list(prefix.as_ref())
            })
            .flatten()
            .boxed();
        }
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Key>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Key,
        to: &Key,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test]
async fn delayed_initializer_attaches_winner_published_before_its_intent() {
    delayed_initializer_case(Pause::IntentCreate).await;
}

#[tokio::test]
async fn initializer_accepts_winner_activity_during_prefix_validation() {
    delayed_initializer_case(Pause::PrefixValidation).await;
}

#[tokio::test]
async fn an_initializer_that_cannot_open_the_winner_removes_its_own_intent() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let delayed = Arc::new(DelayedIntent {
            inner: inner.clone(),
            pause: Pause::IntentCreate,
            lists: Default::default(),
            entered: Default::default(),
            release: Default::default(),
        });
        let store: Arc<dyn ObjectStore> = delayed.clone();
        let cfg = RepoConfig {
            name: "delayed".into(),
            kind: crate::RepoType::Memory,
            conditional_writes: true,
            ..Default::default()
        };
        let env = OpenEnv::default();
        let loser_keys = KeyState::new(super::super::tests::options(44));
        let winner_keys = KeyState::new(super::super::tests::options(45));
        let repository_options = crate::RepositoryOptions::default();
        let (loser, winner) = tokio::join!(
            attach_or_init(&store, &cfg, &env, &loser_keys, None, &repository_options),
            async {
                delayed.entered.notified().await;
                let winner =
                    attach_or_init(&inner, &cfg, &env, &winner_keys, None, &repository_options)
                        .await
                        .unwrap();
                delayed.release.notify_one();
                winner
            }
        );
        assert_eq!(loser.unwrap_err().code(), Code::WrongRepositoryKey);
        assert!(inner.head(&Key::from(INIT)).await.is_err());
        assert_eq!(read_slots(&inner).await.unwrap().len(), 1);
        let reopened = attach_or_init(&inner, &cfg, &env, &winner_keys, None, &repository_options)
            .await
            .unwrap();
        assert_eq!(reopened.id, winner.id);
        // An intent for the published repository itself, or one that another caller
        // wrote, stays.
        let body = b"another intent".to_vec();
        for (id, ours) in [(winner.id, body.as_slice()), (Uuid::new_v4(), &b"ours"[..])] {
            inner
                .put(&Key::from(INIT), PutPayload::from(body.clone()))
                .await
                .unwrap();
            discard_superseded_intent(&inner, &Key::from(INIT), id, ours).await;
            assert!(inner.head(&Key::from(INIT)).await.is_ok());
        }
    })
    .await
    .expect("barrier-controlled initialization did not settle");
}

async fn delayed_initializer_case(pause: Pause) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let delayed = Arc::new(DelayedIntent {
            inner: inner.clone(),
            pause,
            lists: Default::default(),
            entered: Default::default(),
            release: Default::default(),
        });
        let store: Arc<dyn ObjectStore> = delayed.clone();
        let cfg = RepoConfig {
            name: "delayed".into(),
            kind: crate::RepoType::Memory,
            conditional_writes: true,
            ..Default::default()
        };
        let env = OpenEnv::default();
        let options = super::super::tests::options(47);
        let delayed_keys = KeyState::new(options.clone());
        let winner_keys = KeyState::new(options);
        let repository_options = crate::RepositoryOptions::default();
        let (loser, winner) = tokio::join!(
            attach_or_init(&store, &cfg, &env, &delayed_keys, None, &repository_options),
            async {
                delayed.entered.notified().await;
                let winner = attach_or_init(
                    &inner,
                    &cfg,
                    &env,
                    &winner_keys,
                    None,
                    &crate::RepositoryOptions::default(),
                )
                .await
                .unwrap();
                assert!(inner.head(&Key::from(INIT)).await.is_err());
                if matches!(pause, Pause::PrefixValidation) {
                    inner
                        .put(&Key::from("winner-activity"), PutPayload::from("retained"))
                        .await
                        .unwrap();
                }
                delayed.release.notify_one();
                winner
            }
        );
        let loser = loser.unwrap();
        assert_eq!(loser.id, winner.id);
        assert_eq!(read_slots(&inner).await.unwrap().len(), 1);
        assert!(inner.head(&Key::from(INIT)).await.is_err());
        assert_eq!(
            parse_marker(
                &read_bounded(&inner, &layout::marker_key(), MAX_SLOT_BYTES as u64)
                    .await
                    .unwrap()
            )
            .unwrap()
            .id,
            winner.id
        );
    })
    .await
    .expect("barrier-controlled initialization did not settle");
}

#[tokio::test]
async fn published_winner_must_authenticate_before_intent_cleanup() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let cfg = RepoConfig {
        name: "winner-authentication".into(),
        kind: crate::RepoType::Memory,
        conditional_writes: true,
        ..Default::default()
    };
    let env = OpenEnv::default();
    let keys = KeyState::new(super::super::tests::options(48));
    let winner = attach_or_init(
        &store,
        &cfg,
        &env,
        &keys,
        None,
        &crate::RepositoryOptions::default(),
    )
    .await
    .unwrap();
    let marker_before = read_bounded(&store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
        .await
        .unwrap();
    let slot_before = read_slots(&store).await.unwrap();
    let slot_key = slot_key(slot_before[0].id);
    let slot_before = read_bounded(&store, &slot_key, MAX_SLOT_BYTES as u64)
        .await
        .unwrap();
    store
        .put(&Key::from(INIT), PutPayload::from("delayed intent"))
        .await
        .unwrap();
    let wrong = KeyState::new(super::super::tests::options(49));
    let error = published_initialization_winner(&store, &cfg, &env, &wrong, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::WrongRepositoryKey);
    assert!(store.head(&Key::from(INIT)).await.is_ok());
    assert_eq!(
        read_bounded(&store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
            .await
            .unwrap(),
        marker_before
    );
    assert_eq!(
        read_bounded(&store, &slot_key, MAX_SLOT_BYTES as u64)
            .await
            .unwrap(),
        slot_before
    );
    assert_eq!(
        published_initialization_winner(&store, &cfg, &env, &keys, None)
            .await
            .unwrap()
            .unwrap()
            .id,
        winner.id
    );
    assert!(store.head(&Key::from(INIT)).await.is_err());
    assert_eq!(read_slots(&store).await.unwrap().len(), 1);
}

#[tokio::test]
async fn encrypted_initialization_still_refuses_unrelated_prefix() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    store
        .put(&Key::from("unrelated"), PutPayload::from("retained"))
        .await
        .unwrap();
    let cfg = RepoConfig {
        name: "unrelated".into(),
        kind: crate::RepoType::Memory,
        conditional_writes: true,
        ..Default::default()
    };
    let error = attach_or_init(
        &store,
        &cfg,
        &OpenEnv::default(),
        &KeyState::new(super::super::tests::options(50)),
        None,
        &crate::RepositoryOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Code::NotARepository);
    assert!(store.head(&layout::marker_key()).await.is_err());
    assert!(store.head(&Key::from(INIT)).await.is_err());
    assert_eq!(
        read_bounded(&store, &Key::from("unrelated"), MAX_SLOT_BYTES as u64)
            .await
            .unwrap(),
        b"retained"
    );
}

#[tokio::test]
async fn published_winner_refuses_plaintext_and_malformed_markers() {
    for bytes in [
        Marker::new(Uuid::new_v4(), crate::now_rfc3339()).to_bytes(),
        b"{}".to_vec(),
    ] {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        store
            .put(&layout::marker_key(), PutPayload::from(bytes.clone()))
            .await
            .unwrap();
        store
            .put(&Key::from(INIT), PutPayload::from("intent"))
            .await
            .unwrap();
        let cfg = RepoConfig::default();
        let keys = KeyState::new(super::super::tests::options(51));
        assert!(
            published_initialization_winner(&store, &cfg, &OpenEnv::default(), &keys, None)
                .await
                .is_err()
        );
        assert!(store.head(&Key::from(INIT)).await.is_ok());
        assert_eq!(
            read_bounded(&store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
                .await
                .unwrap(),
            bytes
        );
    }
}

#[cfg(all(
    feature = "fs",
    any(target_os = "linux", target_os = "android", target_os = "macos")
))]
#[tokio::test]
async fn filesystem_initializer_cleanup_retries_directory_sync_without_rewriting_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = RepoConfig {
        name: "native".into(),
        kind: crate::RepoType::Fs,
        path: Some(tmp.path().to_str().unwrap().into()),
        conditional_writes: true,
        ..Default::default()
    };
    let options = super::super::tests::options(85);
    let (entered, release) = super::super::manage::local::pause_sync_failure(tmp.path());
    let proposed_cfg = cfg.clone();
    let proposed_options = options.clone();
    let task = tokio::spawn(async move {
        crate::Repository::open_encrypted(&proposed_cfg, &OpenEnv::default(), &proposed_options)
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), entered)
        .await
        .unwrap()
        .unwrap();
    assert!(tmp.path().join(INIT).exists());
    assert!(tmp.path().join(layout::marker_key().as_ref()).exists());
    release.send(()).unwrap();
    assert!(
        task.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("directory sync test failure")
    );
    assert!(tmp.path().join(INIT).exists());
    let repo = Arc::new(
        crate::Repository::open_encrypted(&cfg, &OpenEnv::default(), &options)
            .await
            .unwrap(),
    );
    // Existing-marker open keeps INIT; a competing manager may rotate before
    // the bottom initializer retries its durable cleanup.
    assert!(tmp.path().join(INIT).exists());
    repo.key_rotate(&crate::Ctl::default()).await.unwrap();
    let winner = read_bounded(&repo.store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
        .await
        .unwrap();
    let (entered, release) = super::super::manage::local::pause_sync(tmp.path());
    let task_repo = repo.clone();
    let cleanup = tokio::spawn(async move {
        finalize_initialization(
            &task_repo.store,
            &Key::from(INIT),
            &task_repo.config,
            task_repo.native_root.as_ref(),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), entered)
        .await
        .unwrap()
        .unwrap();
    assert!(tmp.path().join(INIT).exists());
    assert_eq!(
        read_bounded(&repo.store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
            .await
            .unwrap(),
        winner
    );
    release.send(()).unwrap();
    cleanup.await.unwrap().unwrap();
    assert!(!tmp.path().join(INIT).exists());
    assert_eq!(
        read_bounded(&repo.store, &layout::marker_key(), MAX_SLOT_BYTES as u64)
            .await
            .unwrap(),
        winner
    );
    assert_eq!(repo.security().await.unwrap().epoch(), Some(2));
}
use object_store::memory::InMemory;
#[tokio::test]
async fn interrupted_initialization_recovers_every_slot_publication_boundary() {
    for published in 0..=2 {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let mut options = super::super::tests::options(31);
        options
            .keys
            .push(slots::LocalKey::new("recovery", slots::LocalKeySource::File, [32; 32]).unwrap());
        let id = Uuid::new_v4();
        let keys = EpochKeys::new(id, 1, primitive::random_key().unwrap()).unwrap();
        let mut marker = Marker::new(id, crate::now_rfc3339());
        let mut descriptor = Descriptor::new();
        descriptor.sign(&keys).unwrap();
        marker.hash = descriptor.ids.clone();
        marker.encryption = Some(serde_json::to_value(descriptor).unwrap());
        let slots = options
            .keys
            .iter()
            .map(|key| Slot::local(&keys, key, slots::SLOT_FORMAT).unwrap())
            .collect::<Vec<_>>();
        let intent = Intent {
            format: 1,
            kind: "sparkles-repo-initialization".into(),
            marker: marker.clone(),
            slots: slots.clone(),
        };
        store
            .put(
                &Key::from(INIT),
                PutPayload::from(serde_json::to_vec(&intent).unwrap()),
            )
            .await
            .unwrap();
        for slot in slots.iter().take(published) {
            put_slot(&store, slot).await.unwrap();
        }
        let cfg = RepoConfig {
            name: "recover".into(),
            kind: crate::RepoType::Memory,
            conditional_writes: true,
            ..Default::default()
        };
        let env = OpenEnv {
            store: Some(store.clone()),
            ..Default::default()
        };
        let wrong = super::super::tests::options(33);
        assert!(
            attach_or_init(
                &store,
                &cfg,
                &env,
                &KeyState::new(wrong),
                None,
                &crate::RepositoryOptions::default()
            )
            .await
            .is_err()
        );
        assert!(store.head(&layout::marker_key()).await.is_err());
        let recovered = attach_or_init(
            &store,
            &cfg,
            &env,
            &KeyState::new(options.clone()),
            None,
            &crate::RepositoryOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(recovered.id, id);
        assert_eq!(read_slots(&store).await.unwrap().len(), 2);
        assert!(store.head(&Key::from(INIT)).await.is_err());
    }
}
