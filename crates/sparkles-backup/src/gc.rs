//! Garbage collection of unreferenced blobs: two-phase mark and sweep.
//!
//! The mark runs under a shared lock, so backups keep being created meanwhile; only the
//! sweep takes the exclusive lock, and it re-lists the manifests first, so a blob that
//! a backup created between the two phases references is never deleted. Blobs younger
//! than the grace period are kept whatever the manifests say: they may belong to a
//! backup still uploading under a lock that went stale, or to a writer that takes no
//! locks. Ages are measured against the storage server's clock (the `last_modified`
//! of GC's own lock object), never this host's.

use crate::cache::version_of;
use crate::error::Result;
use crate::layout::{BACKUPS, BLOBS, PROBE, backup_name_of, blob_id_of, gc_last_key, lock_id_of};
use crate::lock::{self, LockGuard, STALE};
use crate::manifest;
use crate::security::Security;
use crate::{
    BackupError, Code, GcOptions, GcReport, GcRequests, LastGc, LockKind, LockOperation, Manifest,
    Repository,
};
use chrono::{DateTime, Utc};
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path as Key;
use object_store::{ObjectMeta, ObjectStore, ObjectStoreExt, PutMode, PutPayload};
use sparkles_core::task::counted;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Keys per `delete_stream` batch (S3 `DeleteObjects` takes up to 1000).
#[cfg(feature = "s3")]
const DELETE_BATCH: usize = 1000;

/// A test hook run between the mark and the sweep of the repository with this id.
#[cfg(test)]
pub(crate) type Hook = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;
#[cfg(test)]
pub(crate) static BETWEEN_MARK_AND_SWEEP: std::sync::Mutex<Option<HashMap<uuid::Uuid, Hook>>> =
    std::sync::Mutex::new(None);

/// What the mark found.
#[derive(Default)]
struct Mark {
    /// manifests read: name → version (e_tag or last_modified)
    seen: HashMap<String, String>,
    /// blob ids the manifests reference
    referenced: HashSet<String>,
    /// unreferenced blobs past the grace period: key → stored size
    candidates: HashMap<Key, u64>,
    listed: u64,
    stored_bytes: u64,
    kept_young: u64,
    kept_locked: u64,
    delete_failures: u64,
}

impl Mark {
    fn reference(&mut self, m: &Manifest) {
        for f in m.all_files() {
            for b in &f.blobs {
                self.referenced.insert(b.id.clone());
            }
        }
    }
}

/// `1 +` a request per 1000 listed keys (the pages of an S3 listing).
fn list_requests(n: usize) -> u64 {
    1 + (n / 1000) as u64
}

/// Every object under `prefix`.
async fn list_all(store: &dyn ObjectStore, prefix: &str) -> Result<Vec<ObjectMeta>> {
    Ok(store
        .list(Some(&Key::from(prefix)))
        .try_collect::<Vec<_>>()
        .await?)
}

/// `1 blob`, `2 blobs` (progress messages).
fn blobs(n: u64) -> String {
    format!("{n} {}", if n == 1 { "blob" } else { "blobs" })
}

/// Whether an object last written at `modified` is at least `grace` old at `now`.
fn older_than(modified: DateTime<Utc>, now: DateTime<Utc>, grace: Duration) -> bool {
    (now - modified).to_std().is_ok_and(|age| age >= grace)
}

