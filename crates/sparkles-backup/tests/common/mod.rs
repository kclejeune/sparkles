//! Helpers of the repository tests: small databases, sources of closed database
//! directories, repositories on `memory://` and tempdir `fs`, and wrapper stores that
//! inject backend behavior.

#![allow(dead_code)]

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path as Key;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, RenameOptions,
    RenameTargetMode,
};
use sparkles_backup::repo::RequestOp;
use sparkles_backup::{CreateOptions, OpenEnv, RepoConfig, Repository, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{CapturedFile, FileKind, FileSource, LeaseGuard, Store, StoreOptions};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap();
}

/// A persistent database at `dir` with the commits of the acceptance setup: 1 inserts
/// `<urn:a>`, 2 inserts `<urn:b>`, 3 deletes `<urn:a>`. Closed on return.
pub fn make_db(dir: &Path) {
    let s = Store::open(dir, StoreOptions::default()).unwrap();
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }");
    upd(&s, "INSERT DATA { <urn:b> <urn:p> 2 }");
    upd(&s, "DELETE DATA { <urn:a> <urn:p> 1 }");
}

/// Open the database at `dir`, apply `u`, close it.
pub fn commit(dir: &Path, u: &str) {
    let s = Store::open(dir, StoreOptions::default()).unwrap();
    upd(&s, u);
}

/// A backup source for the closed database directory `dir`.
pub fn closed_source(dir: &Path) -> Source {
    Source::from_closed_dir(dir).unwrap()
}

pub fn memory_config(name: &str) -> RepoConfig {
    RepoConfig::from_url(name, "memory://").unwrap()
}

/// A repository over `store` (a shared `InMemory` or a wrapper), no cache directory.
pub async fn open_on(store: Arc<dyn ObjectStore>, cfg: &RepoConfig) -> Repository {
    Repository::open(
        cfg,
        &OpenEnv {
            store: Some(store),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub async fn memory_repo() -> (Repository, Arc<InMemory>) {
    let mem = Arc::new(InMemory::new());
    (open_on(mem.clone(), &memory_config("mem")).await, mem)
}

/// A source of made-up files (not a database: for the upload mechanics only), of a
/// fresh dataset id at commit 1 of `gen-0001`.
pub fn synthetic(files: Vec<(&str, FileKind, Vec<u8>)>) -> Source {
    Source {
        retained: Vec::new(),
        next_ordinal: 1,
        branch: None,
        dataset_id: uuid::Uuid::new_v4(),
        commit: sparkles_core::commit::CommitInfo {
            seq: 1,
            timestamp_ms: 1_790_000_000_000,
            kind: sparkles_core::commit::CommitKind::Update,
            inserted: 1,
            deleted: 0,
            quads: 1,
            generation: 1,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        },
        generation: "gen-0001".into(),
        branches_omitted: 0,
        definitions: Vec::new(),
        index_format: sparkles_core::builder::FORMAT_VERSION,
        index_features: Vec::new(),
        files: files
            .into_iter()
            .map(|(path, kind, bytes)| CapturedFile {
                path: path.to_string(),
                kind,
                len: bytes.len() as u64,
                src: FileSource::Bytes(Arc::from(bytes)),
            })
            .collect(),
        lock_hold: Duration::ZERO,
        lease: LeaseGuard::none(),
        in_memory: false,
    }
}

/// `n` incompressible bytes (xorshift), different for each `seed`.
pub fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

pub fn opts(name: &str, dataset: &str) -> CreateOptions {
    CreateOptions {
        name: name.to_string(),
        dataset_name: dataset.to_string(),
        ..Default::default()
    }
}

/// Counts the objects under `prefix`.
pub async fn count(store: &dyn ObjectStore, prefix: &str) -> usize {
    use futures::TryStreamExt;
    store
        .list(Some(&Key::from(prefix)))
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .len()
}

/// What a [`Faulty`] store does with a put.
pub type PutHook = dyn Fn(&Key, &PutOptions) -> Option<object_store::Error> + Send + Sync;

/// Where to suspend a targeted PUT while the test exercises lease contention.
pub enum WriteStep {
    BeforeWrite,
    GatewayTimeout,
    ShortWrite(Key),
    BeforeRename(Key),
}

pub struct InterruptedPut {
    pub target: Key,
    pub step: WriteStep,
    pub paused: mpsc::UnboundedSender<(Bytes, oneshot::Sender<()>)>,
    pub renames: AtomicUsize,
}

impl InterruptedPut {
    // The test closes the receiver after the first pause. A retried short
    // write still fails at the same offset without pausing again.
    async fn pause(&self, bytes: Bytes) {
        let (resume, wait) = oneshot::channel();
        if self.paused.send((bytes, resume)).is_ok() {
            wait.await.unwrap();
        }
    }
}

/// Fail a prefix listing or an individual deletion.
pub type KeyHook = dyn Fn(&Key) -> Option<object_store::Error> + Send + Sync;
type Backdate = dyn Fn(RequestOp, &Key) -> chrono::Duration + Send + Sync;

#[derive(Clone, Copy)]
pub enum ProbeFault {
    Get,
    Stream,
    LostAck,
    Foreign,
}

/// A store that forwards to `inner`, except that `hook` may fail a put first (the
/// fault-injection wrapper of the backend tests), and conditional creates may be
/// ignored (`ignore_create`: a service without `If-None-Match`) or refused as not
/// implemented (`no_create`: S3 with conditional puts disabled), and "already exists"
/// may be answered as a precondition failure (`precondition`: 412).
pub struct Faulty {
    pub probe_fault: Option<ProbeFault>,
    /// Change only the metadata returned by the selected request.
    pub backdate: Arc<Backdate>,
    pub overwrite_then_conflict: bool,
    pub inner: Arc<dyn ObjectStore>,
    pub hook: Option<Box<PutHook>>,
    pub interrupted_put: Option<InterruptedPut>,
    pub pause_get: Option<(Key, mpsc::UnboundedSender<oneshot::Sender<()>>)>,
    pub retry_delete: bool,
    /// Pause immediately before and after applying a blob delete.
    pub delete_step: Option<mpsc::UnboundedSender<(Key, oneshot::Sender<()>)>>,
    pub before_delete: Option<Arc<KeyHook>>,
    /// may fail a listing
    pub list_hook: Option<Box<KeyHook>>,
    pub ignore_create: bool,
    pub no_create: bool,
    pub precondition: bool,
    /// puts of `backups/*` wait until this many have arrived (two concurrent writers
    /// racing for one name)
    pub manifest_barrier: Option<Arc<tokio::sync::Barrier>>,
}

impl Faulty {
    pub fn new(inner: Arc<dyn ObjectStore>) -> Faulty {
        Faulty {
            inner,
            probe_fault: None,
            backdate: Arc::new(|_, _| chrono::Duration::zero()),
            overwrite_then_conflict: false,
            hook: None,
            interrupted_put: None,
            pause_get: None,
            retry_delete: false,
            delete_step: None,
            before_delete: None,
            list_hook: None,
            ignore_create: false,
            no_create: false,
            precondition: false,
            manifest_barrier: None,
        }
    }
}

impl std::fmt::Display for Faulty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Faulty({})", self.inner)
    }
}

impl std::fmt::Debug for Faulty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Faulty({})", self.inner)
    }
}

