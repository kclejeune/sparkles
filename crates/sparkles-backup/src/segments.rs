//! The S3 backend of the tiered segments of `sparkles_core::store::tier`.
//!
//! Every object is written once with a conditional create and read back by the version the
//! service gave it, so the bucket needs versioning. This backend lists nothing and deletes
//! nothing. Retention belongs to the bucket: a policy that denies `DeleteObjectVersion` and
//! no lifecycle rule that expires current or noncurrent versions under the prefix.

use crate::error::{redact_bodies, redact_urls};
use crate::repo::{is_already_exists, is_not_found, prefixed, s3_builder};
use crate::storage::Controls;
use crate::types::{RepoConfig, RepoType};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::aws::AmazonS3ConfigKey;
use object_store::path::Path;
use object_store::{ClientConfigKey, GetOptions, GetResult, ObjectStore, PutMode, PutPayload};
use sparkles_core::store::tier::SegmentBackend;
use sparkles_core::task::Cancellation;
use sparkles_core::{Error, Result};
use std::future::Future;
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use uuid::Uuid;

/// S3 accepts at most this much in one conditional PUT.
const MAX_PUT: u64 = 5 << 30;
/// The pieces a body is buffered in, so that a large one needs no single allocation.
const PIECE: u64 = 1 << 20;
/// One request, including the upload of its whole body. A download that hits the limit
/// resumes where it stopped.
const REQUEST_TIMEOUT: &str = "300s";
/// How often a waiting request looks at its cancellation.
const POLL: Duration = Duration::from_millis(20);

/// Versioned objects under `s3://bucket/prefix`, for one backend UUID.
pub struct S3SegmentBackend(Arc<Inner>);

struct Inner {
    id: Uuid,
    config: RepoConfig,
    client: Mutex<Option<Arc<dyn ObjectStore>>>,
    permits: Arc<tokio::sync::Semaphore>,
    /// `None` only while dropping.
    runtime: Option<tokio::runtime::Runtime>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The last reference can go away on an async thread, where a blocking shutdown
        // panics.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl std::fmt::Debug for S3SegmentBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3SegmentBackend")
            .field("id", &self.0.id)
            .field("location", &self.0.config.location())
            .finish_non_exhaustive()
    }
}

fn unavailable(e: &object_store::Error) -> Error {
    Error::Io(std::io::Error::other(format!(
        "segment backend: {}",
        redact_bodies(&redact_urls(&e.to_string()))
    )))
}

/// Whether new credentials could change the answer.
fn stale_credentials(e: &object_store::Error) -> bool {
    matches!(
        e,
        object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. }
    ) || e.to_string().contains("ExpiredToken")
}

/// The version of an object, which an unversioned bucket does not give.
fn version(found: Option<String>) -> Result<String> {
    found
        .filter(|v| !v.is_empty() && v != "null")
        .ok_or_else(|| Error::invalid("the bucket of the segment tier does not version objects"))
}

async fn unless_cancelled<T>(
    cancel: Option<&Cancellation>,
    work: impl Future<Output = T>,
) -> Result<T> {
    let Some(cancel) = cancel else {
        return Ok(work.await);
    };
    tokio::pin!(work);
    loop {
        cancel.check()?;
        if let Ok(value) = tokio::time::timeout(POLL, &mut work).await {
            return Ok(value);
        }
    }
}

fn build(config: &RepoConfig) -> crate::Result<Arc<dyn ObjectStore>> {
    let builder = s3_builder(config, None)?.with_config(
        AmazonS3ConfigKey::Client(ClientConfigKey::Timeout),
        REQUEST_TIMEOUT,
    );
    let (store, _) = Controls::build(builder, config.concurrency())?;
    Ok(prefixed(Arc::new(store), config.prefix.as_deref()))
}