impl Repository {
    /// Collect blobs no manifest references:
    /// 1. **mark** under a shared lock: list `backups/`, read every manifest (cached),
    ///    list `blobs/`; candidates are unreferenced blobs whose `last_modified` is
    ///    older than `o.grace` (younger ones count as `keptYoung`);
    /// 2. **sweep** under an exclusive lock: re-list `backups/`, drop from the
    ///    candidates the blobs of manifests not seen in the mark, retire and delete the rest
    ///    (`delete_stream`, batches of up to 1000), delete stale locks and `probe/`
    ///    leftovers, write `gc/last.json` ([`crate::LastGc`]).
    ///
    /// `o.dry_run` stops before deleting and reports the candidates: `deleted` and
    /// `deletedBytes` are what a real run would delete and `storedBytesAfter` the
    /// projected size; the re-listing then runs under the shared lock, no exclusive
    /// lock is taken, and `gc/last.json` is not written. `409 repository-read-only` on
    /// a read-only repository. A manifest that does not parse stops the collection (its
    /// blobs are unknown): `422 invalid-backup` naming it.
    ///
    /// The keys and key policy of an encrypted repository are checked once under each
    /// lock, before anything is read or deleted, because key slots can change between the
    /// two phases. [`GcReport::requests`] excludes these requests, lock traffic and
    /// writes of retirement markers.
    pub async fn gc(&self, o: &GcOptions) -> Result<GcReport> {
        if self.readonly() {
            return Err(BackupError::new(
                Code::RepositoryReadOnly,
                format!("repository {} is read-only", self.config.name),
            ));
        }
        let t0 = Instant::now();
        let mut req = GcRequests::default();
        let mut wait = Duration::ZERO;

        let tl = Instant::now();
        let shared = lock::acquire(self, LockKind::Shared, LockOperation::Gc, &o.ctl).await?;
        wait += tl.elapsed();
        let now = shared.server_time().unwrap_or_else(Utc::now);
        let marked = async {
            let security = self.security().await?;
            let mark = self.mark(o, now, &mut req, &security).await?;
            Ok::<_, BackupError>((security, mark))
        }
        .await;
        let (security, mut mark) = match marked {
            Ok(marked) => marked,
            Err(e) => {
                let _ = shared.release().await;
                return Err(e);
            }
        };
        if o.dry_run {
            let r = self.preview_gc(o, &mut mark, &mut req, &security).await;
            let _ = shared.release().await;
            let (deleted, bytes) = r?;
            return Ok(report(o, &mark, &req, bytes, deleted, t0, wait));
        }
        let _ = shared.release().await;

        #[cfg(test)]
        {
            let hook = BETWEEN_MARK_AND_SWEEP
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|h| h.remove(&self.id()));
            if let Some(h) = hook {
                h().await;
            }
        }