pub fn generic(msg: &str) -> object_store::Error {
    object_store::Error::Generic {
        store: "faulty",
        source: msg.to_string().into(),
    }
}

#[async_trait]
impl ObjectStore for Faulty {
    async fn put_opts(
        &self,
        location: &Key,
        payload: PutPayload,
        mut opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if let Some(h) = &self.hook
            && let Some(e) = h(location, &opts)
        {
            return Err(e);
        }
        if let Some(write) = &self.interrupted_put
            && location == &write.target
        {
            let bytes = Bytes::from(payload.clone());
            match &write.step {
                WriteStep::BeforeWrite => write.pause(bytes).await,
                WriteStep::GatewayTimeout => {
                    if !write.paused.is_closed() {
                        assert_eq!(opts.mode, PutMode::Create);
                        write.pause(bytes).await;
                        return Err(generic("504 Gateway Timeout"));
                    }
                }
                WriteStep::ShortWrite(temp) => {
                    let prefix = bytes.slice(..bytes.len() / 2);
                    self.inner.put(temp, prefix.into()).await?;
                    write.pause(bytes).await;
                    return Err(object_store::Error::Generic {
                        store: "faulty",
                        source: std::io::Error::new(std::io::ErrorKind::WriteZero, "short write")
                            .into(),
                    });
                }
                WriteStep::BeforeRename(temp) => {
                    assert_eq!(opts.mode, PutMode::Create);
                    let staged = self.inner.put(temp, bytes.clone().into()).await?;
                    write.pause(bytes).await;
                    self.rename_if_not_exists(temp, location).await?;
                    return Ok(staged);
                }
            }
        }
        if let Some(b) = &self.manifest_barrier
            && location.as_ref().starts_with("backups/")
        {
            b.wait().await;
        }
        if opts.mode == PutMode::Create && location.as_ref().starts_with("probe/") {
            match self.probe_fault {
                Some(ProbeFault::LostAck) => {
                    self.inner.put_opts(location, payload, opts).await?;
                    return Err(generic("503 lost acknowledgement"));
                }
                Some(ProbeFault::Foreign) => {
                    self.inner
                        .put(location, PutPayload::from_static(b"another writer"))
                        .await?;
                }
                _ => {}
            }
        }
        if opts.mode == PutMode::Create {
            if self.no_create {
                return Err(object_store::Error::NotImplemented {
                    operation: "conditional put".into(),
                    implementer: "faulty".into(),
                });
            }
            if self.overwrite_then_conflict && self.inner.head(location).await.is_ok() {
                self.inner.put(location, payload).await?;
                return Err(object_store::Error::Precondition {
                    path: location.to_string(),
                    source: "conflict after overwrite".into(),
                });
            }
            if self.ignore_create {
                opts.mode = PutMode::Overwrite;
            }
        }
        match self.inner.put_opts(location, payload, opts).await {
            Err(object_store::Error::AlreadyExists { path, source }) if self.precondition => {
                Err(object_store::Error::Precondition { path, source })
            }
            r => r,
        }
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
        if let Some((key, paused)) = &self.pause_get
            && key == location
            && !options.head
        {
            let (resume, wait) = oneshot::channel();
            if paused.send(resume).is_ok() {
                wait.await.unwrap();
            }
        }
        let op = if options.head {
            RequestOp::Head
        } else {
            RequestOp::Get
        };
        let mut result = self.inner.get_opts(location, options).await?;
        if location.as_ref().starts_with("probe/") {
            match self.probe_fault {
                Some(ProbeFault::Get) => return Err(generic("503 failed probe GET")),
                Some(ProbeFault::Stream) => {
                    result.payload = object_store::GetResultPayload::Stream(Box::pin(
                        futures::stream::once(async { Err(generic("broken probe stream")) }),
                    ));
                }
                _ => {}
            }
        }
        result.meta.last_modified -= (self.backdate)(op, location);
        Ok(result)
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Key>>,
    ) -> BoxStream<'static, object_store::Result<Key>> {
        if let Some(hook) = self.before_delete.clone() {
            return self.inner.delete_stream(
                locations
                    .map(move |key| {
                        let key = key?;
                        hook(&key).map_or(Ok(key), Err)
                    })
                    .boxed(),
            );
        }
        let Some(tx) = self.delete_step.clone() else {
            return self.inner.delete_stream(locations);
        };
        let retry = self.retry_delete;
        let store = self.inner.clone();
        locations
            .then(move |location| {
                let (tx, store) = (tx.clone(), store.clone());
                async move {
                    let key = location?;
                    let pause = async || {
                        let (resume, wait) = oneshot::channel();
                        if tx.send((key.clone(), resume)).is_ok() {
                            wait.await.unwrap();
                        }
                    };
                    if sparkles_backup::layout::blob_id_of(&key).is_some() {
                        pause().await;
                        store.delete(&key).await?;
                        pause().await;
                        if retry {
                            // Lose the response and retry the identical physical address.
                            store.delete(&key).await?;
                        }
                    } else {
                        store.delete(&key).await?;
                    }
                    Ok(key)
                }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Key>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if let Some(h) = &self.list_hook
            && let Some(e) = prefix.and_then(h)
        {
            return Box::pin(futures::stream::once(async { Err(e) }));
        }
        let backdate = self.backdate.clone();
        Box::pin(self.inner.list(prefix).map(move |result| {
            result.map(|mut meta| {
                meta.last_modified -= backdate(RequestOp::List, &meta.location);
                meta
            })
        }))
    }

    async fn list_with_delimiter(&self, prefix: Option<&Key>) -> object_store::Result<ListResult> {
        let mut result = self.inner.list_with_delimiter(prefix).await?;
        for meta in &mut result.objects {
            meta.last_modified -= (self.backdate)(RequestOp::List, &meta.location);
        }
        Ok(result)
    }

    async fn rename_opts(
        &self,
        from: &Key,
        to: &Key,
        options: RenameOptions,
    ) -> object_store::Result<()> {
        if let Some(write) = &self.interrupted_put {
            write.renames.fetch_add(1, Ordering::Relaxed);
            assert_eq!(to, &write.target);
            assert!(matches!(&write.step, WriteStep::BeforeRename(temp) if temp == from));
            assert_eq!(options.target_mode, RenameTargetMode::Create);
            return Err(object_store::Error::PermissionDenied {
                path: to.to_string(),
                source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "rename denied")
                    .into(),
            });
        }
        self.inner.rename_opts(from, to, options).await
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

/// The reports of an operation, in order.
#[derive(Clone, Default)]
pub struct Reports(std::sync::Arc<std::sync::Mutex<Vec<(f32, String)>>>);

impl Reports {
    pub fn ctl(&self) -> sparkles_backup::Ctl {
        let reports = self.0.clone();
        sparkles_backup::Ctl {
            progress: Some(std::sync::Arc::new(move |p: f32, m: &str| {
                reports.lock().unwrap().push((p, m.to_string()));
            })),
            ..Default::default()
        }
    }

    /// The messages, after a check that the progress never fell.
    pub fn rising(&self) -> Vec<String> {
        let reports = std::mem::take(&mut *self.0.lock().unwrap());
        let mut last = 0.0;
        for (p, m) in &reports {
            assert!(*p >= last - 1e-5, "{p} after {last} at {m:?}: {reports:?}");
            last = *p;
        }
        reports.into_iter().map(|(_, m)| m).collect()
    }
}