impl S3SegmentBackend {
    /// Check the settings without reading credentials or contacting the service.
    pub fn validate(id: Uuid, config: &RepoConfig) -> crate::Result<()> {
        let invalid = |message: &str| {
            Err(crate::BackupError::new(
                crate::Code::InvalidConfig,
                message.to_string(),
            ))
        };
        if id.is_nil() {
            return invalid("id: required, and not the nil UUID");
        }
        if config.kind != RepoType::S3 {
            return invalid("type: a segment tier needs an s3 backend");
        }
        if !config.conditional_writes || config.readonly {
            return invalid("a segment tier needs conditional writes and a writable prefix");
        }
        config.validate(&[])
    }

    /// [`validate`](Self::validate) the settings and read the credentials without contacting
    /// the service. `id` names the namespace and is recorded in every receipt, so it must
    /// stay the same for as long as a dataset refers to the prefix.
    pub fn open(id: Uuid, config: &RepoConfig) -> crate::Result<Self> {
        Self::validate(id, config)?;
        let client = build(config)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("sparkles-segment-io")
            .enable_all()
            .build()
            .map_err(|e| crate::BackupError::internal(format!("segment backend runtime: {e}")))?;
        Ok(Self(Arc::new(Inner {
            id,
            config: config.clone(),
            client: Mutex::new(Some(client)),
            permits: Arc::new(tokio::sync::Semaphore::new(config.concurrency())),
            runtime: Some(runtime),
        })))
    }

    /// `s3://bucket/prefix`.
    pub fn location(&self) -> String {
        self.0.config.location()
    }
}

impl Inner {
    fn block_on<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime
            .as_ref()
            .expect("the runtime lives as long as the backend")
            .block_on(work)
    }

    fn client(&self) -> Result<Arc<dyn ObjectStore>> {
        let mut client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(client) = &*client {
            return Ok(client.clone());
        }
        let new = build(&self.config)
            .map_err(|e| Error::Io(std::io::Error::other(format!("segment backend: {e}"))))?;
        *client = Some(new.clone());
        Ok(new)
    }

    /// Run one request, and once more with freshly read credentials when the service
    /// refuses the current ones. A credentials file can change while the server runs.
    async fn request<T, F: Future<Output = object_store::Result<T>>>(
        &self,
        send: impl Fn(Arc<dyn ObjectStore>) -> F,
    ) -> Result<object_store::Result<T>> {
        let answer = send(self.client()?).await;
        if !answer.as_ref().is_err_and(stale_credentials) {
            return Ok(answer);
        }
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(send(self.client()?).await)
    }

    async fn permit(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.permits
            .clone()
            .acquire_owned()
            .await
            .expect("the semaphore is never closed")
    }

    async fn create(&self, path: &Path, bytes: u64, payload: PutPayload) -> Result<String> {
        let _permit = self.permit().await;
        let put = self
            .request(|store| {
                let payload = payload.clone();
                async move { store.put_opts(path, payload, PutMode::Create.into()).await }
            })
            .await?;
        match put {
            Ok(put) => return version(put.version),
            Err(e) if is_already_exists(&e) => {}
            Err(e) => return Err(unavailable(&e)),
        }
        // An earlier attempt wrote the key, or a retry of this one whose answer was lost.
        // The caller reads the version back and compares every byte.
        let head = self
            .request(|store| async move {
                let options = GetOptions {
                    head: true,
                    ..Default::default()
                };
                store.get_opts(path, options).await
            })
            .await?
            .map_err(|e| unavailable(&e))?;
        if head.meta.size != bytes {
            return Err(Error::Corrupt(
                "a segment object has another length than its key".into(),
            ));
        }
        version(head.meta.version)
    }

    async fn open(&self, path: &Path, wanted: &str) -> Result<GetResult> {
        let found = self
            .request(|store| async move {
                let options = GetOptions {
                    version: Some(wanted.to_string()),
                    ..Default::default()
                };
                store.get_opts(path, options).await
            })
            .await?
            .map_err(|e| {
                if is_not_found(&e) {
                    Error::Corrupt("a segment object version is missing from its bucket".into())
                } else {
                    unavailable(&e)
                }
            })?;
        // A service without versions answers with the current object.
        if found.meta.version.as_deref() != Some(wanted) {
            return Err(Error::Corrupt(
                "the segment backend returned another object version".into(),
            ));
        }
        Ok(found)
    }
}