        o.ctl.check()?;
        let tl = Instant::now();
        let exclusive = lock::acquire(self, LockKind::Exclusive, LockOperation::Gc, &o.ctl).await?;
        wait += tl.elapsed();
        let r = self
            .sweep(o, &mut mark, &mut req, &exclusive, t0, wait)
            .await;
        let _ = exclusive.release().await;
        r
    }

    async fn preview_gc(
        &self,
        o: &GcOptions,
        mark: &mut Mark,
        req: &mut GcRequests,
        security: &Security,
    ) -> Result<(u64, u64)> {
        self.relist(mark, req, security).await?;
        #[cfg(feature = "s3")]
        if self.has_object_lock() {
            let (deleted, bytes, failure) = self.sweep_object_lock(o, mark, req, None).await?;
            if let Some(failure) = failure {
                return Err(failure);
            }
            return Ok((deleted, bytes));
        }
        let _ = o;
        Ok((mark.candidates.len() as u64, mark.candidates.values().sum()))
    }

    #[cfg(feature = "s3")]
    async fn sweep_object_lock(
        &self,
        o: &GcOptions,
        mark: &mut Mark,
        req: &mut GcRequests,
        guard: Option<&LockGuard>,
    ) -> Result<(u64, u64, Option<BackupError>)> {
        use crate::storage::DeleteOutcome;

        let mut results = futures::stream::iter(&mark.candidates)
            .map(|(key, size)| async move {
                o.ctl.check()?;
                let mut requests = GcRequests::default();
                let result = self
                    .delete_locked_object(key, o.dry_run, &mut requests, guard)
                    .await;
                Ok::<_, BackupError>((key, size, requests, result))
            })
            .buffer_unordered(self.config.concurrency());
        let mut deleted = 0;
        let mut bytes = 0;
        let mut failure = None;
        while let Some((key, size, requests, result)) = results.try_next().await? {
            req.head += requests.head;
            req.delete += requests.delete;
            match result {
                Ok(DeleteOutcome::Eligible | DeleteOutcome::Deleted) => {
                    deleted += 1;
                    bytes += size;
                }
                Ok(DeleteOutcome::Retained) => mark.kept_locked += 1,
                Ok(DeleteOutcome::Missing) => {}
                Err(e) if e.code() == Code::RepositoryLocked => return Err(e),
                Err(e) => {
                    mark.delete_failures += 1;
                    failure.get_or_insert_with(|| e.with("object", key.as_ref()));
                }
            }
        }
        Ok((deleted, bytes, failure))
    }

    /// The mark: every manifest's blobs, and the unreferenced blobs older than the
    /// grace period at the storage server's `now`.
    async fn mark(
        &self,
        o: &GcOptions,
        now: DateTime<Utc>,
        req: &mut GcRequests,
        security: &Security,
    ) -> Result<Mark> {
        let mut mark = Mark::default();
        o.ctl.report(0.05, "reading manifests");
        self.read_new_manifests(&mut mark, req, security).await?;
        o.ctl.check()?;
        o.ctl.report(0.4, "listing blobs");
        let blobs = list_all(self.store.as_ref(), BLOBS).await?;
        req.list += list_requests(blobs.len());
        for b in blobs {
            let Some(id) = blob_id_of(&b.location) else {
                continue;
            };
            mark.listed += 1;
            mark.stored_bytes += b.size;
            if mark.referenced.contains(id) {
                continue;
            }
            if older_than(b.last_modified, now, o.grace) {
                mark.candidates.insert(b.location, b.size);
            } else {
                mark.kept_young += 1;
            }
        }
        Ok(mark)
    }

    /// Read the manifests under `backups/` that `mark` has not seen (at their current
    /// version), adding their blobs to the referenced set.
    async fn read_new_manifests(
        &self,
        mark: &mut Mark,
        req: &mut GcRequests,
        security: &Security,
    ) -> Result<Vec<String>> {
        let listed = list_all(self.store.as_ref(), BACKUPS).await?;
        req.list += list_requests(listed.len());
        let todo: Vec<(String, ObjectMeta)> = listed
            .into_iter()
            .filter_map(|meta| {
                let name = backup_name_of(&meta.location)?.to_string();
                (mark.seen.get(&name) != Some(&version_of(&meta))).then_some((name, meta))
            })
            .collect();
        let read: Vec<Option<(String, String, Manifest, bool)>> = futures::stream::iter(todo)
            .map(|(name, meta)| async move {
                match manifest::fetch_with_security(self, &name, Some(&meta), security).await {
                    Ok((m, meta, fetched)) => Ok(Some((name, version_of(&meta), m, fetched))),
                    // deleted since the listing
                    Err(e) if e.code() == Code::NoSuchBackup => Ok(None),
                    Err(e) if e.code() == Code::InvalidBackup => Err(BackupError::new(
                        Code::InvalidBackup,
                        format!(
                            "backup {name}: {}; garbage collection needs every manifest \
                             (delete it or restore a valid copy)",
                            e.message()
                        ),
                    )
                    .with("backup", name.as_str())),
                    Err(e) => Err(e),
                }
            })
            .buffer_unordered(self.config.concurrency())
            .try_collect()
            .await?;
        let mut names = Vec::new();
        for (name, version, m, fetched) in read.into_iter().flatten() {
            if fetched {
                req.get += 1;
            }
            mark.reference(&m);
            mark.seen.insert(name.clone(), version);
            names.push(name);
        }
        Ok(names)
    }

    /// Re-list the manifests and keep the blobs of those created since the mark.
    async fn relist(
        &self,
        mark: &mut Mark,
        req: &mut GcRequests,
        security: &Security,
    ) -> Result<()> {
        // The order is essential. If cleanup wins the race with GET or LIST,
        // the publication is resolved before we list visible manifests.
        // If the PUT is still pending, its claim pins all of its addresses.
        let claims = manifest::publication_claims(self).await?;
        req.list += list_requests(claims.len());
        for claim in claims {
            req.get += 1;
            if let Some(m) = manifest::read_claim(self, &claim.location, security).await? {
                mark.reference(&m);
            }
        }
        let new = self.read_new_manifests(mark, req, security).await?;
        if !new.is_empty() {
            tracing::info!(
                target: "sparkles::backup",
                repository = %self.config.name,
                backups = ?new,
                "backups created during garbage collection keep their blobs"
            );
        }
        let referenced = &mark.referenced;
        mark.candidates
            .retain(|k, _| blob_id_of(k).is_none_or(|id| !referenced.contains(id)));
        Ok(())
    }

    async fn sweep(
        &self,
        o: &GcOptions,
        mark: &mut Mark,
        req: &mut GcRequests,
        lock: &LockGuard,
        t0: Instant,
        wait: Duration,
    ) -> Result<GcReport> {
        o.ctl.report(0.6, "re-reading manifests");
        let security = self.security().await?;
        self.relist(mark, req, &security).await?;
        #[cfg(feature = "s3")]
        let versioned = self.has_object_lock();
        #[cfg(not(feature = "s3"))]
        let versioned = false;
        let (deleted, deleted_bytes, failure) = if versioned {
            #[cfg(feature = "s3")]
            {
                self.sweep_object_lock(o, mark, req, Some(lock)).await?
            }
            #[cfg(not(feature = "s3"))]
            unreachable!("the build has no S3 support")
        } else {
            let (deleted, bytes) = self.sweep_unversioned(o, mark, req, lock).await?;
            (deleted, bytes, None::<BackupError>)
        };

        // leftovers of other operations: stale locks and connection-test probes
        let now = lock.server_time().unwrap_or_else(Utc::now);
        lock.check_live().await?;
        let locks = lock::list_locks(self.store.as_ref()).await?;
        req.list += 1;
        let probes = list_all(self.store.as_ref(), PROBE).await?;
        req.list += 1;
        let stale = locks
            .into_iter()
            .filter(|m| {
                lock_id_of(&m.location).is_some_and(|id| Some(id) != lock.id())
                    && lock::is_stale(m.last_modified, now)
            })
            .chain(
                probes
                    .into_iter()
                    .filter(|m| older_than(m.last_modified, now, STALE)),
            );
        for m in stale {
            lock.check_live().await?;
            req.delete += 1;
            match self.store.delete(&m.location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }

        lock.check_live().await?;
        let rep = report(o, mark, req, deleted_bytes, deleted, t0, wait);
        let last = LastGc {
            report: rep.clone(),
            finished: crate::now_rfc3339(),
        };
        self.store
            .put_opts(
                &gc_last_key(),
                PutPayload::from(serde_json::to_vec_pretty(&last).expect("a report serializes")),
                PutMode::Overwrite.into(),
            )
            .await?;
        tracing::info!(
            target: "sparkles::backup",
            repository = %self.config.name,
            deleted,
            deleted_bytes,
            kept_young = rep.kept_young,
            "garbage collection finished"
        );
        if let Some(failure) = failure {
            return Err(failure.with(
                "gc",
                serde_json::to_value(&rep).expect("a report serializes"),
            ));
        }
        o.ctl.report(1.0, &format!("deleted {}", blobs(deleted)));
        Ok(rep)
    }

    // A DELETE can still take effect after the last lease check, even after a
    // successful response (transport retries). Permanently retire its address
    // first. A subsequent shared lease then sees the marker before any reuse.
    pub(crate) async fn retire_blob(&self, key: &Key) -> Result<()> {
        let id = blob_id_of(key).expect("GC selected a blob");
        let (digest, n) = crate::layout::blob_address(id).expect("validated address");
        let marker = Key::from(format!("gc/retired/{digest}/v1.{n}"));
        self.store.put(&marker, PutPayload::default()).await?;
        Ok(())
    }

    pub(crate) async fn writable_blob_id(&self, digest: String) -> Result<String> {
        let prefix = Key::from(format!("gc/retired/{digest}"));
        let mut markers = self.store.list(Some(&prefix));
        let mut next = 0;
        while let Some(marker) = markers.try_next().await? {
            let n = marker
                .location
                .as_ref()
                .strip_prefix(prefix.as_ref())
                .and_then(|s| s.strip_prefix("/v1."))
                .and_then(crate::layout::generation_number)
                .and_then(|n| n.checked_add(1))
                .filter(|_| marker.size == 0)
                .ok_or_else(|| {
                    BackupError::new(
                        Code::IncompatibleFormat,
                        format!("unsupported blob retirement marker {}", marker.location),
                    )
                })?;
            next = next.max(n);
        }
        Ok(if next == 0 {
            digest
        } else {
            format!("{digest}.v1.{next}")
        })
    }

    async fn sweep_unversioned(
        &self,
        o: &GcOptions,
        mark: &Mark,
        req: &mut GcRequests,
        lock: &LockGuard,
    ) -> Result<(u64, u64)> {
        let mut keys: Vec<Key> = mark.candidates.keys().cloned().collect();
        keys.sort();
        let total = keys.len().max(1);
        let (mut deleted, mut deleted_bytes) = (0u64, 0u64);
        // Only S3 bulk delete sends the entire batch as one request. Other
        // streams may start another delete each time they are polled, well
        // after the lease expired and another backup reused the next key.
        #[cfg(feature = "s3")]
        let batch_size = if self.s3_controls.as_ref().is_some_and(|s| s.bulk_delete) {
            DELETE_BATCH
        } else {
            1
        };
        #[cfg(not(feature = "s3"))]
        let batch_size = 1;
        for (i, batch) in keys.chunks(batch_size).enumerate() {
            o.ctl.check()?;
            lock.check_live().await?;
            futures::stream::iter(batch.iter().map(Ok))
                .try_for_each_concurrent(self.config.concurrency(), |key| self.retire_blob(key))
                .await?;
            lock.check_live().await?;
            req.delete += 1;
            let input = futures::stream::iter(batch.to_vec()).map(Ok).boxed();
            let mut out = self.store.delete_stream(input);
            while let Some(r) = out.next().await {
                match r {
                    Ok(k) => {
                        deleted += 1;
                        deleted_bytes += mark.candidates.get(&k).copied().unwrap_or(0);
                    }
                    Err(object_store::Error::NotFound { .. }) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let done = (i * batch_size + batch.len()) as f32 / total as f32;
            o.ctl.report(
                0.65 + 0.25 * done,
                &counted("deleting", deleted, total as u64, "blobs"),
            );
        }

        Ok((deleted, deleted_bytes))
    }

    /// The report of the last garbage collection (`gc/last.json`), if one ran.
    pub async fn last_gc(&self) -> Result<Option<LastGc>> {
        match self.store.get(&gc_last_key()).await {
            Ok(g) => {
                let b = g.bytes().await?;
                Ok(serde_json::from_slice(&b).ok())
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

fn report(
    o: &GcOptions,
    mark: &Mark,
    req: &GcRequests,
    deleted_bytes: u64,
    deleted: u64,
    t0: Instant,
    wait: Duration,
) -> GcReport {
    GcReport {
        dry_run: o.dry_run,
        manifests: mark.seen.len() as u64,
        referenced_blobs: mark.referenced.len() as u64,
        listed_blobs: mark.listed,
        candidates: mark.candidates.len() as u64,
        deleted,
        deleted_bytes,
        kept_young: mark.kept_young,
        kept_locked: mark.kept_locked,
        delete_failures: mark.delete_failures,
        stored_bytes_after: mark.stored_bytes.saturating_sub(deleted_bytes),
        requests: *req,
        millis: t0.elapsed().as_millis() as u64,
        lock_wait_millis: wait.as_millis() as u64,
    }
}

#[cfg(test)]
mod tests;