/// The body of one version, read on the caller's thread.
struct Body {
    inner: Arc<Inner>,
    stream: BoxStream<'static, object_store::Result<Bytes>>,
    rest: Bytes,
    cancel: Option<Cancellation>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.rest.is_empty() && !buf.is_empty() {
            let next = unless_cancelled(self.cancel.as_ref(), self.stream.next());
            match self.inner.block_on(next).map_err(std::io::Error::other)? {
                Some(piece) => {
                    self.rest = piece.map_err(|e| std::io::Error::other(unavailable(&e)))?;
                }
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.rest.len());
        buf[..n].copy_from_slice(&self.rest.split_to(n));
        Ok(n)
    }
}

impl S3SegmentBackend {
    fn body(
        &self,
        key: &str,
        version: &str,
        cancel: Option<Cancellation>,
    ) -> Result<Box<dyn Read + Send>> {
        let path = path(key)?;
        let inner = self.0.clone();
        let open = async {
            let permit = inner.permit().await;
            Ok::<_, Error>((permit, inner.open(&path, version).await?))
        };
        let (permit, found) = inner.block_on(unless_cancelled(cancel.as_ref(), open))??;
        Ok(Box::new(Body {
            stream: found.into_stream(),
            rest: Bytes::new(),
            cancel,
            _permit: permit,
            inner,
        }))
    }

    /// The whole body is in memory during the request, since a conditional create takes
    /// one PUT. The number of transfers at a time bounds that memory. Dropping the
    /// request on a cancellation closes its connection, and the service may still have
    /// taken the object, which the next create of the key finds.
    fn put(
        &self,
        key: &str,
        bytes: u64,
        body: &mut dyn Read,
        cancel: Option<&Cancellation>,
    ) -> Result<String> {
        let path = path(key)?;
        if bytes > MAX_PUT {
            return Err(Error::Unsupported(format!(
                "a range of {bytes} bytes is above the 5 GiB limit of one S3 PUT"
            )));
        }
        let mut pieces = Vec::new();
        let mut left = bytes;
        while left != 0 {
            let mut piece = vec![0; left.min(PIECE) as usize];
            body.read_exact(&mut piece)?;
            left -= piece.len() as u64;
            pieces.push(Bytes::from(piece));
        }
        if body.read(&mut [0])? != 0 {
            return Err(Error::invalid("a segment body is longer than declared"));
        }
        let payload = pieces.into_iter().collect::<PutPayload>();
        let create = self.0.create(&path, bytes, payload);
        self.0.block_on(unless_cancelled(cancel, create))?
    }
}

fn path(key: &str) -> Result<Path> {
    Path::parse(key).map_err(|_| Error::invalid("invalid segment object key"))
}

impl SegmentBackend for S3SegmentBackend {
    fn id(&self) -> Uuid {
        self.0.id
    }

    fn create(&self, key: &str, bytes: u64, body: &mut dyn Read) -> Result<String> {
        self.put(key, bytes, body, None)
    }

    fn create_cancellable(
        &self,
        key: &str,
        bytes: u64,
        body: &mut dyn Read,
        cancel: &Cancellation,
    ) -> Result<String> {
        self.put(key, bytes, body, Some(cancel))
    }

    fn get(&self, key: &str, version: &str) -> Result<Box<dyn Read + Send>> {
        self.body(key, version, None)
    }

    fn get_cancellable(
        &self,
        key: &str,
        version: &str,
        cancel: &Cancellation,
    ) -> Result<Box<dyn Read + Send>> {
        self.body(key, version, Some(cancel.clone()))
    }
}
