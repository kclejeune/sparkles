//! A directory of named datasets, with an exclusive registry lock.
//!
//! Dataset names are aliases for their UUIDs. Branches belong to each dataset and
//! never enter the catalog namespace. A catalog is cheap to clone and shares its
//! stores, reservations and lock with every clone.

use self::delete_fs::RecoveryDir;
use crate::store::caches::{CacheSizes, SharedCaches};
use crate::store::{ProcessLock, Store, StoreOptions};
use crate::{Dataset, DatasetOptions, Error, Result};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

mod delete;
mod delete_fs;
mod gate;
mod idle;
#[cfg(test)]
mod lifecycle_tests;
#[doc(hidden)]
pub mod recovery;
mod registry_io;
mod rename;
mod restore;
#[cfg(test)]
mod source_tests;
pub use restore::RESTORE_PREFIX;
mod swap;

/// How long a rename or delete waits for a views round of the dataset in progress to
/// end. A views worker holds its dataset only during a round, and a round can start at
/// any time, as the first round of a new dataset does. The catalog keeps the workers out
/// of rounds from its check for other handles until the close is over, so that only
/// real handles refuse the change. It holds the registry's management lock meanwhile.
pub(crate) const WORKER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Pause the views workers of `runtimes`, waiting until `until` for rounds in progress.
/// `None` when a round outlasts it.
fn pause_workers(
    runtimes: &[Arc<crate::incr::Runtime>],
    until: std::time::Instant,
) -> Option<Vec<crate::incr::WorkerPause<'_>>> {
    runtimes.iter().map(|r| r.pause_worker(until)).collect()
}

/// How a catalog sizes the caches of its datasets (spec X08 §3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogCaches {
    /// One set of caches for all datasets, sized by the `cache_bytes`,
    /// `result_cache_bytes`, `service_cache_bytes` and `history_cache_bytes` of the
    /// dataset options the catalog is created with.
    #[default]
    FromStore,
    /// One set of caches for all datasets, of these sizes.
    Sizes(CacheSizes),
    /// Each dataset sizes its own caches by its store options, so memory grows with the
    /// number of datasets.
    PerDataset,
}

/// The memory a catalog's datasets share.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryOptions {
    pub caches: CatalogCaches,
    /// The bytes the estimated memory of all the catalog's queries and updates may
    /// reach together (the query memory pool, spec X08 §4). `None` inherits
    /// `dataset.pool` when supplied and otherwise leaves pooling off. A query that the pool cannot cover fails with
    /// [`BudgetKind::ServerMemory`](crate::BudgetKind).
    pub pool_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogOptions {
    pub dataset: DatasetOptions,
    pub memory: MemoryOptions,
}
impl From<StoreOptions> for CatalogOptions {
    fn from(store: StoreOptions) -> Self {
        Self {
            dataset: store.into(),
            memory: MemoryOptions::default(),
        }
    }
}

impl CatalogOptions {
    fn pool(&self) -> Option<Arc<crate::sparql::pool::QueryPool>> {
        self.memory
            .pool_bytes
            .map(crate::sparql::pool::QueryPool::new)
            .or_else(|| self.dataset.pool.clone())
    }

    /// The caches the catalog's datasets share, if any.
    fn shared_caches(&self) -> Option<SharedCaches> {
        let store = &self.dataset.store;
        if store.shared.is_some() {
            return None;
        }
        let sizes = match self.memory.caches {
            CatalogCaches::PerDataset => return None,
            CatalogCaches::Sizes(s) => s,
            CatalogCaches::FromStore => CacheSizes {
                blocks: store.cache_bytes,
                results: store.result_cache_bytes,
                service: store.service_cache_bytes,
                history: store.history_cache_bytes,
            },
        };
        let caches = SharedCaches::new(sizes);
        if self.memory.pool_bytes.is_none()
            && let Some(pool) = &self.dataset.pool
        {
            caches.bind_pool(pool);
        }
        Some(caches)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatasetKind {
    Persistent,
    #[serde(rename = "mem")]
    Memory,
}
impl DatasetKind {
    /// Compatibility alias for `DbType::Mem` in `sparkles-http`/`sparkles-runtime` (Lane S5).
    #[doc(hidden)]
    #[allow(non_upper_case_globals)]
    pub const Mem: Self = Self::Memory;
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DatasetInfo {
    pub name: String,
    pub id: Uuid,
    pub kind: DatasetKind,
    pub path: Option<PathBuf>,
    pub attached: bool,
    pub reserved_by: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CreateDataset {
    pub kind: DatasetKind,
    pub geo: Option<crate::geo::config::GeoConfig>,
}
impl Default for CreateDataset {
    fn default() -> Self {
        Self {
            kind: DatasetKind::Persistent,
            geo: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Attach {
    Memory,
    Directory(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReservationKind {
    Clone,
    Restore,
}

struct Entry {
    dataset: Dataset,
    kind: DatasetKind,
    attached: bool,
    revision: Option<Uuid>,
}
/// The catalog's registry of datasets in the data directory. Its `format` member
/// ([`sparkles_core::formats::CATALOG`]) is added on write and checked on read.
pub const CONFIG_FILE: &str = "config.json";

#[derive(Serialize, Deserialize, Default)]
struct Registry<R = crate::reasoning::ReasoningRecord> {
    datasets: Vec<RegistryEntry<R>>,
    #[serde(
        default,
        rename = "deletedOrigins",
        skip_serializing_if = "DeletedOrigins::is_empty"
    )]
    deleted: DeletedOrigins,
}

/// Optional, independently versioned proof of completed managed deletes. It is
/// replaced and synced with the registry row removal. Losing this index (e.g.
/// through an older writer) only keeps holds longer.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeletedOrigins {
    format: u32,
    ids: BTreeSet<Uuid>,
}

impl Default for DeletedOrigins {
    fn default() -> Self {
        Self {
            format: 1,
            ids: BTreeSet::new(),
        }
    }
}

impl DeletedOrigins {
    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}
#[derive(Serialize, Deserialize)]
struct RegistryEntry<R = crate::reasoning::ReasoningRecord> {
    name: String,
    #[serde(rename = "type")]
    kind: DatasetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<Uuid>,
    reasoning: Option<R>,
}

/// What `config.json` keeps for a persistent dataset whose store is closed while the
/// catalog works on its directory, so that saves made meanwhile keep it registered.
#[derive(Clone)]
struct Detached {
    // A fresh admission epoch for each intentional, recoverable idle close.
    lazy: Option<Uuid>,
    id: Option<Uuid>,
    revision: Option<Uuid>,
    reasoning: DetachedReasoning,
}

/// A row left closed by deferred startup already has a durable record in the
/// registry. Keep only its location until a legacy root needs that fallback.
#[derive(Clone)]
enum DetachedReasoning {
    Registry(RegistryRecord),
    Current(Option<Arc<crate::reasoning::ReasoningRecord>>),
}

/// A slice of the registry file opened at startup. Atomic saves can replace
/// its directory entry while a deferred dataset still needs the original bytes.
#[derive(Clone)]
struct RegistryRecord {
    file: Arc<Mutex<File>>,
    offset: u64,
    len: u64,
}

#[cfg(test)]
thread_local! { static SPAN_DECODE_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

enum SavedRecord {
    Open(Arc<crate::dataset::RecordedReasoning>),
    Closed(DetachedReasoning),
}

impl DetachedReasoning {
    fn read(&self) -> Result<Option<crate::reasoning::ReasoningRecord>> {
        match self {
            Self::Current(record) => Ok(record.as_deref().cloned()),
            Self::Registry(record) => {
                #[cfg(test)]
                SPAN_DECODE_BYTES.set(SPAN_DECODE_BYTES.get() + record.len);
                let mut file = record.file.lock();
                file.seek(SeekFrom::Start(record.offset))?;
                let reader = BufReader::new((&mut *file).take(record.len));
                serde_json::from_reader(reader)
                    .map(Some)
                    .map_err(|e| Error::Corrupt(format!("{CONFIG_FILE}: {e}")))
            }
        }
    }
}

impl From<Option<crate::reasoning::ReasoningRecord>> for DetachedReasoning {
    fn from(record: Option<crate::reasoning::ReasoningRecord>) -> Self {
        Self::Current(record.map(Arc::new))
    }
}

/// Why a registered dataset is closed: the message, which names paths, and a stable
/// kebab-case kind (`unsupported-format`, `missing` for a root without its directory or
/// CURRENT file, `corrupt`, `io`, `locked`, `invalid`, `recovery` or `error`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Refusal {
    pub message: String,
    pub kind: &'static str,
}

/// The [`Refusal::kind`] of an error that kept a dataset from opening.
fn failure_kind(e: &Error) -> &'static str {
    match e {
        Error::Unsupported(_) => "unsupported-format",
        Error::Corrupt(_) => "corrupt",
        Error::Io(_) => "io",
        Error::Locked { .. } => "locked",
        Error::Invalid(_) => "invalid",
        _ => "error",
    }
}

type IndexSettingsSources = Arc<dyn Fn(&str) -> crate::store::IndexSettingsSource + Send + Sync>;

pub(crate) struct Inner {
    dir: Option<PathBuf>,
    /// Keep the startup-verified database parent open for managed deletes.
    databases: Option<RecoveryDir>,
    options: RwLock<CatalogOptions>,
    index_settings_sources: RwLock<Option<IndexSettingsSources>>,
    /// the embedding environment of every dataset (`None`: the process's)
    embedding: RwLock<Option<crate::vector::embed::Environment>>,
    /// the caches every dataset opened by this catalog reads through
    caches: Option<SharedCaches>,
    /// the pool its datasets' queries take grants from
    pool: Option<Arc<crate::sparql::pool::QueryPool>>,
    entries: Arc<RwLock<BTreeMap<String, Entry>>>,
    reservations: Mutex<BTreeMap<String, (ReservationKind, String)>>,
    /// Persistent datasets taken out of `entries` for an in-place restore, or left
    /// closed by a rename whose rollback could not reopen them.
    detached: Mutex<BTreeMap<String, Detached>>,
    /// Datasets left closed because they failed to open, or because a rename could not
    /// reopen them, with the refusal. They are also in `detached`, so they stay
    /// registered.
    refused: Mutex<BTreeMap<String, Refusal>>,
    /// Registered persistent datasets that a deferred open
    /// ([`open_deferred`](Catalog::open_deferred)) has not opened yet. They are also in
    /// `detached`, so saves keep them registered and their names stay taken.
    opening: Mutex<BTreeMap<String, Arc<crate::store::ReplayProgress>>>,
    /// Names that a program will attach once its registered datasets are open
    /// ([`expect`](Catalog::expect)); nothing else may take them meanwhile.
    expected: Mutex<BTreeMap<String, Arc<crate::store::ReplayProgress>>>,
    /// Serializes management calls (see the `gate` module).
    manage: gate::ManageGate,
    /// Serializes reads and writes of `delete.json` (leaf lock, also taken by post-delete
    /// cleanup after `manage` is released).
    delete_intents: Mutex<()>,
    deleted: Mutex<DeletedOrigins>,
    pub(crate) receipts: crate::evidence::propose::ReceiptIndex,
    /// The registry replacement was visible but its parent sync failed. No
    /// operation may reuse those aliases while this catalog is open.
    pending_registry_commits: Mutex<BTreeSet<String>>,
    /// Recovery refusals reported through the normal deferred startup path.
    startup_delete_refusals: BTreeMap<String, Refusal>,
    #[cfg(feature = "backup")]
    pub(crate) repositories: Mutex<Option<crate::backup::Repositories>>,
    #[cfg(feature = "failpoints")]
    fail_next_restore_registry_sync: std::sync::atomic::AtomicBool,
    opened: Option<(recovery::Identity, recovery::Identity)>,
    // Drop the lock only after the stores have closed.
    _lock: Option<ProcessLock>,
    // Fields drop in declaration order. Disconnect observers only after unlocking.
    release_observers: Mutex<Vec<std::sync::mpsc::Sender<()>>>,
}

#[derive(Clone)]
pub struct Catalog {
    pub(crate) inner: Arc<Inner>,
}

#[cfg(feature = "failpoints")]
thread_local! {
    static FAIL_NEXT_RENAME_REGISTRY_SYNC: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Lifecycle notifications used by the server to reconcile store metrics.
#[doc(hidden)]
pub enum RenameEvent<'a> {
    Closed(u64, &'a crate::store::Store),
    Publishing(u64),
    DestinationDetached,
}

pub(crate) struct CatalogIdentities(
    parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, BTreeMap<String, Entry>>,
);

impl CatalogIdentities {
    pub(crate) fn matches(&self, dataset: &Dataset) -> bool {
        Catalog::unique_entry(&self.0, dataset.dataset_id()).is_some_and(|entry| {
            dataset.name() == entry.dataset.name()
                && std::ptr::eq(dataset.store(), entry.dataset.store())
        })
    }
}

/// Keeps open and closed registrations stable through a hold's durable release.
pub(crate) struct ReconcileCatalogIdentities<'a> {
    open: CatalogIdentities,
    deleted: parking_lot::MutexGuard<'a, DeletedOrigins>,
    closed: parking_lot::MutexGuard<'a, BTreeMap<String, Detached>>,
    _management: parking_lot::MutexGuard<'a, ()>,
}

/// Snapshot of open dataset identities while catalog management transitions are held out,
/// used by server-level governance cleanup replay.
#[doc(hidden)]
pub struct PinnedDatasetIdentities<'a> {
    live_ids: std::collections::HashSet<Uuid>,
    all_accounted: bool,
    _management: gate::ManageGuard<'a>,
}

impl PinnedDatasetIdentities<'_> {
    /// Whether `id` belongs to an open dataset that is not reserved for an in-place
    /// restore.
    pub fn is_live(&self, id: Uuid) -> bool {
        self.live_ids.contains(&id)
    }

    /// Whether every registered dataset is open and accounted for (no opening, expected,
    /// detached, refused, indeterminate-registry, or restore-reserved datasets).
    pub fn all_accounted(&self) -> bool {
        self.all_accounted
    }
}

impl ReconcileCatalogIdentities<'_> {
    pub(crate) fn deleted(&self, id: Uuid) -> bool {
        self.deleted.ids.contains(&id)
            && self.open.0.values().all(|e| e.dataset.dataset_id() != id)
            && self
                .closed
                .values()
                .all(|e| e.id.is_some_and(|other| other != id))
    }

    pub(crate) fn matches(&self, dataset: &Dataset) -> bool {
        self.open.matches(dataset)
            && self
                .closed
                .values()
                .all(|entry| entry.id.is_some_and(|id| id != dataset.dataset_id()))
    }
}

/// A reservation releases its name on drop, including cancellation or failure.
pub struct Reservation {
    catalog: Catalog,
    name: String,
    holder: String,
}
impl Reservation {
    pub fn name(&self) -> &str {
        &self.name
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut r = self.catalog.inner.reservations.lock();
        if r.get(&self.name).is_some_and(|(_, h)| h == &self.holder) {
            r.remove(&self.name);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CloneRequest {
    pub kind: Option<DatasetKind>,
    pub spec: crate::cloning::Spec,
}

impl Catalog {
    /// The receiver disconnects without sending a value after the last clone drops
    /// and releases the directory lock. An embedded host can wait for that boundary
    /// even when a worker outlives the server's shutdown deadline.
    pub fn release_notification(&self) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.inner.release_observers.lock().push(tx);
        rx
    }

    /// Open the catalog in `dir` and every dataset it registers. A persistent dataset in
    /// a format this release does not read, with a missing directory or CURRENT,
    /// or awaiting delete recovery stays closed and registered. [`refused`](Self::refused)
    /// lists such datasets.
    /// Any other failure to open a dataset fails the whole open.
    pub fn open(dir: impl AsRef<Path>, options: CatalogOptions) -> Result<Self> {
        let (catalog, pending) = Self::open_deferred(dir, options)?;
        catalog.open_pending(pending)
    }

    /// Open a stopped catalog for a backup policy. After recovery, check
    /// every registered source under the catalog lock before opening any
    /// store. Policy selection happens later and cannot limit these reads.
    #[cfg(feature = "backup")]
    #[doc(hidden)]
    pub fn open_for_backup(dir: &Path, options: CatalogOptions) -> Result<Self> {
        let (catalog, pending) = Self::open_deferred(dir, options)?;
        for name in &pending {
            sparkles_backup::capture::check_source(&catalog.database_dir(name)?)
                .map_err(crate::backup::error)?;
        }
        catalog.open_pending(pending)
    }

    fn open_pending(self, pending: Vec<String>) -> Result<Self> {
        for name in pending {
            if let Err(e) = self.open_registered(&name) {
                let refused_alone = self.refusal(&name).is_some_and(|r| {
                    matches!(r.kind, "unsupported-format" | "missing" | "recovery")
                });
                if !refused_alone {
                    return Err(e);
                }
            }
        }
        Ok(self)
    }

    /// Open the catalog in `dir` without opening its persistent datasets, which can take
    /// long (a log to replay, indexes to map). The registered in-memory datasets are
    /// made at once. The persistent ones are returned in registry order and stay
    /// registered and closed, listed by [`opening`](Self::opening), until
    /// [`open_registered`](Self::open_registered) opens each. Meanwhile their names
    /// cannot be created, attached, renamed, deleted or restored.
    pub fn open_deferred(
        dir: impl AsRef<Path>,
        options: CatalogOptions,
    ) -> Result<(Self, Vec<String>)> {
        let dir = std::path::absolute(dir)?;
        std::fs::create_dir_all(&dir)?;
        let lock = lock_dir(&dir)?;
        let catalog_dir = RecoveryDir::open(&dir)?;
        // Recovery additionally requires a private root and the exact lock
        // acquired here. Ordinary catalogs need not meet Desktop policy.
        let opened = recovery::opened(&catalog_dir, &lock).ok();
        let intents = delete::read_intents_at(&catalog_dir)?;
        let mut records = BTreeMap::new();
        let registry = match read_registry_with_locations(&catalog_dir, Some(&mut records))? {
            Some(registry) => registry,
            None => {
                let staged_swaps =
                    match delete::child_if_present(&catalog_dir, OsStr::new("databases"))? {
                        Some(existing_databases) => restore::has_staged_swaps(&existing_databases),
                        None => Ok(false),
                    };
                if let Err(error @ Error::Unsupported(_)) = staged_swaps {
                    return Err(error);
                }
                if intents.iter().any(|intent| intent.state.is_prepared()) {
                    return Err(Error::Corrupt(format!(
                        "{CONFIG_FILE} is missing while a prepared delete requires recovery"
                    )));
                }
                if staged_swaps? {
                    return Err(Error::Corrupt(format!(
                        "{CONFIG_FILE} is missing while a staged restore swap requires recovery"
                    )));
                }
                Registry::default()
            }
        };
        let databases = delete::open_databases(&catalog_dir)?;
        rename::recover(&catalog_dir, &databases)?;
        let restore_conflicts = delete::restore_conflicts(&databases, &registry, &intents)?;
        restore::recover(&catalog_dir, &databases, &registry, &restore_conflicts)?;
        let delete_refusals = delete::recover(
            &catalog_dir,
            &databases,
            &registry,
            intents,
            &restore_conflicts,
        )?;
        for e in std::fs::read_dir(databases.path())? {
            let e = e?;
            let name = e.file_name();
            let name = name.to_string_lossy();
            if e.file_type()?.is_dir()
                && (name.starts_with(".clone-") || name.starts_with(".archive-"))
            {
                std::fs::remove_dir_all(e.path())?;
            }
        }
        let catalog = Self {
            inner: Arc::new(Inner {
                dir: Some(dir.clone()),
                databases: Some(databases),
                caches: options.shared_caches(),
                pool: options.pool(),
                options: RwLock::new(options),
                index_settings_sources: Default::default(),
                embedding: Default::default(),
                entries: Arc::new(RwLock::new(BTreeMap::new())),
                reservations: Mutex::new(BTreeMap::new()),
                detached: Mutex::new(BTreeMap::new()),
                refused: Mutex::new(BTreeMap::new()),
                opening: Mutex::new(BTreeMap::new()),
                expected: Mutex::new(BTreeMap::new()),
                manage: gate::ManageGate::new(),
                delete_intents: Mutex::new(()),
                receipts: Default::default(),
                deleted: Mutex::new(registry.deleted),
                pending_registry_commits: Mutex::new(BTreeSet::new()),
                startup_delete_refusals: delete_refusals,
                #[cfg(feature = "backup")]
                repositories: Mutex::new(None),
                #[cfg(feature = "failpoints")]
                fail_next_restore_registry_sync: std::sync::atomic::AtomicBool::new(false),
                opened,
                _lock: Some(lock),
                release_observers: Default::default(),
            }),
        };
        let mut pending = Vec::new();
        for e in registry.datasets {
            if e.kind == DatasetKind::Persistent {
                catalog.inner.detached.lock().insert(
                    e.name.clone(),
                    Detached {
                        lazy: None,
                        id: e.id,
                        revision: e.revision,
                        reasoning: records
                            .remove(&e.name)
                            .map_or_else(|| None.into(), DetachedReasoning::Registry),
                    },
                );
                catalog
                    .inner
                    .opening
                    .lock()
                    .insert(e.name.clone(), Default::default());
                pending.push(e.name);
                continue;
            }
            let ds = catalog.open_dataset(&e.name, e.kind, None)?;
            if ds.reasoning_record().is_none() {
                ds.state().restore_reasoning(e.reasoning)?;
            }
            catalog.inner.entries.write().insert(
                e.name,
                Entry {
                    dataset: ds,
                    kind: e.kind,
                    attached: false,
                    revision: None,
                },
            );
        }
        Ok((catalog, pending))
    }

    /// Open a dataset that [`open_deferred`](Self::open_deferred) left to open, and
    /// publish it. Several datasets may open at once on different threads. A dataset
    /// that fails to open, or panics while opening, stays registered and closed, and
    /// [`refusal`](Self::refusal) gives the reason. The error is returned as well.
    pub fn open_registered(&self, name: &str) -> Result<()> {
        self.open_registered_with(name, |_| Ok(()))
    }

    /// Like [`open_registered`](Self::open_registered), running `prepare` on the opened
    /// dataset before it is published to readers and writers. If `prepare` fails, the
    /// dataset is not published and stays refused under [`refusal`](Self::refusal).
    pub fn open_registered_with(
        &self,
        name: &str,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<()> {
        // A call from a close callback of this catalog is refused before anything
        // changes, so the name stays opening for the opener that owns it.
        self.check_manageable()?;
        let epoch = self
            .inner
            .opening
            .lock()
            .get(name)
            .cloned()
            .ok_or_else(|| Error::Conflict(format!("dataset /{name} is not waiting to open")))?;
        if self.idle_epoch(name).is_some() {
            return Err(Error::Conflict(format!(
                "dataset /{name} already has an opener"
            )));
        }
        self.finish_open(name, epoch, prepare)
    }

    fn finish_open(
        &self,
        name: &str,
        epoch: Arc<crate::store::ReplayProgress>,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<()> {
        // A registered root that lost its directory or CURRENT is refused alone, so
        // that nothing recreates it.
        let recovery = self.inner.startup_delete_refusals.get(name).cloned();
        let expected = self
            .inner
            .detached
            .lock()
            .get(name)
            .and_then(|detached| detached.id);
        let opened = if let Some(refusal) = &recovery {
            Err(Error::Corrupt(refusal.message.clone()))
        } else {
            match self.missing_registered_root(name) {
                Ok(None) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // only a missing root is reported as `NotFound` below
                    let ds = self
                        .open_existing_dataset(name, expected)
                        .map_err(|e| match e {
                            Error::NotFound(m) => Error::Corrupt(m),
                            e => e,
                        })?;
                    prepare(&ds)?;
                    Ok(ds)
                }))
                .unwrap_or_else(|panic| {
                    let what = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".into());
                    Err(Error::Corrupt(format!("opening panicked: {what}")))
                }),
                Ok(Some(message)) => Err(Error::NotFound(message)),
                Err(e) => Err(e),
            }
        };
        // Under the registry lock, so that a save in between sees the dataset either
        // detached or published. The dataset enters its final state (published or
        // refused) before it leaves `opening`, so a lookup always finds it in one of
        // them. The check above makes this lock infallible, so the dataset always
        // reaches its final state.
        let _g = self.manage_internal();
        if !self
            .inner
            .opening
            .lock()
            .get(name)
            .is_some_and(|live| Arc::ptr_eq(live, &epoch))
        {
            return Err(Error::Conflict(format!("dataset /{name} opening changed")));
        }
        let opened = opened.and_then(|ds| {
            if ds.state().read_reasoning().is_none() {
                let fallback = self
                    .inner
                    .detached
                    .lock()
                    .get(name)
                    .map(|entry| entry.reasoning.read())
                    .transpose()?
                    .flatten();
                ds.state().restore_reasoning(fallback)?;
            }
            Ok(ds)
        });
        let result = match opened {
            Ok(ds) => {
                self.publish_reattached(name, ds);
                Ok(())
            }
            Err(err) => {
                let (message, kind) = if let Some(refusal) = recovery {
                    (refusal.message, refusal.kind)
                } else {
                    match &err {
                        Error::NotFound(message) => (message.clone(), "missing"),
                        // A dataset in a format this release does not read names the
                        // command that lists its formats.
                        Error::Unsupported(msg) => (
                            format!(
                                "dataset \"{name}\" is not served: {msg} (`sparkles migrate --data {} --dataset {name} --check` lists its formats)",
                                self.dir()
                                    .map(Path::display)
                                    .map(|d| d.to_string())
                                    .unwrap_or_default(),
                            ),
                            failure_kind(&err),
                        ),
                        other => (
                            format!("dataset \"{name}\" is not served: {other}"),
                            failure_kind(other),
                        ),
                    }
                };
                tracing::error!(target: "sparkles::catalog", "{message}");
                self.inner
                    .refused
                    .lock()
                    .insert(name.into(), Refusal { message, kind });
                Err(err)
            }
        };
        #[cfg(test)]
        tests::between_states_hook(self, name);
        self.inner.opening.lock().remove(name);
        result
    }

    /// The registered datasets that wait to be opened by
    /// [`open_registered`](Self::open_registered).
    pub fn opening(&self) -> Vec<String> {
        self.inner.opening.lock().keys().cloned().collect()
    }
    /// The progress of a registered or explicitly attached dataset's startup replay.
    pub fn replay_progress(&self, name: &str) -> Option<Arc<crate::store::ReplayProgress>> {
        self.inner
            .opening
            .lock()
            .get(name)
            .cloned()
            .or_else(|| self.inner.expected.lock().get(name).cloned())
    }

    /// Whether `name` waits to be opened by [`open_registered`](Self::open_registered).
    pub fn is_opening(&self, name: &str) -> bool {
        self.inner.opening.lock().contains_key(name)
    }

    /// Take `name` for a dataset that [`attach_expected`](Self::attach_expected) will
    /// attach later, such as one a server names on its command line and attaches once
    /// its registered datasets are open. Until then the name cannot be created,
    /// attached, renamed into or restored into, as for a dataset that is opening.
    pub fn expect(&self, name: &str) -> Result<()> {
        let _g = self.manage()?;
        self.available(name, false)?;
        self.inner
            .expected
            .lock()
            .insert(name.into(), Default::default());
        Ok(())
    }
    /// Whether `name` is taken by [`expect`](Self::expect) and not attached yet.
    pub fn is_expected(&self, name: &str) -> bool {
        self.inner.expected.lock().contains_key(name)
    }
    /// Attach a dataset under a name that [`expect`](Self::expect) took. The name is
    /// released whether the attach succeeds or not, and only after the dataset is
    /// registered when it does. A call refused with a `catalog-disposing` conflict,
    /// because it comes from a close callback of this catalog, leaves the name taken
    /// for the program that expects it.
    pub fn attach_expected(&self, name: &str, source: Attach) -> Result<Dataset> {
        self.attach_expected_with(name, source, |_| Ok(()))
    }

    /// Like [`attach_expected`](Self::attach_expected), running `prepare` on the opened
    /// dataset before it is published ([`attach_with`](Self::attach_with)).
    #[doc(hidden)]
    pub fn attach_expected_with(
        &self,
        name: &str,
        source: Attach,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<Dataset> {
        let _g = self.manage()?;
        if !self.inner.expected.lock().contains_key(name) {
            return Err(Error::Conflict(format!("dataset /{name} is not expected")));
        }
        let result = self.attach_locked(name, source, prepare);
        self.inner.expected.lock().remove(name);
        result
    }

    pub fn memory(options: CatalogOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir: None,
                databases: None,
                caches: options.shared_caches(),
                pool: options.pool(),
                options: RwLock::new(options),
                index_settings_sources: Default::default(),
                embedding: Default::default(),
                entries: Arc::new(RwLock::new(BTreeMap::new())),
                reservations: Mutex::new(BTreeMap::new()),
                detached: Mutex::new(BTreeMap::new()),
                refused: Mutex::new(BTreeMap::new()),
                opening: Mutex::new(BTreeMap::new()),
                expected: Mutex::new(BTreeMap::new()),
                manage: gate::ManageGate::new(),
                delete_intents: Mutex::new(()),
                receipts: Default::default(),
                deleted: Mutex::default(),
                pending_registry_commits: Mutex::new(BTreeSet::new()),
                startup_delete_refusals: BTreeMap::new(),
                #[cfg(feature = "backup")]
                repositories: Mutex::new(None),
                #[cfg(feature = "failpoints")]
                fail_next_restore_registry_sync: std::sync::atomic::AtomicBool::new(false),
                opened: None,
                _lock: None,
                release_observers: Default::default(),
            }),
        }
    }
    /// The caches that the catalog's datasets share, unless it sizes them per dataset.
    pub fn caches(&self) -> Option<&SharedCaches> {
        self.inner.caches.as_ref()
    }
    /// The pool that bounds the memory of the catalog's queries, if it has one.
    pub fn pool(&self) -> Option<&Arc<crate::sparql::pool::QueryPool>> {
        self.inner.pool.as_ref()
    }
    /// Replace the options that datasets created or attached from now on open with.
    /// Datasets that are already open keep their options.
    pub fn set_defaults(&self, dataset: DatasetOptions) {
        self.inner.options.write().dataset = dataset;
    }
    /// Supply the server's declared index settings to the catalog's stores.
    #[doc(hidden)]
    pub fn set_index_settings_sources(
        &self,
        source: impl Fn(&str) -> crate::store::IndexSettingsSource + Send + Sync + 'static,
    ) {
        let source = Arc::new(source);
        *self.inner.index_settings_sources.write() = Some(source.clone());
        for (name, entry) in self.inner.entries.read().iter() {
            entry
                .dataset
                .store()
                .set_index_settings_source(source(name));
        }
    }
    /// Use `env` for the embedding requests of every dataset of this catalog, instead of
    /// the process's environment ([`crate::vector::embed::set_environment`]). It applies
    /// to the datasets open now and to each one that is created, attached, opened,
    /// cloned or restored later, before the catalog publishes it. A process that opens
    /// several catalogs keeps their providers and secrets apart this way. Call it before
    /// other threads use the catalog, since a dataset that opens meanwhile can miss it.
    pub fn set_embedding_environment(&self, env: Option<crate::vector::embed::Environment>) {
        *self.inner.embedding.write() = env.clone();
        for entry in self.inner.entries.read().values() {
            let store = entry.dataset.store();
            store.set_embedding_environment(env.clone());
        }
    }
    pub fn dir(&self) -> Option<&Path> {
        self.inner.dir.as_deref()
    }

    /// Read the atomically replaced registry without opening stores or taking locks.
    /// In-memory entries have no persisted identity, and report the nil UUID. A running
    /// catalog may be renaming or restoring a persistent dataset, so its directory can
    /// be missing for a moment. Such a dataset is left out of the listing.
    pub fn inspect(dir: impl AsRef<Path>) -> Result<Vec<DatasetInfo>> {
        let dir = dir.as_ref();
        let root = RecoveryDir::open(dir)?;
        let mut out = Vec::new();
        for e in read_registry_at(&root)?.unwrap_or_default().datasets {
            check_name(&e.name)?;
            let path =
                (e.kind == DatasetKind::Persistent).then(|| dir.join("databases").join(&e.name));
            let id = match &path {
                Some(_) => {
                    // Inspect through pinned directories before any store opens.
                    let metadata = root
                        .child(OsStr::new("databases"))
                        .and_then(|dbs| dbs.child(OsStr::new(&e.name)))
                        .and_then(|db| db.open_file(OsStr::new("dataset.json"), false));
                    let mut bytes = Vec::new();
                    match metadata {
                        Ok(mut file) => file.read_to_end(&mut bytes)?,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e.into()),
                    };
                    let file: serde_json::Value = serde_json::from_slice(&bytes)
                        .map_err(|e| Error::Corrupt(e.to_string()))?;
                    serde_json::from_value(file["id"].clone())
                        .map_err(|e| Error::Corrupt(e.to_string()))?
                }
                None => Uuid::nil(),
            };
            out.push(DatasetInfo {
                name: e.name,
                id,
                kind: e.kind,
                path,
                attached: false,
                reserved_by: None,
            });
        }
        Ok(out)
    }
    pub fn list(&self) -> Vec<DatasetInfo> {
        let r = self.inner.reservations.lock();
        self.inner
            .entries
            .read()
            .iter()
            .map(|(name, e)| DatasetInfo {
                name: name.clone(),
                id: e.dataset.dataset_id(),
                kind: e.kind,
                path: e.dataset.store().root().map(Path::to_path_buf),
                attached: e.attached,
                reserved_by: r.get(name).map(|(_, h)| h.clone()),
            })
            .collect()
    }
    pub fn info(&self, name: &str) -> Option<DatasetInfo> {
        let reservations = self.inner.reservations.lock();
        let entries = self.inner.entries.read();
        let entry = entries.get(name)?;
        Some(DatasetInfo {
            name: name.into(),
            id: entry.dataset.dataset_id(),
            kind: entry.kind,
            path: entry.dataset.store().root().map(Path::to_path_buf),
            attached: entry.attached,
            reserved_by: reservations.get(name).map(|(_, holder)| holder.clone()),
        })
    }
    pub fn get(&self, name: &str) -> Option<Dataset> {
        self.inner
            .entries
            .read()
            .get(name)
            .map(|e| e.dataset.clone())
    }
    /// Look up a dataset for a request that must not reach a dataset being restored.
    /// The reservation check and the lookup happen under one lock, so a restore cannot
    /// start between them. The error is the holder of the restore reservation.
    pub fn get_for_request(&self, name: &str) -> std::result::Result<Option<Dataset>, String> {
        let r = self.inner.reservations.lock();
        if let Some((ReservationKind::Restore, h)) = r.get(name) {
            return Err(h.clone());
        }
        Ok(self.get(name))
    }
    /// Pause the views workers of a managed persistent dataset and its branches while
    /// a rename or delete checks for other handles and closes it, waiting up to
    /// [`WORKER_WAIT`] in all. The pauses borrow `runtimes`. Other datasets need no pause.
    fn pause_managed_views<'a>(
        &self,
        name: &str,
        runtimes: &'a mut Vec<Arc<crate::incr::Runtime>>,
    ) -> Result<Vec<crate::incr::WorkerPause<'a>>> {
        let until = std::time::Instant::now() + WORKER_WAIT;
        // A clone, so that no registry lock is held while the branch caches are waited for.
        let dataset = self
            .inner
            .entries
            .read()
            .get(name)
            .filter(|e| e.kind == DatasetKind::Persistent && !e.attached)
            .map(|e| e.dataset.clone());
        if let Some(dataset) = dataset {
            *runtimes = dataset.views_runtimes(until).ok_or_else(|| {
                Error::Conflict(format!("dataset /{name} still has live handles"))
            })?;
        }
        pause_workers(runtimes, until)
            .ok_or_else(|| Error::Conflict(format!("dataset /{name} is still updating its views")))
    }

    /// Whether a registered dataset has handles besides the catalog's own, including
    /// branch handles. A rename or delete of a persistent dataset refuses while it has.
    /// A views round in progress counts, since its worker holds the dataset until the
    /// round ends.
    pub fn in_use(&self, name: &str) -> bool {
        self.inner
            .entries
            .read()
            .get(name)
            .is_some_and(|e| e.dataset.in_use())
    }
    pub fn get_by_id(&self, id: Uuid) -> Option<Dataset> {
        self.inner
            .entries
            .read()
            .values()
            .find(|e| e.dataset.dataset_id() == id)
            .map(|e| e.dataset.clone())
    }

    /// Pin the exact registered names and handles through acquisition or publication.
    /// A busy registry is retryable, unlike an absent or ambiguous identity.
    pub(crate) fn pin_dataset_identities<'a>(
        &self,
        datasets: impl IntoIterator<Item = &'a Dataset>,
        control: &crate::task::Control,
        no_wait: bool,
    ) -> Result<Option<CatalogIdentities>> {
        let entries = loop {
            control.check()?;
            let entries = if no_wait {
                self.inner.entries.try_read_arc()
            } else {
                self.inner
                    .entries
                    .try_read_arc_for(std::time::Duration::from_millis(10))
            };
            if let Some(entries) = entries {
                break CatalogIdentities(entries);
            }
            if no_wait {
                return Err(Error::WriterBusy);
            }
        };
        Ok(datasets
            .into_iter()
            .all(|ds| entries.matches(ds))
            .then_some(entries))
    }

    /// Pin catalog management transitions and snapshot live dataset identities for
    /// governance cleanup replay. Holds the catalog management lock until the returned
    /// guard drops so renames, deletes, opens and restore publications cannot interleave
    /// with the retirement decision or governance file update.
    #[doc(hidden)]
    pub fn pin_identities_for_cleanup(&self) -> Result<PinnedDatasetIdentities<'_>> {
        let management = self.manage()?;
        let restore_reserved: std::collections::HashSet<String> = self
            .inner
            .reservations
            .lock()
            .iter()
            .filter(|(_, (kind, _))| *kind == ReservationKind::Restore)
            .map(|(name, _)| name.clone())
            .collect();
        let live_ids: std::collections::HashSet<Uuid> = self
            .inner
            .entries
            .read()
            .iter()
            .filter(|(name, _)| !restore_reserved.contains(name.as_str()))
            .map(|(_, entry)| entry.dataset.dataset_id())
            .collect();
        let all_accounted = restore_reserved.is_empty()
            && self.inner.detached.lock().is_empty()
            && self.inner.opening.lock().is_empty()
            && self.inner.expected.lock().is_empty()
            && self.inner.refused.lock().is_empty()
            && self.inner.pending_registry_commits.lock().is_empty();
        Ok(PinnedDatasetIdentities {
            live_ids,
            all_accounted,
            _management: management,
        })
    }

    /// Fail the directory sync after the next in-place restore replaces the registry on
    /// this catalog instance (testing indeterminate registry commit recovery).
    #[cfg(feature = "failpoints")]
    #[doc(hidden)]
    pub fn fail_next_restore_registry_sync(&self) {
        self.inner
            .fail_next_restore_registry_sync
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The open registry alone cannot prove uniqueness while a registered dataset
    /// is closed, an expected startup attachment has not been attached yet, or a
    /// management operation is changing registrations.
    pub(crate) fn try_pin_reconciliation(
        &self,
        target: &Dataset,
        control: &crate::task::Control,
    ) -> Result<Option<ReconcileCatalogIdentities<'_>>> {
        control.check()?;
        let management = self.try_pin_management().ok_or(Error::WriterBusy)?;
        let Some(open) = self.pin_dataset_identities([target], control, true)? else {
            return Ok(None);
        };
        let closed = self.inner.detached.try_lock().ok_or(Error::WriterBusy)?;
        let expected = self.inner.expected.try_lock().ok_or(Error::WriterBusy)?;
        if !expected.is_empty()
            || !self
                .inner
                .pending_registry_commits
                .try_lock()
                .ok_or(Error::WriterBusy)?
                .is_empty()
        {
            return Ok(None);
        }
        drop(expected);
        let pin = ReconcileCatalogIdentities {
            deleted: self.inner.deleted.try_lock().ok_or(Error::WriterBusy)?,
            open,
            closed,
            _management: management,
        };
        Ok(pin.matches(target).then_some(pin))
    }

    fn unique_entry(entries: &BTreeMap<String, Entry>, id: Uuid) -> Option<&Entry> {
        let mut matches = entries
            .values()
            .filter(|entry| entry.dataset.dataset_id() == id);
        let entry = matches.next()?;
        matches.next().is_none().then_some(entry)
    }

    /// Clone the unique registered dataset by exact identity with controlled waiting.
    /// This never opens a dataset and grants no permission to read it.
    pub fn try_get_by_id(
        &self,
        id: Uuid,
        options: &crate::guard::WriteOptions,
    ) -> Result<Option<Dataset>> {
        loop {
            options.check()?;
            let entries = if options.no_wait {
                self.inner.entries.try_read()
            } else {
                self.inner
                    .entries
                    .try_read_for(std::time::Duration::from_millis(10))
            };
            if let Some(entries) = entries {
                options.check()?;
                let mut dataset = None;
                for entry in entries.values() {
                    options.check()?;
                    if entry.dataset.dataset_id() == id {
                        if dataset.is_some() {
                            return Ok(None);
                        }
                        dataset = Some(entry.dataset.clone());
                    }
                }
                options.check()?;
                return Ok(dataset);
            }
            if options.no_wait {
                return Err(Error::WriterBusy);
            }
        }
    }
    fn database_dir(&self, name: &str) -> Result<PathBuf> {
        self.dir()
            .map(|d| d.join("databases").join(name))
            .ok_or_else(|| Error::invalid("a persistent dataset needs a catalog directory"))
    }
    /// The catalog's default dataset options for the dataset `name`, under the catalog's
    /// query memory pool. A dataset that opens its own store also takes a cache scope.
    fn dataset_options(&self, name: &str) -> DatasetOptions {
        DatasetOptions {
            name: Some(name.into()),
            pool: self.inner.pool.clone(),
            ..self.inner.options.read().dataset.clone()
        }
    }
    fn index_settings_source(&self, name: &str) -> Option<crate::store::IndexSettingsSource> {
        self.inner
            .index_settings_sources
            .read()
            .as_ref()
            .map(|source| source(name))
    }
    fn apply_index_settings_source(&self, name: &str, store: &Store) {
        if let Some(source) = self.index_settings_source(name) {
            store.set_index_settings_source(source);
        }
    }
    fn apply_embedding_environment(&self, store: &Store) {
        if let Some(env) = self.inner.embedding.read().clone() {
            store.set_embedding_environment(Some(env));
        }
    }
    fn open_dataset(&self, name: &str, kind: DatasetKind, loc: Option<&Path>) -> Result<Dataset> {
        let mut opts = self.dataset_options(name);
        if let Some(c) = &self.inner.caches {
            opts.store.shared = Some(c.scope());
        }
        match kind {
            DatasetKind::Memory => {
                let store = Store::in_memory(opts.store.clone());
                self.apply_index_settings_source(name, &store);
                self.apply_embedding_environment(&store);
                Ok(Dataset::from_store_with(store, opts))
            }
            DatasetKind::Persistent => {
                let root = match loc {
                    Some(p) => p.to_path_buf(),
                    None => self.database_dir(name)?,
                };
                let mut opening = opts.opening_store();
                opening.replay_progress = self.replay_progress(name);
                let store = Store::open_with_index_settings(
                    &root,
                    opening,
                    self.index_settings_source(name),
                )?;
                self.apply_embedding_environment(&store);
                Dataset::try_from_store_with(store, opts)
            }
        }
    }
    /// Why a registered persistent dataset cannot be opened in place, when its root
    /// directory or its CURRENT file is missing.
    fn missing_registered_root(&self, name: &str) -> Result<Option<String>> {
        let root = self.database_dir(name)?;
        let missing = match std::fs::symlink_metadata(&root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "its directory is missing",
            Err(e) => return Err(e.into()),
            Ok(_) => match std::fs::symlink_metadata(root.join("CURRENT")) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    "its directory has no CURRENT file"
                }
                Err(e) => return Err(e.into()),
                Ok(_) => return Ok(None),
            },
        };
        Ok(Some(format!(
            "dataset \"{name}\" is not served: {missing} at {}. Bytes that an interrupted \
             delete could not put back remain in databases/{KEPT_PREFIX}{name}-<token>",
            root.display()
        )))
    }
    /// Registered and recovery roots cannot acquire create semantics.
    fn open_existing_dataset(&self, name: &str, expected: Option<Uuid>) -> Result<Dataset> {
        self.open_existing_at(name, &self.database_dir(name)?, expected)
    }
    fn open_existing_at(&self, name: &str, root: &Path, expected: Option<Uuid>) -> Result<Dataset> {
        let mut opts = self.dataset_options(name);
        if let Some(caches) = &self.inner.caches {
            opts.store.shared = Some(caches.scope());
        }
        let mut opening = opts.opening_store();
        opening.replay_progress = self.replay_progress(name);
        let store = Store::open_existing(root, opening, expected)?;
        self.apply_index_settings_source(name, &store);
        self.apply_embedding_environment(&store);
        Dataset::try_from_store_with(store, opts)
    }
    fn require_determinate_registry(&self, name: &str) -> Result<()> {
        if self.inner.pending_registry_commits.lock().contains(name) {
            return Err(Error::Conflict(format!(
                "the registry commit for /{name} is indeterminate. Reopen the catalog to recover it"
            )));
        }
        Ok(())
    }

    fn available(&self, name: &str, check_directory: bool) -> Result<()> {
        self.require_determinate_registry(name)?;
        check_name(name)?;
        // a dataset that already has the name keeps it
        if check_directory {
            check_new_name(name)?;
        }
        if self.get(name).is_some() {
            return Err(Error::Conflict(format!("dataset '{name}' already exists")));
        }
        if let Some((kind, holder)) = self.inner.reservations.lock().get(name) {
            return Err(Error::Conflict(format!(
                "dataset /{name} is being {} by task {holder}",
                match kind {
                    ReservationKind::Clone => "created",
                    ReservationKind::Restore => "restored",
                }
            )));
        }
        if self.is_opening(name) || self.inner.expected.lock().contains_key(name) {
            return Err(Error::Conflict(format!("dataset /{name} is opening")));
        }
        if self.inner.detached.lock().contains_key(name) {
            return Err(Error::Conflict(format!(
                "dataset /{name} is registered but closed; reopen the catalog to recover it"
            )));
        }
        if check_directory && self.dir().is_some() && self.database_dir(name)?.exists() {
            return Err(Error::Conflict(format!(
                "directory databases/{name} exists but is not a registered dataset; remove it first"
            )));
        }
        Ok(())
    }
    pub fn create(&self, name: &str, req: &CreateDataset) -> Result<Dataset> {
        let _g = self.manage()?;
        self.available(name, true)?;
        let ds = self.open_dataset(name, req.kind, None)?;
        let result = (|| {
            if let Some(geo) = &req.geo {
                ds.indexes().geo().enable(geo.clone())?;
            }
            self.inner.entries.write().insert(
                name.into(),
                Entry {
                    dataset: ds.clone(),
                    kind: req.kind,
                    attached: false,
                    revision: (req.kind == DatasetKind::Persistent).then(Uuid::new_v4),
                },
            );
            self.save_locked()
        })();
        if let Err(e) = result {
            self.inner.entries.write().remove(name);
            let root = ds.store().root().map(Path::to_path_buf);
            drop(ds);
            if let Some(root) = root {
                let _ = std::fs::remove_dir_all(root);
            }
            return Err(e);
        }
        Ok(ds)
    }
    pub fn attach(&self, name: &str, source: Attach) -> Result<Dataset> {
        self.attach_with(name, source, |_| Ok(()))
    }
    /// Like [`attach`](Self::attach), running `prepare` on the opened dataset before it is
    /// published to readers and writers. If `prepare` fails, nothing is attached. Other
    /// management of the catalog waits meanwhile, as it does while the store opens, and
    /// `prepare` must not manage the catalog itself.
    #[doc(hidden)]
    pub fn attach_with(
        &self,
        name: &str,
        source: Attach,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<Dataset> {
        let _g = self.manage()?;
        self.available(name, false)?;
        self.attach_locked(name, source, prepare)
    }
    /// Attach a persistent dataset without creating its root or an empty generation
    /// if the directory disappears before the store takes its lock.
    pub fn attach_existing(&self, name: &str, root: &Path) -> Result<Dataset> {
        self.attach_existing_with(name, root, |_| Ok(()))
    }
    /// Like [`attach_existing`](Self::attach_existing), running `prepare` on the opened
    /// dataset before it is published ([`attach_with`](Self::attach_with)).
    #[doc(hidden)]
    pub fn attach_existing_with(
        &self,
        name: &str,
        root: &Path,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<Dataset> {
        let _g = self.manage()?;
        self.available(name, false)?;
        let ds = self.open_existing_at(name, root, None)?;
        prepare(&ds)?;
        self.insert_attachment(name, DatasetKind::Persistent, ds)
    }
    fn attach_locked(
        &self,
        name: &str,
        source: Attach,
        prepare: impl FnOnce(&Dataset) -> Result<()>,
    ) -> Result<Dataset> {
        let (kind, loc) = match &source {
            Attach::Memory => (DatasetKind::Memory, None),
            Attach::Directory(p) => (DatasetKind::Persistent, Some(p.as_path())),
        };
        let ds = self.open_dataset(name, kind, loc)?;
        prepare(&ds)?;
        self.insert_attachment(name, kind, ds)
    }
    fn insert_attachment(&self, name: &str, kind: DatasetKind, ds: Dataset) -> Result<Dataset> {
        // An external copy may reuse a deleted identity. Its later detachment is
        // not a delete, even after a restart. Retire the proof before publication.
        let id = ds.dataset_id();
        let retired = self.inner.deleted.lock().ids.remove(&id);
        if retired && let Err(error) = self.save_locked() {
            self.inner.deleted.lock().ids.insert(id);
            return Err(error);
        }
        self.inner.entries.write().insert(
            name.into(),
            Entry {
                dataset: ds.clone(),
                kind,
                attached: true,
                revision: None,
            },
        );
        Ok(ds)
    }
    /// Unregister a dataset and remove the directory of a managed persistent one.
    /// Like [`rename`](Self::rename), it refuses while a managed persistent dataset has
    /// live handles, including branch handles, so that no old handle can write into a
    /// dataset later created under the same name. The views workers of the dataset and
    /// its branches are not such handles. A round in progress gets up to two seconds to
    /// end, and no round starts until the close is over. The directory is renamed aside
    /// while the registry is locked and removed after the lock is released, so deleting
    /// a large dataset does not hold up other catalog operations.
    ///
    /// A persistent dataset that stays registered and closed because it failed to open
    /// ([`refusal`](Self::refusal)) is deleted the same way, so that its name can be
    /// created again. One closed for recovery, or by an operation in progress, is
    /// refused with a conflict until the catalog opens again.
    pub fn delete(&self, name: &str) -> Result<bool> {
        Ok(self.delete_identified(name)?.is_some())
    }

    /// Delete as [`delete`](Self::delete) does, and return the identity of the dataset
    /// the delete removed, as the transaction itself saw it. `None` when no dataset
    /// `name` is registered.
    pub fn delete_identified(&self, name: &str) -> Result<Option<Deleted>> {
        self.delete_observed(name, |_, _| {})
    }

    /// Notify the server when a managed opening has committed to close, before
    /// registry changes or rollback. The observer may read the drained store.
    #[doc(hidden)]
    pub fn delete_observed(
        &self,
        name: &str,
        on_closed: impl FnOnce(u64, &crate::store::Store),
    ) -> Result<Option<Deleted>> {
        let (id, trash) = {
            let _g = self.manage()?;
            self.require_determinate_registry(name)?;
            if self.is_opening(name) || self.inner.expected.lock().contains_key(name) {
                return Err(Error::Conflict(format!("dataset /{name} is opening")));
            }
            if let Some(holder) = self.reserved_by(name) {
                return Err(Error::Conflict(format!(
                    "dataset /{name} is reserved by task {holder}"
                )));
            }
            if !self.inner.entries.read().contains_key(name) {
                let Some((id, staged)) = self.delete_closed_locked(name)? else {
                    return Ok(None);
                };
                drop(_g);
                delete_hook();
                if let Some(staged) = staged {
                    self.remove_staged_delete(staged);
                }
                return Ok(Some(Deleted { id }));
            }
            let mut runtimes = Vec::new();
            let paused = self.pause_managed_views(name, &mut runtimes)?;
            let mut map = Some(self.inner.entries.write());
            let Some(entry) = map.as_ref().expect("entries").get(name) else {
                return Ok(None);
            };
            let managed = entry.kind == DatasetKind::Persistent && !entry.attached;
            if managed && entry.dataset.in_use() {
                return Err(Error::Conflict(format!(
                    "dataset /{name} still has live handles"
                )));
            }
            if managed {
                let dir = self.dir().expect("persistent catalog");
                self.verify_delete_parent()?;
                let _intent_lock = self.inner.delete_intents.lock();
                delete::check_prepare(dir)?;
                delete::bind_registry_identity(dir, name, entry.dataset.dataset_id())?;
            }
            #[cfg(test)]
            lifecycle_tests::before_close_hook();
            let entry = map
                .as_mut()
                .expect("entries")
                .remove(name)
                .expect("checked");
            let id = entry.dataset.dataset_id();
            if managed {
                let revision = entry.revision;
                self.hold_closing_locked(name, &entry.dataset, revision);
                let closed = {
                    let _disposing = self.disposal_scope();
                    entry
                        .dataset
                        .close_for_disposal(|| drop(map.take()), on_closed)
                };
                drop(paused);
                // A committed close that unwinds out of this call leaves the dataset
                // registered and closed, never absent from what later saves write.
                self.inner.detached.lock().remove(name);
                let reasoning = match closed {
                    Ok(reasoning) => reasoning,
                    Err(refused) => {
                        let dataset = refused.dataset;
                        map.as_mut()
                            .expect("refusal retains entries exclusion")
                            .insert(
                                name.into(),
                                Entry {
                                    dataset,
                                    kind: entry.kind,
                                    attached: entry.attached,
                                    revision,
                                },
                            );
                        drop(map.take());
                        if let Some(panic) = refused.panic {
                            std::panic::resume_unwind(panic);
                        }
                        return Err(Error::Conflict(format!(
                            "dataset /{name} still has live handles"
                        )));
                    }
                };
                let staged = self.commit_staged_delete_locked(
                    name,
                    id,
                    revision,
                    reasoning.into(),
                    &DeleteRollback::Reopen,
                )?;
                (id, Some(staged))
            } else {
                drop(map);
                if let Err(error) = self.save_locked() {
                    self.inner.entries.write().insert(name.into(), entry);
                    return Err(error);
                }
                if entry.kind == DatasetKind::Memory && !entry.attached {
                    self.inner.deleted.lock().ids.insert(id);
                }
                (id, None)
            }
        };
        delete_hook();
        if let Some(staged) = trash {
            self.remove_staged_delete(staged);
        }
        Ok(Some(Deleted { id: Some(id) }))
    }

    /// Remove the root that a committed delete moved aside, after the management gate is
    /// released. A failure leaves the delete intent, so the next open finishes it.
    fn remove_staged_delete(&self, (databases, moved, intent): StagedDelete<'_>) {
        let path = moved.staged.path().to_path_buf();
        match moved.staged.remove(databases, intent.id) {
            Ok(()) => {
                if !moved.synchronized_as_trash {
                    let dir = self.dir().expect("persistent catalog");
                    let synced = databases.sync().and_then(|()| self.verify_delete_parent());
                    match synced {
                        Ok(()) => {
                            let _intent_lock = self.inner.delete_intents.lock();
                            if let Err(error) = delete::clear(dir, intent.token) {
                                tracing::warn!(
                                    target: "sparkles::catalog",
                                    path = %dir.join(delete::INTENT_FILE).display(),
                                    %error,
                                    "could not clear delete intent after removing retained cleanup path"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                target: "sparkles::catalog",
                                path = %path.display(),
                                %error,
                                "deleted dataset removal was not synchronized; keeping delete intent"
                            );
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    target: "sparkles::catalog",
                    path = %path.display(),
                    %error,
                    "deleted dataset cleanup failed; next catalog open will retry recorded delete cleanup"
                );
            }
        }
    }

    /// Delete a persistent dataset that the catalog keeps registered and closed because
    /// it failed to open, such as one in a format this release does not read or one
    /// whose open was refused. Its root goes through the same staged delete as an open
    /// dataset's, and a step that fails before the registry commit leaves it closed
    /// under its refusal. The refusal stays in place until the registry commit, so
    /// readiness never reports the dataset gone before it is. `None` when no such
    /// dataset is registered, and otherwise the identity its registry row recorded and
    /// the staged root to remove. A dataset closed for recovery, or held closed by an
    /// operation in progress, is refused.
    fn delete_closed_locked(
        &self,
        name: &str,
    ) -> Result<Option<(Option<Uuid>, Option<StagedDelete<'_>>)>> {
        let Some(detached) = self.inner.detached.lock().get(name).cloned() else {
            return Ok(None);
        };
        let refusal = self.inner.refused.lock().get(name).cloned();
        if refusal.map_or(detached.lazy.is_none(), |r| r.kind == "recovery") {
            return Err(Error::Conflict(format!(
                "dataset /{name} is registered but closed; reopen the catalog to recover it"
            )));
        }
        let (Some(dir), Some(databases)) = (self.dir(), self.inner.databases.as_ref()) else {
            return Err(Error::Conflict(format!(
                "dataset /{name} is registered but closed; reopen the catalog to recover it"
            )));
        };
        self.verify_delete_parent()?;
        let Some(root) = self.closed_root(databases, name)? else {
            // Nothing to stage: the refusal names a root without its directory. Its
            // absence is made durable before the registry stops naming it, so a crash
            // cannot bring back an unregistered directory that blocks the name.
            delete_fail_point(DELETE_MISSING_ROOT_SYNC).and_then(|()| databases.sync())?;
            let detached = self.inner.detached.lock().remove(name).expect("checked");
            let id = detached.id;
            match self.commit_delete_registry(dir, id) {
                Ok(()) => {
                    self.inner.refused.lock().remove(name);
                    return Ok(Some((id, None)));
                }
                Err(RegistryCommitError::BeforeReplace(error)) => {
                    self.inner.detached.lock().insert(name.into(), detached);
                    return Err(error);
                }
                Err(RegistryCommitError::Indeterminate(error)) => {
                    return Err(self.indeterminate_closed_delete(
                        name,
                        format!("the delete of /{name} has an indeterminate commit: {error}"),
                    ));
                }
            }
        };
        // The staged delete and its recovery verify the root by the identity in its
        // `dataset.json`, which must be the one the registry row records. A legacy row
        // that records none cannot tell its own root from another dataset's moved under
        // its name, so its root is not deleted. A root that cannot be verified is left
        // for the operator to remove, and only the operator log names what was found.
        let found = delete::dataset_id(&root);
        let id = match (detached.id, &found) {
            (Some(id), Ok(Some(found))) if id == *found => id,
            (recorded, _) => {
                let found = match found {
                    Ok(Some(id)) => format!("names dataset {id}"),
                    Ok(None) => "is missing".into(),
                    Err(error) => format!("does not read: {error}"),
                };
                tracing::warn!(
                    target: "sparkles::catalog",
                    dataset = %name,
                    path = %root.path().display(),
                    recorded = ?recorded,
                    "refused to delete a closed dataset whose root cannot be verified: its dataset.json {found}"
                );
                return Err(unverified_closed_root(name));
            }
        };
        drop(root);
        {
            let _intent_lock = self.inner.delete_intents.lock();
            delete::check_prepare(dir)?;
            delete::bind_registry_identity(dir, name, id)?;
        }
        let Detached {
            revision,
            reasoning,
            ..
        } = self.inner.detached.lock().remove(name).expect("checked");
        self.commit_staged_delete_locked(
            name,
            id,
            revision,
            reasoning,
            &DeleteRollback::Closed(detached.lazy),
        )
        .map(|staged| Some((Some(id), Some(staged))))
    }

    /// The root directory of the registered and closed dataset `name`, or `None` when
    /// nothing is at its path. An entry that is not a real directory, such as a symlink,
    /// is not followed or touched, and the delete is refused with a conflict.
    fn closed_root(&self, databases: &RecoveryDir, name: &str) -> Result<Option<RecoveryDir>> {
        let name_os = OsStr::new(name);
        match delete::child_if_present(databases, name_os) {
            Ok(root) => Ok(root),
            Err(error) => match databases.entry(name_os) {
                Ok(entry) if !matches!(entry.kind, delete_fs::Kind::Directory) => {
                    tracing::warn!(
                        target: "sparkles::catalog",
                        dataset = %name,
                        path = %databases.path().join(name).display(),
                        %error,
                        "refused to delete a closed dataset whose root is not a directory"
                    );
                    Err(unverified_closed_root(name))
                }
                _ => Err(error.into()),
            },
        }
    }

    /// Keep a closed dataset whose delete commit is indeterminate under a recovery
    /// refusal, without putting its row back into what saves write, until the catalog
    /// reopens and settles the commit.
    fn indeterminate_closed_delete(&self, name: &str, message: String) -> Error {
        self.inner
            .pending_registry_commits
            .lock()
            .insert(name.into());
        self.inner.refused.lock().insert(
            name.into(),
            Refusal {
                message: message.clone(),
                kind: "recovery",
            },
        );
        Error::Corrupt(message)
    }

    /// Put back a dataset whose delete failed before its registry commit.
    fn roll_back_delete(
        &self,
        rollback: &DeleteRollback,
        name: &str,
        id: Uuid,
        revision: Option<Uuid>,
        reasoning: DetachedReasoning,
        error: Error,
    ) -> Error {
        match rollback {
            DeleteRollback::Reopen => {
                self.reopen_registered_delete(name, id, revision, reasoning, error)
            }
            // The refusal stayed in place, so only the registry row comes back.
            DeleteRollback::Closed(lazy) => {
                self.inner.detached.lock().insert(
                    name.into(),
                    Detached {
                        lazy: *lazy,
                        id: Some(id),
                        revision,
                        reasoning,
                    },
                );
                error
            }
        }
    }

    /// Stage, commit and move to the trash the root of a managed dataset that is no
    /// longer open, after its registry row has been dropped from what saves write. A
    /// step that fails before the registry commit puts the dataset back as `rollback`
    /// says, and keeps it closed under a recovery refusal when its root cannot be put
    /// back. The caller removes the trashed root once the management gate is released.
    fn commit_staged_delete_locked(
        &self,
        name: &str,
        id: Uuid,
        revision: Option<Uuid>,
        reasoning: DetachedReasoning,
        rollback: &DeleteRollback,
    ) -> Result<StagedDelete<'_>> {
        let databases = self.inner.databases.as_ref().expect("persistent catalog");
        let dir = self.dir().expect("persistent catalog");
        let intent = delete::DeleteIntent {
            name: name.into(),
            id,
            token: Uuid::new_v4(),
            state: delete::IntentState::Prepared,
        };
        let recorded = {
            let _intent_lock = self.inner.delete_intents.lock();
            delete::record(dir, &intent)
        };
        if let Err(error) = recorded {
            return Err(self.roll_back_delete(rollback, name, id, revision, reasoning, error));
        }
        delete::crash_point(delete::CRASH_AFTER_INTENT)?;

        let kept = databases.path().join(intent.kept_name());
        let mut staged = match stage_delete(databases, &intent) {
            Ok(staged) => staged,
            #[cfg(test)]
            Err(MoveError::Crash(error)) => return Err(error),
            Err(MoveError::Rollback(failure)) => {
                let error = if failure.reopen {
                    self.retire_delete_rollback(dir, databases, intent.token);
                    self.roll_back_delete(rollback, name, id, revision, reasoning, failure.error)
                } else {
                    self.keep_closed_locked(name, id, revision, reasoning, failure.error)
                };
                return Err(error);
            }
        };
        #[cfg(test)]
        delete::crash_point(delete::CRASH_AFTER_KEPT_RENAME)?;

        #[cfg(test)]
        DELETE_STAGE_HOOK.with_borrow_mut(|hook| {
            if let Some(hook) = hook {
                hook();
            }
        });

        if let Err(error) = self.verify_delete_parent() {
            return Err(self.keep_closed_locked(name, id, revision, reasoning, error));
        }
        match self.commit_delete_registry(dir, Some(id)) {
            Ok(()) => {}
            Err(RegistryCommitError::BeforeReplace(error)) => {
                #[cfg(test)]
                delete::crash_point(delete::CRASH_BEFORE_REGISTRY_REPLACE)?;
                let restored = restore_delete_root(databases, &intent, &mut staged);
                drop(staged);
                let error = match restored {
                    Ok(()) => {
                        self.retire_delete_rollback(dir, databases, intent.token);
                        self.roll_back_delete(rollback, name, id, revision, reasoning, error)
                    }
                    Err(restore) => self.keep_closed_locked(
                        name,
                        id,
                        revision,
                        reasoning,
                        Error::Corrupt(format!(
                            "{error}; restoring {} failed: {restore}",
                            kept.display()
                        )),
                    ),
                };
                return Err(error);
            }
            Err(RegistryCommitError::Indeterminate(error)) => {
                let message = format!(
                    "the delete of /{name} has an indeterminate commit: {error}; {} is retained until the catalog reopens",
                    kept.display()
                );
                if matches!(rollback, DeleteRollback::Closed(_)) {
                    return Err(self.indeterminate_closed_delete(name, message));
                }
                self.inner
                    .pending_registry_commits
                    .lock()
                    .insert(name.into());
                return Err(Error::Corrupt(message));
            }
        }
        if matches!(rollback, DeleteRollback::Closed(_)) {
            self.inner.refused.lock().remove(name);
        }
        delete::crash_point(delete::CRASH_AFTER_SAVE)?;

        let moved = move_delete_to_trash(databases, &intent, staged);
        if moved.synchronized_as_trash {
            let _intent_lock = self.inner.delete_intents.lock();
            if let Err(error) = delete::clear(dir, intent.token) {
                tracing::warn!(
                    target: "sparkles::catalog",
                    path = %dir.join(delete::INTENT_FILE).display(),
                    %error,
                    "could not clear delete intent after trash rename; next startup will clean it up"
                );
            }
        }
        Ok((databases, moved, intent))
    }

    /// Keep a managed dataset registered while its runtime closes, as an in-place
    /// restore does. If a close callback panics after the close commits, the unwind
    /// leaves this record, so later saves keep the dataset in `config.json` and the
    /// name stays unavailable until the next [`Catalog::open`] reopens it.
    fn hold_closing_locked(&self, name: &str, dataset: &Dataset, revision: Option<Uuid>) {
        self.inner.detached.lock().insert(
            name.into(),
            Detached {
                lazy: None,
                id: Some(dataset.dataset_id()),
                revision,
                reasoning: dataset.reasoning_record().into(),
            },
        );
    }

    fn verify_delete_parent(&self) -> Result<()> {
        let dir = self.dir().expect("persistent catalog");
        let databases = self.inner.databases.as_ref().expect("persistent catalog");
        RecoveryDir::open(dir)?
            .verify_child(OsStr::new("databases"), databases)
            .map_err(|error| {
                Error::Corrupt(format!(
                    "database directory {} changed during delete: {error}",
                    databases.path().display()
                ))
            })
    }

    fn retire_delete_rollback(&self, dir: &Path, databases: &RecoveryDir, token: Uuid) {
        let _intent_lock = self.inner.delete_intents.lock();
        if let Err(error) = self
            .verify_delete_parent()
            .and_then(|()| databases.sync())
            .and_then(|()| delete::clear(dir, token))
        {
            tracing::warn!(
                target: "sparkles::catalog",
                path = %dir.join(delete::INTENT_FILE).display(),
                %error,
                "could not clear delete intent after delete rollback"
            );
        }
    }

    /// The original registry row and root are durable before reattaching.
    fn reopen_registered_delete(
        &self,
        name: &str,
        id: Uuid,
        revision: Option<Uuid>,
        reasoning: DetachedReasoning,
        error: Error,
    ) -> Error {
        match self
            .verify_delete_parent()
            .and_then(|()| self.reattach_locked_with_revision(name, Some(id), revision, |_| {}))
        {
            Ok(()) => error,
            Err(reopen) => self.keep_closed_locked(
                name,
                id,
                revision,
                reasoning,
                Error::Corrupt(format!(
                    "{error}; reopening /{name} after close failed: {reopen}"
                )),
            ),
        }
    }

    /// Keep original identity unavailable when a move cannot be synchronized
    /// back. The retained source path is in `error`; no constructor runs here.
    fn keep_closed_locked(
        &self,
        name: &str,
        id: Uuid,
        revision: Option<Uuid>,
        reasoning: DetachedReasoning,
        error: Error,
    ) -> Error {
        let message =
            format!("{error}; original dataset {id} remains closed and requires recovery");
        self.inner.detached.lock().insert(
            name.into(),
            Detached {
                lazy: None,
                id: Some(id),
                revision,
                reasoning,
            },
        );
        self.inner.refused.lock().insert(
            name.into(),
            Refusal {
                message: message.clone(),
                kind: "recovery",
            },
        );
        Error::Corrupt(message)
    }

    /// Fail the directory sync after the next persistent rename replaces the registry
    /// on this thread.
    #[cfg(feature = "failpoints")]
    #[doc(hidden)]
    pub fn fail_next_rename_registry_sync() {
        FAIL_NEXT_RENAME_REGISTRY_SYNC.set(true);
    }

    /// Fail to reopen the store during the next persistent rename recovery on this thread.
    #[cfg(feature = "failpoints")]
    #[doc(hidden)]
    pub fn fail_next_rename_recovery_reopen() {
        rename::FAIL_AT.set(1 << rename::FAIL_ROLLBACK_REOPEN);
    }

    /// Rename an alias, retaining its UUID. Persistent datasets must have no live
    /// handles, including branch handles, so that the old store can be closed. As in
    /// [`delete`](Self::delete), the dataset's own views workers do not count.
    pub fn rename(&self, from: &str, to: &str) -> Result<Dataset> {
        self.rename_observed(from, to, |_| {})
    }

    /// Notify the server at the same managed close boundary as
    /// [`Self::delete_observed`] and just before the destination becomes visible,
    /// including when recovery publishes it after an I/O error. Recovery also reports
    /// when the registry names the destination but leaves it closed. In-memory renames
    /// preserve their opening and only notify before publication.
    #[doc(hidden)]
    pub fn rename_observed(
        &self,
        from: &str,
        to: &str,
        mut observe: impl FnMut(RenameEvent<'_>),
    ) -> Result<Dataset> {
        let _g = self.manage()?;
        self.require_determinate_registry(from)?;
        self.available(to, true)?;
        if self.is_opening(from) || self.inner.expected.lock().contains_key(from) {
            return Err(Error::Conflict(format!("dataset /{from} is opening")));
        }
        if self.reserved_by(from).is_some() {
            return Err(Error::Conflict(format!("dataset /{from} is reserved")));
        }
        let mut runtimes = Vec::new();
        let paused = self.pause_managed_views(from, &mut runtimes)?;
        let mut map = Some(self.inner.entries.write());
        let mut entry = {
            let map = map.as_mut().expect("entries");
            let entry = map
                .get(from)
                .ok_or_else(|| Error::NotFound(format!("no dataset /{from}")))?;
            if entry.attached {
                return Err(Error::Conflict(
                    "an attached dataset cannot be renamed".into(),
                ));
            }
            if entry.kind == DatasetKind::Persistent && entry.dataset.in_use() {
                return Err(Error::Conflict(format!(
                    "dataset /{from} still has live handles"
                )));
            }
            if entry.kind == DatasetKind::Persistent {
                rename::check_prepare(self.dir().expect("persistent catalog"), from)?;
            }
            #[cfg(test)]
            lifecycle_tests::before_close_hook();
            map.remove(from).expect("checked")
        };
        if entry.kind == DatasetKind::Memory {
            drop(map);
            if let Some(dir) = self.dir() {
                let mut registry = self.registry_locked();
                let index = registry
                    .datasets
                    .partition_point(|row| row.name.as_str() < to);
                registry.datasets.insert(
                    index,
                    RegistryEntry {
                        name: to.into(),
                        kind: DatasetKind::Memory,
                        id: None,
                        revision: None,
                        reasoning: Some(SavedRecord::Open(
                            entry.dataset.state().recorded_reasoning(),
                        )),
                    },
                );
                if let Err(e) = self
                    .replace_registry_locked(dir, &registry)
                    .and_then(|()| sync_dir(dir))
                {
                    self.inner.entries.write().insert(from.into(), entry);
                    return Err(e);
                }
            }
            entry.dataset.alias = Some(Arc::from(to));
            self.apply_index_settings_source(to, entry.dataset.store());
            observe(RenameEvent::Publishing(entry.dataset.state().open_id));
            self.inner.entries.write().insert(to.into(), entry);
            return Ok(self.get(to).expect("renamed"));
        }
        let dir = self.dir().expect("persistent catalog");
        let id = entry.dataset.dataset_id();
        let revision = entry.revision;
        self.hold_closing_locked(from, &entry.dataset, revision);
        let closed = {
            let _disposing = self.disposal_scope();
            entry.dataset.close_for_disposal(
                || drop(map.take()),
                |id, store| observe(RenameEvent::Closed(id, store)),
            )
        };
        drop(paused);
        let reasoning = match closed {
            Ok(reasoning) => reasoning,
            Err(refused) => {
                self.inner.detached.lock().remove(from);
                let dataset = refused.dataset;
                map.as_mut()
                    .expect("refusal retains entries exclusion")
                    .insert(
                        from.into(),
                        Entry {
                            dataset,
                            kind: entry.kind,
                            attached: entry.attached,
                            revision,
                        },
                    );
                drop(map.take());
                if let Some(panic) = refused.panic {
                    std::panic::resume_unwind(panic);
                }
                return Err(Error::Conflict(format!(
                    "dataset /{from} still has live handles"
                )));
            }
        };
        let original = Detached {
            lazy: None,
            id: Some(id),
            revision,
            reasoning: reasoning.into(),
        };
        if let Err(error) = self
            .database_dir(from)
            .and_then(|root| Store::pin_before_root_move(&root))
            .and_then(|()| rename::prepare(dir, from, to, id))
        {
            return Err(self.roll_back_rename(from, to, original, error, &mut observe));
        }
        let old = self.database_dir(from)?;
        let new = self.database_dir(to)?;
        rename::crash_point(1)?;
        let moved = std::fs::rename(&old, &new);
        if moved.is_ok() {
            rename::crash_point(2)?;
        }
        let result = moved.map_err(Error::from).and_then(|()| {
            sync_dir(old.parent().expect("database parent"))?;
            rename::fail_point(rename::FAIL_AFTER_MOVE)?;
            // Publish the reopened store only once the registry names it.
            let ds = self.open_existing_dataset(to, Some(id))?;
            {
                let mut detached = self.inner.detached.lock();
                detached.remove(from);
                detached.insert(
                    to.into(),
                    Detached {
                        lazy: None,
                        id: Some(id),
                        revision,
                        reasoning: ds.reasoning_record().into(),
                    },
                );
            }
            self.replace_registry_locked(dir, &self.registry_locked())?;
            rename::sync_registry(dir)?;
            observe(RenameEvent::Publishing(ds.state().open_id));
            self.publish_reattached_with_revision(to, ds, revision);
            Ok(())
        });
        if let Err(e) = result {
            return Err(self.roll_back_rename(from, to, original, e, &mut observe));
        }
        rename::crash_point(3)?;
        rename::finish(&RecoveryDir::open(dir)?)?;
        Ok(self.get(to).expect("renamed"))
    }
    /// Put a failed persistent rename back as `config.json` records it. When the store
    /// cannot be reopened, the dataset stays registered in `config.json`, later saves
    /// keep it there, and the next [`Catalog::open`] recovers the directory.
    fn roll_back_rename(
        &self,
        from: &str,
        to: &str,
        original: Detached,
        err: Error,
        observe: &mut impl FnMut(RenameEvent<'_>),
    ) -> Error {
        let dir = self.dir().expect("persistent catalog");
        let registered = read_registry(dir).ok().and_then(|r| {
            r.datasets
                .into_iter()
                .find(|e| e.name == from || e.name == to)
        });
        let reopened = (|| {
            let databases = self.inner.databases.as_ref().expect("persistent catalog");
            rename::recover(&RecoveryDir::open(dir)?, databases)?;
            let registration = registered
                .as_ref()
                .ok_or_else(|| Error::Corrupt("renamed dataset is unregistered".into()))?;
            let name = &registration.name;
            let rev = registration.revision.or(original.revision);
            rename::fail_point(rename::FAIL_ROLLBACK_REOPEN)?;
            self.reattach_locked_with_revision(name, original.id, rev, |ds| {
                if name == to {
                    observe(RenameEvent::Publishing(ds.state().open_id));
                }
            })
        })();
        let mut detached = self.inner.detached.lock();
        detached.remove(from);
        detached.remove(to);
        match reopened {
            Ok(()) => err,
            Err(again) => {
                let (name, registration) = match registered {
                    Some(r) => (
                        r.name,
                        Detached {
                            lazy: None,
                            id: original.id,
                            revision: r.revision.or(original.revision),
                            reasoning: r.reasoning.into(),
                        },
                    ),
                    None => (from.to_string(), original),
                };
                detached.insert(name.clone(), registration);
                drop(detached);
                if name == to {
                    observe(RenameEvent::DestinationDetached);
                }
                Error::Corrupt(format!(
                    "renaming /{from} to /{to} failed: {err}; reopening the dataset failed too: \
                     {again}. config.json still registers it as /{name}, and opening the \
                     catalog again recovers its directory"
                ))
            }
        }
    }
    pub fn reserve(&self, name: &str, kind: ReservationKind, holder: &str) -> Result<Reservation> {
        let _g = self.manage()?;
        // Restore may reserve an existing managed dataset for an in-place swap.
        if kind == ReservationKind::Restore && self.get(name).is_some() {
            if self.reserved_by(name).is_some() {
                return Err(Error::Conflict(format!(
                    "dataset /{name} is already reserved"
                )));
            }
        } else {
            self.available(name, true)?;
        }
        self.inner
            .reservations
            .lock()
            .insert(name.into(), (kind, holder.into()));
        Ok(Reservation {
            catalog: self.clone(),
            name: name.into(),
            holder: holder.into(),
        })
    }
    pub fn reserved_by(&self, name: &str) -> Option<String> {
        self.inner
            .reservations
            .lock()
            .get(name)
            .map(|(_, h)| h.clone())
    }
    pub fn restoring_by(&self, name: &str) -> Option<String> {
        self.inner
            .reservations
            .lock()
            .get(name)
            .filter(|(k, _)| *k == ReservationKind::Restore)
            .map(|(_, h)| h.clone())
    }
    fn check_reservation(&self, r: &Reservation) -> Result<()> {
        if !Arc::ptr_eq(&self.inner, &r.catalog.inner) {
            return Err(Error::invalid("reservation belongs to another catalog"));
        }
        if self.get(r.name()).is_some() {
            return Err(Error::Conflict(format!(
                "dataset /{} already exists",
                r.name()
            )));
        }
        Ok(())
    }
    pub(crate) fn adopt(&self, reservation: Reservation) -> Result<Dataset> {
        let _g = self.manage()?;
        self.check_reservation(&reservation)?;
        let name = reservation.name();
        let result = self
            .open_existing_dataset(name, None)
            .map_err(RegistryCommitError::BeforeReplace)
            .and_then(|dataset| {
                self.commit_staged_dataset_locked(name, dataset, Some(Uuid::new_v4()))
            });
        match result {
            Ok(dataset) => Ok(dataset),
            Err(RegistryCommitError::BeforeReplace(error)) => {
                let _ = std::fs::remove_dir_all(self.database_dir(name)?);
                Err(error)
            }
            Err(RegistryCommitError::Indeterminate(error)) => Err(error),
        }
    }
    pub(crate) fn adopt_memory(
        &self,
        reservation: Reservation,
        store: Store,
        reasoning: Option<crate::reasoning::ReasoningRecord>,
        origin: serde_json::Value,
    ) -> Result<Dataset> {
        let _g = self.manage()?;
        self.check_reservation(&reservation)?;
        let name = reservation.name();
        let opts = DatasetOptions {
            origin: Some(origin),
            ..self.dataset_options(name)
        };
        self.apply_index_settings_source(name, &store);
        self.apply_embedding_environment(&store);
        let ds = Dataset::from_store_with(store, opts);
        ds.state().restore_reasoning(reasoning)?;
        self.inner.entries.write().insert(
            name.into(),
            Entry {
                dataset: ds.clone(),
                kind: DatasetKind::Memory,
                attached: false,
                revision: None,
            },
        );
        if let Err(e) = self.save_locked() {
            self.inner.entries.write().remove(name);
            return Err(e);
        }
        Ok(ds)
    }
    pub fn clone_dataset(
        &self,
        src: &str,
        dst: &str,
        req: &CloneRequest,
        ctl: &crate::task::Control,
    ) -> Result<Dataset> {
        self.clone_dataset_reported(src, dst, req, ctl)
            .map(|(ds, _)| ds)
    }
    /// [`Catalog::clone_dataset`] with the report of what the clone copied, which the
    /// language bindings return.
    #[doc(hidden)]
    pub fn clone_dataset_reported(
        &self,
        src: &str,
        dst: &str,
        req: &CloneRequest,
        ctl: &crate::task::Control,
    ) -> Result<(Dataset, crate::store::CloneReport)> {
        let r = self.reserve(dst, ReservationKind::Clone, "clone")?;
        let ds = self
            .get(src)
            .ok_or_else(|| Error::NotFound(format!("no dataset /{src}")))?;
        self.clone_from_reserved(&ds, r, req, ctl)
    }
    /// Execute a clone under a reservation made before queuing a task.
    pub fn clone_reserved(
        &self,
        src: &str,
        r: Reservation,
        req: &CloneRequest,
        ctl: &crate::task::Control,
    ) -> Result<Dataset> {
        let ds = self
            .get(src)
            .ok_or_else(|| Error::NotFound(format!("no dataset /{src}")))?;
        self.clone_from_reserved(&ds, r, req, ctl).map(|(ds, _)| ds)
    }
    #[doc(hidden)]
    pub fn clone_from_reserved(
        &self,
        ds: &Dataset,
        r: Reservation,
        req: &CloneRequest,
        ctl: &crate::task::Control,
    ) -> Result<(Dataset, crate::store::CloneReport)> {
        ctl.check()?;
        self.check_reservation(&r)?;
        // Refuse before the copy publishes a directory that adopt could not register.
        self.check_manageable()?;
        let kind = req.kind.unwrap_or(if ds.store().root().is_some() {
            DatasetKind::Persistent
        } else {
            DatasetKind::Memory
        });
        let (dataset, report) = match kind {
            DatasetKind::Persistent => {
                let dst = self.database_dir(r.name())?;
                let tmp = dst
                    .parent()
                    .expect("database parent")
                    .join(format!(".clone-{}", Uuid::new_v4()));
                let report =
                    crate::cloning::clone_into_controlled(crate::cloning::CloneIntoRequest {
                        store: ds.store(),
                        name: ds.name().unwrap_or(""),
                        reasoning: ds.reasoning_record(),
                        tmp: &tmp,
                        dst: &dst,
                        spec: &req.spec,
                        progress: ctl.part(0.0, 0.95).progress.as_fn(),
                        cancel: Some(ctl.cancel.flag()),
                        control: Some(ctl),
                    })
                    .map_err(component)?;
                (self.adopt(r)?, report)
            }
            DatasetKind::Memory => {
                let c = ds.clone_to_memory_with(r.name(), &req.spec, &ctl.part(0.0, 0.95))?;
                (
                    self.adopt_memory(r, c.store, c.reasoning, c.origin)?,
                    c.report,
                )
            }
        };
        ctl.progress.report(1.0, "registered");
        Ok((dataset, report))
    }
    /// Adopt only a complete and verified transfer under the reserved name.
    pub fn import_archive_reserved(
        &self,
        input: impl std::io::Read,
        reservation: Reservation,
        options: &crate::store::StoreOptions,
        ctl: &crate::task::Control,
        before_publish: impl FnOnce() -> crate::Result<()>,
    ) -> Result<(Dataset, crate::store::CloneReport)> {
        self.check_reservation(&reservation)?;
        self.check_manageable()?;
        let dst = self.database_dir(reservation.name())?;
        ctl.check()?;
        let report = crate::store::Store::import_archive_with(
            input,
            &dst,
            options,
            &crate::store::CloneOptions {
                cancel: Some(ctl.cancel.flag()),
                deadline: ctl.deadline,
                progress: ctl.progress.as_fn(),
                ..Default::default()
            },
            self.inner.pool.as_ref(),
            before_publish,
        )?;
        Ok((self.adopt(reservation)?, report))
    }

    pub fn backup_files(&self) -> Result<Vec<BackupFile>> {
        let Some(dir) = self.dir() else {
            return Ok(Vec::new());
        };
        let rd = match std::fs::read_dir(dir.join("backups")) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut files = Vec::new();
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && e.file_type()?.is_file() {
                files.push(BackupFile {
                    name,
                    path: e.path(),
                });
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }
    /// The registered datasets this catalog keeps closed, with the reason (name,
    /// message). A dataset is refused when it failed to open, for instance because its
    /// files are in a format this release does not read, or when a rename could not
    /// reopen it.
    pub fn refused(&self) -> Vec<(String, String)> {
        self.inner
            .refused
            .lock()
            .iter()
            .map(|(n, r)| (n.clone(), r.message.clone()))
            .collect()
    }
    /// [`refused`](Self::refused) with the kind of each refusal.
    pub fn refusals(&self) -> Vec<(String, Refusal)> {
        self.inner
            .refused
            .lock()
            .iter()
            .map(|(n, r)| (n.clone(), r.clone()))
            .collect()
    }
    /// The datasets the registry names that are not open now: one closed for a swap or
    /// a rename, and one left closed by a rename or restore whose recovery failed until
    /// the catalog opens again. [`list`](Self::list) leaves them out.
    pub fn closed(&self) -> Vec<String> {
        self.inner.detached.lock().keys().cloned().collect()
    }
    /// Why the registered dataset `name` is kept closed, if it is.
    pub fn refusal(&self, name: &str) -> Option<Refusal> {
        self.inner.refused.lock().get(name).cloned()
    }
    /// The identity that the registry records for the registered and closed dataset
    /// `name`, if it records one.
    #[cfg(test)]
    pub(crate) fn closed_id(&self, name: &str) -> Option<Uuid> {
        self.inner.detached.lock().get(name).and_then(|d| d.id)
    }
    /// Write `config.json` again, with each dataset's current reasoning record. The
    /// catalog saves after its own changes. Programs that change a dataset's reasoning
    /// record outside the catalog call this to persist it.
    pub fn save(&self) -> Result<()> {
        let _g = self.manage()?;
        self.save_locked()
    }
    fn registry_locked(&self) -> Registry<SavedRecord> {
        let mut datasets: Vec<_> = self
            .inner
            .entries
            .read()
            .iter()
            .filter(|(_, e)| !e.attached)
            .map(|(name, e)| RegistryEntry {
                name: name.clone(),
                kind: e.kind,
                id: (e.kind == DatasetKind::Persistent).then(|| e.dataset.dataset_id()),
                revision: (e.kind == DatasetKind::Persistent)
                    .then_some(e.revision)
                    .flatten(),
                reasoning: Some(SavedRecord::Open(e.dataset.state().recorded_reasoning())),
            })
            .collect();
        // A dataset closed for a swap or after a failed rename is still registered.
        for (name, d) in self.inner.detached.lock().iter() {
            if !datasets.iter().any(|e| &e.name == name) {
                datasets.push(RegistryEntry {
                    name: name.clone(),
                    kind: DatasetKind::Persistent,
                    id: d.id,
                    revision: d.revision,
                    reasoning: Some(SavedRecord::Closed(d.reasoning.clone())),
                });
            }
        }
        datasets.sort_by(|a, b| a.name.cmp(&b.name));
        let mut deleted = self.inner.deleted.lock().clone();
        for id in datasets.iter().filter_map(|e| e.id) {
            deleted.ids.remove(&id);
        }
        Registry { datasets, deleted }
    }
    fn replace_registry_locked(&self, dir: &Path, registry: &Registry<SavedRecord>) -> Result<()> {
        #[cfg(test)]
        if FAIL_REGISTRY_REPLACE.get() > 0 {
            FAIL_REGISTRY_REPLACE.set(FAIL_REGISTRY_REPLACE.get() - 1);
            return Err(std::io::Error::other("injected registry replace failure").into());
        }
        let _intent_lock = self.inner.delete_intents.lock();
        delete::settle_reused_identities(dir, registry)?;
        registry.replace(dir)?;
        // A replacement may retire old proofs. The delete path also carries
        // forward additions once the replacement is visible.
        self.inner
            .deleted
            .lock()
            .ids
            .retain(|id| registry.deleted.ids.contains(id));
        Ok(())
    }

    fn save_locked(&self) -> Result<()> {
        let Some(dir) = self.dir() else { return Ok(()) };
        self.replace_registry_locked(dir, &self.registry_locked())?;
        sync_dir(dir)
    }

    fn commit_delete_registry(
        &self,
        dir: &Path,
        id: Option<Uuid>,
    ) -> std::result::Result<(), RegistryCommitError> {
        let mut next = self.registry_locked();
        if let Some(id) = id
            && self
                .inner
                .entries
                .read()
                .values()
                .all(|e| e.dataset.dataset_id() != id)
            && self
                .inner
                .detached
                .lock()
                .values()
                .all(|e| e.id != Some(id))
        {
            next.deleted.ids.insert(id);
        }
        delete_fail_point(DELETE_SAVE_BEFORE_REPLACE)
            .and_then(|()| self.replace_registry_locked(dir, &next))
            .map_err(RegistryCommitError::BeforeReplace)?;
        // Further saves must preserve the replacement even if its sync fails.
        // The management gate excludes reconciliation until the caller records
        // an indeterminate commit, which blocks reconciliation until reopen.
        *self.inner.deleted.lock() = next.deleted;
        delete_fail_point(DELETE_SAVE_SYNC)
            .and_then(|()| sync_dir(dir))
            .map_err(RegistryCommitError::Indeterminate)?;
        Ok(())
    }

    // The management gate keeps the new store invisible until its registry row
    // is durable. If the replacement became visible, preserve the store bytes.
    fn commit_staged_dataset_locked(
        &self,
        name: &str,
        dataset: Dataset,
        revision: Option<Uuid>,
    ) -> std::result::Result<Dataset, RegistryCommitError> {
        let dir = self.dir().expect("persistent catalog");
        let mut registry = self.registry_locked();
        let entry = RegistryEntry {
            name: name.into(),
            kind: DatasetKind::Persistent,
            id: Some(dataset.dataset_id()),
            revision,
            reasoning: Some(SavedRecord::Open(dataset.state().recorded_reasoning())),
        };
        match registry
            .datasets
            .binary_search_by(|row| row.name.as_str().cmp(name))
        {
            Ok(index) => registry.datasets[index] = entry,
            Err(index) => registry.datasets.insert(index, entry),
        }
        self.replace_registry_locked(dir, &registry)
            .map_err(RegistryCommitError::BeforeReplace)?;
        let sync_res = {
            #[cfg(feature = "failpoints")]
            let fail = self
                .inner
                .fail_next_restore_registry_sync
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            #[cfg(not(feature = "failpoints"))]
            let fail = false;
            if fail {
                Err(std::io::Error::other("injected restore registry sync failure").into())
            } else {
                sync_restored_registry(dir)
            }
        };
        if let Err(error) = sync_res {
            let message = format!("the registry commit for /{name} is indeterminate: {error}");
            self.hold_closing_locked(name, &dataset, revision);
            self.inner
                .pending_registry_commits
                .lock()
                .insert(name.into());
            self.inner.refused.lock().insert(
                name.into(),
                Refusal {
                    message: message.clone(),
                    kind: "recovery",
                },
            );
            return Err(RegistryCommitError::Indeterminate(Error::Corrupt(message)));
        }
        self.publish_reattached_with_revision(name, dataset.clone(), revision);
        Ok(dataset)
    }

    /// Take a managed persistent dataset out of the lookup map for an in-place
    /// restore. It stays registered in what [`save`](Self::save) writes until it is
    /// reinserted or reattached.
    pub(crate) fn detach_for_swap(&self, name: &str) -> Result<Option<Dataset>> {
        let _g = self.manage()?;
        let mut map = self.inner.entries.write();
        if !map
            .get(name)
            .is_some_and(|e| e.kind == DatasetKind::Persistent && !e.attached)
        {
            return Ok(None);
        }
        let Some(entry) = map.remove(name) else {
            return Ok(None);
        };
        let ds = entry.dataset;
        self.inner.detached.lock().insert(
            name.into(),
            Detached {
                lazy: None,
                id: Some(ds.dataset_id()),
                revision: entry.revision,
                reasoning: ds.reasoning_record().into(),
            },
        );
        Ok(Some(ds))
    }
    /// Ensure the detached predecessor has a durable identity and revision in
    /// `config.json` before an in-place swap renames its directories.
    pub(crate) fn bind_swap_revision(&self, name: &str, id: Uuid) -> Result<Uuid> {
        let _g = self.manage()?;
        self.require_determinate_registry(name)?;
        let (revision, needs_save) = {
            let detached = self.inner.detached.lock();
            let entry = detached.get(name).ok_or_else(|| {
                Error::Corrupt(format!("dataset /{name} is not detached for swap"))
            })?;
            let needs_save = entry.id != Some(id) || entry.revision.is_none();
            let revision = entry.revision.unwrap_or_else(Uuid::new_v4);
            (revision, needs_save)
        };
        if let Some(dir) = self.dir() {
            if needs_save {
                let mut registry = self.registry_locked();
                let row = registry
                    .datasets
                    .iter_mut()
                    .find(|row| row.name == name && row.kind == DatasetKind::Persistent)
                    .ok_or_else(|| {
                        Error::Corrupt(format!("dataset /{name} has no persistent registry row"))
                    })?;
                row.id = Some(id);
                row.revision = Some(revision);
                self.replace_registry_locked(dir, &registry)?;
                sync_dir(dir)?;
            } else {
                // Ensure a previously visible revision is durable before rename 1.
                sync_dir(dir)?;
            }
        }
        let mut detached = self.inner.detached.lock();
        if let Some(entry) = detached.get_mut(name) {
            entry.id = Some(id);
            entry.revision = Some(revision);
        }
        Ok(revision)
    }
    /// Record a recovery refusal when live rollback after a pre-replacement swap
    /// error cannot move the directories back, keeping the predecessor detached.
    pub(crate) fn mark_swap_rollback_failed(&self, name: &str, message: String) {
        let _g = self.manage_internal();
        self.inner.refused.lock().insert(
            name.into(),
            Refusal {
                message,
                kind: "recovery",
            },
        );
    }
    /// Put back a dataset taken out by [`detach_for_swap`](Self::detach_for_swap).
    /// Only swap recovery calls it, outside any disposal and without the lock, so it
    /// cannot be refused.
    pub(crate) fn reinsert(&self, name: &str, ds: Dataset) {
        let _g = self.manage_internal();
        let revision = self
            .inner
            .detached
            .lock()
            .remove(name)
            .and_then(|d| d.revision);
        self.inner.entries.write().insert(
            name.into(),
            Entry {
                dataset: ds,
                kind: DatasetKind::Persistent,
                attached: false,
                revision,
            },
        );
    }
    pub(crate) fn reattach(&self, name: &str) -> Result<Dataset> {
        let _g = self.manage()?;
        self.reattach_locked(name, None)?;
        Ok(self.get(name).expect("reattached"))
    }
    fn commit_restored_dataset(
        &self,
        name: &str,
        expected: Option<Uuid>,
        revision: Uuid,
    ) -> std::result::Result<Dataset, RegistryCommitError> {
        let _g = self.manage().map_err(RegistryCommitError::BeforeReplace)?;
        self.require_determinate_registry(name)
            .map_err(RegistryCommitError::BeforeReplace)?;
        if self.get(name).is_some() {
            return Err(RegistryCommitError::BeforeReplace(Error::Conflict(
                format!("dataset '{name}' already exists"),
            )));
        }
        // None allows a genuine legacy restored root to supply its own identity.
        let dataset = self
            .open_existing_dataset(name, expected)
            .map_err(|error| {
                RegistryCommitError::BeforeReplace(Error::Corrupt(format!(
                    "the restored /{name} does not open: {error:#}"
                )))
            })?;
        self.commit_staged_dataset_locked(name, dataset, Some(revision))
    }
    fn reattach_locked(&self, name: &str, expected: Option<Uuid>) -> Result<()> {
        let revision = self
            .inner
            .detached
            .lock()
            .get(name)
            .and_then(|detached| detached.revision);
        self.reattach_locked_with_revision(name, expected, revision, |_| {})
    }
    fn reattach_locked_with_revision(
        &self,
        name: &str,
        expected: Option<Uuid>,
        revision: Option<Uuid>,
        before_publish: impl FnOnce(&Dataset),
    ) -> Result<()> {
        self.require_determinate_registry(name)?;
        if self.get(name).is_some() {
            return Err(Error::Conflict(format!("dataset '{name}' already exists")));
        }
        let expected = expected.or_else(|| {
            self.inner
                .detached
                .lock()
                .get(name)
                .and_then(|detached| detached.id)
        });
        let ds = self.open_existing_dataset(name, expected)?;
        before_publish(&ds);
        self.publish_reattached_with_revision(name, ds, revision);
        Ok(())
    }
    fn publish_reattached(&self, name: &str, ds: Dataset) {
        let revision = self
            .inner
            .detached
            .lock()
            .get(name)
            .and_then(|detached| detached.revision);
        self.publish_reattached_with_revision(name, ds, revision);
    }
    fn publish_reattached_with_revision(&self, name: &str, ds: Dataset, revision: Option<Uuid>) {
        self.inner.entries.write().insert(
            name.into(),
            Entry {
                dataset: ds,
                kind: DatasetKind::Persistent,
                attached: false,
                revision,
            },
        );
        self.inner.detached.lock().remove(name);
        self.inner.refused.lock().remove(name);
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BackupFile {
    pub name: String,
    pub path: PathBuf,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "ui"
        && name != "$"
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !name.starts_with('.')
}
/// Names that a new dataset cannot take, because a server route has them in the position
/// of a dataset name (`/$/sources/storage`).
pub const RESERVED_NAMES: &[&str] = &["storage"];

/// Refuse a reserved name for a dataset that is created, cloned, restored or renamed.
pub fn check_new_name(name: &str) -> Result<()> {
    if RESERVED_NAMES.contains(&name) {
        return Err(Error::invalid(format!(
            "the dataset name '{name}' is reserved for a server route"
        )));
    }
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(Error::invalid(format!("invalid dataset name '{name}'")))
    }
}
fn read_registry(dir: &Path) -> Result<Registry> {
    Ok(read_registry_at(&RecoveryDir::open(dir)?)?.unwrap_or_default())
}

fn read_registry_at(dir: &RecoveryDir) -> Result<Option<Registry>> {
    read_registry_with_locations(dir, None)
}

/// Identity checks during a save or delete only need the row headers. Serde
/// skips each reasoning value directly from the buffered registry descriptor.
fn read_registry_identities(dir: &RecoveryDir) -> Result<Option<Registry<serde::de::IgnoredAny>>> {
    open_registry(dir)?
        .map(|file| registry_identities(&file))
        .transpose()
}

fn registry_identities(file: &File) -> Result<Registry<serde::de::IgnoredAny>> {
    #[derive(Deserialize)]
    struct Index {
        format: Option<serde_json::Value>,
        datasets: Vec<RegistryEntry<serde::de::IgnoredAny>>,
        #[serde(default, rename = "deletedOrigins")]
        deleted: DeletedOrigins,
    }
    let mut input = BufReader::new(file);
    let index: Index = match serde_json::from_reader(&mut input) {
        Ok(index) => index,
        Err(error) => {
            // A newer format may have changed the row shape as well.
            input.rewind()?;
            if let Ok(header) = serde_json::from_reader::<_, RegistryHeader>(input) {
                header.version()?;
            }
            return Err(Error::Corrupt(format!("{CONFIG_FILE}: {error}")));
        }
    };
    let registry = Registry {
        datasets: index.datasets,
        deleted: index.deleted,
    };
    validate_registry(
        RegistryHeader {
            format: index.format,
            deleted: None,
        }
        .version()?,
        &registry,
    )?;
    Ok(registry)
}

fn open_registry(dir: &RecoveryDir) -> Result<Option<File>> {
    match dir.open_file(OsStr::new(CONFIG_FILE), false) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            Err(Error::Corrupt(format!("{CONFIG_FILE}: {error}")))
        }
        Err(error) => Err(error.into()),
    }
}

fn read_registry_with_locations(
    dir: &RecoveryDir,
    locations: Option<&mut BTreeMap<String, RegistryRecord>>,
) -> Result<Option<Registry>> {
    let Some(mut file) = open_registry(dir)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let corrupt = |error| Error::Corrupt(format!("{CONFIG_FILE}: {error}"));
    let header: RegistryHeader = serde_json::from_slice(&bytes).map_err(corrupt)?;
    let format = header.version()?;
    let registry: Registry = serde_json::from_slice(&bytes).map_err(corrupt)?;
    validate_registry(format, &registry)?;
    if let Some(locations) = locations
        && registry
            .datasets
            .iter()
            .any(|e| e.kind == DatasetKind::Persistent && e.reasoning.is_some())
    {
        // Borrow the raw JSON values to locate the validated records in the
        // same immutable file. Nothing from the input buffer escapes this call.
        #[derive(Deserialize)]
        struct Spans<'a> {
            #[serde(borrow)]
            datasets: Vec<Row<'a>>,
        }
        #[derive(Deserialize)]
        struct Row<'a> {
            #[serde(borrow)]
            reasoning: Option<&'a serde_json::value::RawValue>,
        }
        let spans: Spans<'_> = serde_json::from_slice(&bytes).map_err(corrupt)?;
        let file = Arc::new(Mutex::new(file));
        for (row, span) in registry.datasets.iter().zip(spans.datasets) {
            if row.kind == DatasetKind::Persistent
                && let Some(raw) = span.reasoning
            {
                let value = raw.get();
                locations.insert(
                    row.name.clone(),
                    RegistryRecord {
                        file: file.clone(),
                        offset: (value.as_ptr().addr() - bytes.as_ptr().addr()) as u64,
                        len: value.len() as u64,
                    },
                );
            }
        }
    }
    Ok(Some(registry))
}
#[derive(Deserialize)]
struct RegistryHeader {
    format: Option<serde_json::Value>,
    #[serde(rename = "deletedOrigins")]
    deleted: Option<DeletedOriginsHeader>,
}

#[derive(Deserialize)]
struct DeletedOriginsHeader {
    format: u32,
}

impl RegistryHeader {
    fn version(self) -> Result<u32> {
        // Older catalog registries omit the version and persistent identities.
        let version = crate::formats::check_settings(
            CONFIG_FILE,
            &serde_json::json!({ "format": self.format }),
        )?;
        if let Some(header) = self.deleted {
            check_deleted_format(header.format)?;
        }
        Ok(version)
    }
}

fn check_deleted_format(format: u32) -> Result<()> {
    if format != 1 {
        return Err(Error::Unsupported(format!(
            "{CONFIG_FILE}: unknown deletedOrigins format {format}"
        )));
    }
    Ok(())
}

fn validate_registry<R>(format: u32, registry: &Registry<R>) -> Result<()> {
    check_deleted_format(registry.deleted.format)?;
    let mut names = BTreeSet::new();
    for entry in &registry.datasets {
        check_name(&entry.name)?;
        if format < 3 && entry.revision.is_some() {
            return Err(Error::Corrupt(format!(
                "{CONFIG_FILE}: swap revision for '{}' requires format 3",
                entry.name,
            )));
        }
        if !names.insert(&entry.name) {
            return Err(Error::Corrupt(format!(
                "duplicate dataset '{}' in {CONFIG_FILE}",
                entry.name,
            )));
        }
    }
    Ok(())
}

/// Take the catalog lock of a data directory without opening its datasets, for offline
/// commands on a stopped server. The lock is held until the returned guard is dropped.
/// A running server holds it, so this fails with [`Error::Locked`] while one runs.
pub fn lock_data_dir(dir: &Path) -> Result<ProcessLock> {
    lock_dir(dir)
}

/// Take `catalog.lock` in `dir`. The guard unlocks the file when the process that took
/// it drops it, as the store's `sparkles.lock` does, so a child forked before exec cannot
/// keep the catalog locked after the owner has closed it.
pub(crate) fn lock_dir(dir: &Path) -> Result<ProcessLock> {
    let lock = recovery_lock(dir)?;
    recovery::check_pending(dir)?;
    lock.set_len(0)?;
    writeln!(&*lock, "{}", std::process::id())?;
    lock.sync_all()?;
    Ok(lock)
}

fn recovery_lock(dir: &Path) -> Result<ProcessLock> {
    let mut file = RecoveryDir::open(dir)?.open_file(OsStr::new("catalog.lock"), true)?;
    match file.try_lock() {
        Ok(()) => {
            let file = ProcessLock::from_locked_file(file);
            #[cfg(unix)]
            RecoveryDir::open(dir)?.verify_entry(OsStr::new("catalog.lock"), &file)?;
            Ok(file)
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            let mut pid = String::new();
            let _ = file.read_to_string(&mut pid);
            Err(Error::Locked {
                path: dir.to_path_buf(),
                pid: pid.trim().parse().ok(),
            })
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
/// Prefix of a deleted dataset's directory while it is being removed.
const TRASH_PREFIX: &str = ".deleted-";
// Existing retained-restore convention: unresolved moves are never trash.
pub(super) const KEPT_PREFIX: &str = ".kept-";
enum RegistryCommitError {
    BeforeReplace(Error),
    Indeterminate(Error),
}

struct DeleteMoveError {
    error: Error,
    reopen: bool,
}

enum MoveError {
    Rollback(DeleteMoveError),
    #[cfg(test)]
    Crash(Error),
}

/// A dataset that [`Catalog::delete_identified`] deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Deleted {
    /// The identity of the deleted dataset. A registry row written before rows recorded
    /// identities has none, and is deleted only when its root is already missing.
    pub id: Option<Uuid>,
}

/// A committed delete's root, moved aside for removal after the management gate.
type StagedDelete<'a> = (&'a RecoveryDir, MovedToTrash, delete::DeleteIntent);

/// The conflict for a closed dataset whose root the delete cannot verify. It names no
/// path and no parser error, since callers that are not server administrators read it.
/// The operator log records what was found.
fn unverified_closed_root(name: &str) -> Error {
    Error::Conflict(format!(
        "dataset /{name} cannot be deleted while it is closed, because its root cannot be verified against its registration. Stop the server, then remove the dataset's directory and its row in {CONFIG_FILE}"
    ))
}

/// What a delete puts back when it fails before its registry commit.
enum DeleteRollback {
    /// Reopen the dataset that the delete closed.
    Reopen,
    /// Keep the dataset registered and closed under its refusal, which stays in place
    /// until the registry commit.
    Closed(Option<Uuid>),
}

struct MovedToTrash {
    staged: delete::LockedDeleteDir,
    /// The trash name was synchronized, so startup can clean it without the journal.
    synchronized_as_trash: bool,
}

const DELETE_BEFORE_MOVE: u8 = 1;
const DELETE_STAGE_SYNC: u8 = 2;
const DELETE_ROLLBACK_MOVE: u8 = 3;
const DELETE_ROLLBACK_SYNC: u8 = 4;
const DELETE_TRASH_RENAME: u8 = 5;
const DELETE_TRASH_SYNC: u8 = 6;
const DELETE_SAVE_SYNC: u8 = 7;
const DELETE_SAVE_BEFORE_REPLACE: u8 = 8;
const DELETE_MISSING_ROOT_SYNC: u8 = 9;
#[cfg(test)]
thread_local! {
    static DELETE_FAIL: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
}
fn delete_fail_point(point: u8) -> Result<()> {
    #[cfg(test)]
    if DELETE_FAIL.get() & (1u16 << point) != 0 {
        return Err(std::io::Error::other(format!("injected delete stage {point}")).into());
    }
    #[cfg(not(test))]
    let _ = point;
    Ok(())
}

fn restore_delete_root(
    databases: &RecoveryDir,
    intent: &delete::DeleteIntent,
    staged: &mut delete::LockedDeleteDir,
) -> Result<()> {
    delete_fail_point(DELETE_ROLLBACK_MOVE)?;
    staged.ensure_locked(intent.id)?;
    staged.rename(databases, &intent.name)?;
    delete_fail_point(DELETE_ROLLBACK_SYNC)?;
    databases.sync()
}

/// Stage the source while the old registry row still determines recovery.
fn stage_delete(
    databases: &RecoveryDir,
    intent: &delete::DeleteIntent,
) -> std::result::Result<delete::LockedDeleteDir, MoveError> {
    let kept = intent.kept_name();
    let mut staged = match delete_fail_point(DELETE_BEFORE_MOVE)
        .and_then(|()| delete::move_verified(databases, &intent.name, &kept, intent.id))
    {
        Ok(staged) => staged,
        Err(error) => {
            #[cfg(test)]
            delete::crash_point(delete::CRASH_AFTER_FAILED_FORWARD_MOVE)
                .map_err(MoveError::Crash)?;
            return Err(MoveError::Rollback(DeleteMoveError {
                error,
                reopen: true,
            }));
        }
    };
    if let Err(error) = staged
        .ensure_locked(intent.id)
        .and_then(|()| delete_fail_point(DELETE_STAGE_SYNC))
        .and_then(|()| databases.sync())
    {
        let restored = restore_delete_root(databases, intent, &mut staged);
        #[cfg(test)]
        {
            let stage = if restored.is_ok() {
                delete::CRASH_AFTER_ROLLBACK_MOVE_SYNC
            } else {
                delete::CRASH_AFTER_FAILED_ROLLBACK
            };
            delete::crash_point(stage).map_err(MoveError::Crash)?;
        }
        return Err(MoveError::Rollback(match restored {
            Ok(()) => DeleteMoveError {
                error,
                reopen: true,
            },
            Err(restore) => DeleteMoveError {
                error: Error::Corrupt(format!(
                    "deletion could not synchronize: {error}; restoring /{} from {} failed: {restore}",
                    intent.name,
                    databases.path().join(kept).display()
                )),
                reopen: false,
            },
        }));
    }
    Ok(staged)
}

fn move_delete_to_trash(
    databases: &RecoveryDir,
    intent: &delete::DeleteIntent,
    mut staged: delete::LockedDeleteDir,
) -> MovedToTrash {
    // The registry and removal of the original name are durable.
    let synchronized_as_trash = match delete_fail_point(DELETE_TRASH_RENAME)
        .and_then(|()| staged.rename(databases, &intent.trash_name()))
        .and_then(|()| staged.ensure_locked(intent.id))
        .and_then(|()| delete_fail_point(DELETE_TRASH_SYNC))
        .and_then(|()| databases.sync())
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(path = %staged.path().display(), %error,
                "deleted dataset remains at its cleanup path");
            false
        }
    };
    MovedToTrash {
        staged,
        synchronized_as_trash,
    }
}

#[cfg(test)]
thread_local! {
    /// Runs after the kept rename is synced and before the registry commit.
    static DELETE_STAGE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs after a delete released the registry lock, before it removes the files.
    static DELETE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn delete_hook() {
    #[cfg(test)]
    DELETE_HOOK.with_borrow_mut(|h| {
        if let Some(h) = h {
            h()
        }
    });
}

pub(crate) fn component(e: anyhow::Error) -> Error {
    match e.downcast::<Error>() {
        Ok(e) => e,
        Err(e) => Error::invalid(format!("{e:#}")),
    }
}
#[cfg(test)]
thread_local! {
    static FAIL_RESTORE_REGISTRY_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_REGISTRY_REPLACE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static FAIL_NEXT_DIR_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
fn sync_restored_registry(dir: &Path) -> Result<()> {
    #[cfg(test)]
    if FAIL_RESTORE_REGISTRY_SYNC.replace(false) {
        return Err(std::io::Error::other("injected restore registry sync failure").into());
    }
    sync_dir(dir)
}

pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    sparkles_core::fsutil::replace_via(path, &tmp, bytes)?;
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}
#[cfg(test)]
pub(super) fn check_dir_sync_fail(dir: &Path) -> Result<()> {
    if FAIL_NEXT_DIR_SYNC.with_borrow_mut(|target| {
        if target.as_deref() == Some(dir) {
            *target = None;
            true
        } else {
            false
        }
    }) {
        return Err(std::io::Error::other("injected dir sync failure").into());
    }
    Ok(())
}
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(test)]
    check_dir_sync_fail(dir)?;
    sparkles_core::fsutil::sync_dir(dir)?;
    #[cfg(test)]
    record_dir_sync(dir);
    Ok(())
}
#[cfg(test)]
thread_local! {
    static CATALOG_DIR_SYNCS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
pub(super) fn record_dir_sync(dir: &Path) {
    CATALOG_DIR_SYNCS.with(|s| s.borrow_mut().push(dir.to_path_buf()));
}
#[cfg(test)]
pub(super) fn take_catalog_dir_syncs() -> Vec<PathBuf> {
    CATALOG_DIR_SYNCS.with(|s| std::mem::take(&mut *s.borrow_mut()))
}
#[cfg(test)]
fn write_registry(dir: &Path, reg: &Registry) -> Result<()> {
    write_file_atomic(
        &dir.join(CONFIG_FILE),
        &sparkles_core::formats::settings_to_vec(CONFIG_FILE, reg)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    type StateHook = Box<dyn Fn(&Catalog, &str)>;

    thread_local! {
        /// Runs in [`Catalog::open_registered`] between the dataset's final state and
        /// its leaving `opening`, on the opening thread.
        static BETWEEN_STATES: std::cell::RefCell<Option<StateHook>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn between_states_hook(cat: &Catalog, name: &str) {
        BETWEEN_STATES.with(|h| {
            if let Some(h) = h.borrow().as_ref() {
                h(cat, name)
            }
        });
    }

    /// At every moment of an open, a lookup finds the dataset published, opening or
    /// refused, never in none of them.
    #[test]
    fn an_opening_dataset_is_always_in_one_state() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        drop(cat.create("bad", &Default::default()).unwrap());
        drop(cat);
        std::fs::write(dir.path().join("databases/bad/dataset.json"), b"not json").unwrap();
        let (cat, pending) = Catalog::open_deferred(dir.path(), Default::default()).unwrap();
        let seen = std::rc::Rc::new(std::cell::Cell::new(0));
        let inside = seen.clone();
        BETWEEN_STATES.set(Some(Box::new(move |cat: &Catalog, name: &str| {
            assert!(
                cat.get(name).is_some() || cat.is_opening(name) || cat.refusal(name).is_some(),
                "/{name} is in no state"
            );
            inside.set(inside.get() + 1);
        })));
        for n in &pending {
            let _ = cat.open_registered(n);
        }
        BETWEEN_STATES.set(None);
        assert_eq!(seen.get(), 2);
        assert!(cat.get("a").is_some() && cat.refusal("bad").is_some());
    }

    #[test]
    fn refused_deferred_record_stays_on_disk_and_survives_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let warning = "x".repeat(64 << 10);
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        for name in ["modern", "legacy"] {
            let ds = cat.create(name, &Default::default()).unwrap();
            ds.state()
                .set_reasoning(Some(crate::reasoning::ReasoningRecord {
                    warnings: vec![warning.clone()],
                    ..Default::default()
                }))
                .unwrap();
        }
        cat.save().unwrap();
        drop(cat);
        let config = dir.path().join(CONFIG_FILE);
        let mut registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        for row in registry["datasets"].as_array_mut().unwrap() {
            row["reasoning"]["extension"] = "preserve the original JSON".into();
        }
        std::fs::write(&config, serde_json::to_vec(&registry).unwrap()).unwrap();
        std::fs::remove_file(dir.path().join("databases/legacy/reasoning.json")).unwrap();
        let (cat, pending) = Catalog::open_deferred(
            dir.path(),
            CatalogOptions {
                memory: MemoryOptions {
                    pool_bytes: Some(1024),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        for name in &pending {
            assert!(matches!(
                cat.open_registered(name),
                Err(Error::BudgetExceeded(_))
            ));
        }
        assert_eq!(cat.closed(), ["legacy", "modern"]);
        assert_eq!(cat.pool().unwrap().domain_stats().work_reserved, 0);
        assert!(
            cat.inner
                .detached
                .lock()
                .values()
                .all(|entry| matches!(entry.reasoning, DetachedReasoning::Registry(_))),
            "a refused record is still resident in the detached catalog"
        );
        SPAN_DECODE_BYTES.set(0);
        let unrelated = cat.create("unrelated", &Default::default()).unwrap();
        let id = unrelated.dataset_id();
        drop(unrelated);
        cat.save().unwrap();
        // Bind a pre-identity row while the other records are refused. Its
        // replacement must preserve the exact durable payload of each other row.
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        legacy["datasets"][2].as_object_mut().unwrap().remove("id");
        std::fs::write(&config, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        delete::bind_registry_identity(dir.path(), "unrelated", id).unwrap();
        let bound: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(bound["datasets"][2]["id"], id.to_string());
        assert_eq!(
            &bound["datasets"].as_array().unwrap()[..2],
            registry["datasets"].as_array().unwrap()
        );
        assert!(cat.delete("unrelated").unwrap());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(saved["datasets"], registry["datasets"]);
        assert_eq!(
            SPAN_DECODE_BYTES.get(),
            0,
            "save decoded refused record bytes"
        );
        drop(cat);
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        for name in pending {
            let ds = cat.get(&name).unwrap();
            assert_eq!(ds.reasoning_record().unwrap().warnings, [warning.as_str()]);
        }
    }

    #[test]
    fn an_expected_name_is_taken_until_its_attach() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        // a registered name cannot be expected
        assert!(matches!(cat.expect("a"), Err(Error::Conflict(_))));
        cat.expect("scratch").unwrap();
        for r in [
            cat.create("scratch", &Default::default()).map(drop),
            cat.attach("scratch", Attach::Memory).map(drop),
            cat.rename("a", "scratch").map(drop),
            cat.delete("scratch").map(drop),
            cat.reserve("scratch", ReservationKind::Restore, "t")
                .map(drop),
            cat.reserve("scratch", ReservationKind::Clone, "t")
                .map(drop),
        ] {
            match r {
                Err(Error::Conflict(m)) => assert!(m.contains("/scratch is opening"), "{m}"),
                other => panic!("not refused: {other:?}"),
            }
        }
        assert!(cat.attach_expected("other", Attach::Memory).is_err());
        cat.attach_expected("scratch", Attach::Memory).unwrap();
        assert!(cat.get("scratch").is_some());
        assert!(!cat.is_expected("scratch"));
    }

    /// The delete releases the registry lock before it removes the files, so other
    /// catalog operations go on while a large dataset is removed.
    #[test]
    fn a_delete_removes_the_files_without_the_registry_lock() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("big", &Default::default()).unwrap());
        let other = cat.clone();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let inside = seen.clone();
        let databases = dir.path().join("databases");
        DELETE_HOOK.set(Some(Box::new(move || {
            // would deadlock if the delete still held the registry lock
            drop(other.create("big", &Default::default()).unwrap());
            for e in std::fs::read_dir(&databases).unwrap() {
                let entry = e.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(TRASH_PREFIX) {
                    assert!(matches!(
                        Store::open_existing(&entry.path(), Default::default(), None),
                        Err(Error::Locked { .. })
                    ));
                }
                inside.borrow_mut().push(name);
            }
        })));
        let deleted = cat.delete("big");
        DELETE_HOOK.set(None);
        assert!(deleted.unwrap());
        let mut seen = seen.borrow().clone();
        seen.sort();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].starts_with(TRASH_PREFIX), "{seen:?}");
        assert_eq!(seen[1], "big");
        // the trash is gone, and the new dataset is intact
        let left: Vec<_> = std::fs::read_dir(dir.path().join("databases"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["big"]);
        assert!(cat.get("big").is_some());
    }

    #[test]
    fn trash_left_by_a_crash_is_removed_when_the_catalog_opens() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir
            .path()
            .join("databases")
            .join(format!("{TRASH_PREFIX}x"));
        std::fs::create_dir_all(trash.join("gen-0001")).unwrap();
        drop(Catalog::open(dir.path(), Default::default()).unwrap());
        assert!(!trash.exists());
    }

    #[test]
    fn inspect_skips_a_dataset_whose_directory_is_moving() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        drop(cat.create("b", &Default::default()).unwrap());
        drop(cat);
        let databases = dir.path().join("databases");
        std::fs::rename(databases.join("a"), databases.join(".replaced-a-1")).unwrap();
        let names: Vec<_> = Catalog::inspect(dir.path())
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["b"]);
    }

    #[test]
    fn reattaching_a_repaired_dataset_clears_its_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("b", &Default::default()).unwrap());
        drop(cat);
        let settings = dir.path().join("databases/b/describe.json");
        std::fs::write(&settings, r#"{"format": 3}"#).unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert!(cat.get("b").is_none());
        assert_eq!(cat.refused().len(), 1);
        std::fs::remove_file(settings).unwrap();
        drop(cat.reattach("b").unwrap());
        assert!(cat.get("b").is_some());
        assert!(cat.refused().is_empty());
        cat.save().unwrap();
        drop(cat);
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert!(cat.get("b").is_some());
        assert!(cat.refused().is_empty());
    }

    #[test]
    fn a_dataset_with_a_newer_settings_file_is_refused_alone() {
        for (file, body) in [
            ("describe.json", r#"{"format": 3}"#),
            ("rdfs.json", r#"{"rdfsFormat": 2, "graph": "default"}"#),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cat = Catalog::open(dir.path(), Default::default()).unwrap();
            drop(cat.create("a", &Default::default()).unwrap());
            drop(cat.create("b", &Default::default()).unwrap());
            drop(cat);
            std::fs::write(dir.path().join("databases/b").join(file), body).unwrap();
            let cat = Catalog::open(dir.path(), Default::default()).unwrap();
            assert!(cat.get("a").is_some(), "{file}");
            assert!(cat.get("b").is_none(), "{file}: b is served");
            let refused = cat.refused();
            assert_eq!(refused.len(), 1, "{file}: {refused:?}");
            assert_eq!(refused[0].0, "b");
            assert!(refused[0].1.contains(file), "{file}: {refused:?}");
            cat.save().unwrap();
            let reg = std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
            assert!(reg.contains("\"b\""), "{file}: {reg}");
        }
    }
    #[test]
    fn a_deferred_open_keeps_waiting_datasets_registered_and_their_names_taken() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        drop(cat.create("b", &Default::default()).unwrap());
        drop(cat.create(
            "m",
            &CreateDataset {
                kind: DatasetKind::Memory,
                ..Default::default()
            },
        ));
        drop(cat);
        let (cat, pending) = Catalog::open_deferred(dir.path(), Default::default()).unwrap();
        assert_eq!(pending, ["a", "b"]);
        assert_eq!(cat.opening(), ["a", "b"]);
        // in-memory datasets are made at once
        assert!(cat.get("m").is_some());
        assert!(cat.get("a").is_none());
        // the names of waiting datasets are taken, and they cannot be changed
        for r in [
            cat.create("a", &Default::default()).map(drop),
            cat.attach("a", Attach::Memory).map(drop),
            cat.rename("a", "c").map(drop),
            cat.rename("m", "a").map(drop),
            cat.delete("a").map(drop),
            cat.reserve("a", ReservationKind::Restore, "t").map(drop),
        ] {
            match r {
                Err(Error::Conflict(m)) => assert!(m.contains("/a is opening"), "{m}"),
                other => panic!("not refused: {other:?}"),
            }
        }
        // a save meanwhile keeps them registered
        drop(cat.create("c", &Default::default()).unwrap());
        let reg = std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        assert!(reg.contains("\"a\"") && reg.contains("\"b\""), "{reg}");
        // two open at once
        std::thread::scope(|s| {
            for n in ["a", "b"] {
                let cat = &cat;
                s.spawn(move || cat.open_registered(n).unwrap());
            }
        });
        assert!(cat.opening().is_empty());
        assert!(cat.get("a").is_some() && cat.get("b").is_some());
        assert!(cat.open_registered("a").is_err(), "opened twice");
        assert!(cat.refused().is_empty());
    }
    #[test]
    fn a_dataset_that_does_not_open_is_refused_with_its_kind() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        drop(cat.create("b", &Default::default()).unwrap());
        drop(cat);
        std::fs::write(dir.path().join("databases/b/dataset.json"), b"not json").unwrap();
        // the eager open still fails as a whole
        assert!(Catalog::open(dir.path(), Default::default()).is_err());
        let (cat, pending) = Catalog::open_deferred(dir.path(), Default::default()).unwrap();
        for n in &pending {
            let _ = cat.open_registered(n);
        }
        assert!(cat.get("a").is_some());
        assert!(cat.get("b").is_none());
        let r = cat.refusal("b").expect("b refused");
        assert_ne!(r.kind, "unsupported-format", "{r:?}");
        assert!(r.message.contains("dataset \"b\" is not served"), "{r:?}");
        assert!(cat.opening().is_empty());
        cat.save().unwrap();
        let reg = std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        assert!(reg.contains("\"b\""), "{reg}");
    }
    #[test]
    fn a_dataset_with_an_incompatible_branch_is_refused_alone() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("a", &Default::default()).unwrap());
        let bad = cat.create("b", &Default::default()).unwrap();
        let info = bad
            .store()
            .create_branch("dev", &Default::default())
            .unwrap();
        drop(bad);
        drop(cat);
        let settings = dir
            .path()
            .join("databases/b/branches")
            .join(info.id.to_string())
            .join("compaction.json");
        std::fs::write(&settings, br#"{"format":2}"#).unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        assert!(cat.get("a").is_some());
        assert!(
            cat.get("b").is_none(),
            "an incompatible branch must refuse its dataset"
        );
        assert_eq!(cat.refused().len(), 1);
        assert_eq!(cat.refused()[0].0, "b");
        assert!(cat.refused()[0].1.contains("compaction.json"));
        cat.save().unwrap();
        let registration = std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        assert!(registration.contains("\"b\""));
        std::fs::remove_file(settings).unwrap();
        drop(cat.reattach("b").unwrap());
        assert!(cat.refused().is_empty());
        cat.save().unwrap();
        drop(cat);
        let reopened = Catalog::open(dir.path(), Default::default()).unwrap();
        assert!(reopened.get("a").is_some());
        assert!(reopened.get("b").is_some());
    }

    /// A child forked from this process and held before exec, so that it shares every
    /// descriptor the process had open when it forked, until [`PreExecChild::release`].
    #[cfg(unix)]
    struct PreExecChild {
        resume: std::os::unix::net::UnixStream,
        worker: std::thread::JoinHandle<std::process::ExitStatus>,
    }

    #[cfg(unix)]
    impl PreExecChild {
        /// Fork a child that waits before exec, and return once it is waiting. After exec it
        /// runs this test binary with `--list` for a filter that matches no test.
        fn hold() -> Self {
            use std::io::Read;
            use std::os::fd::AsRawFd;
            use std::os::unix::{net::UnixStream, process::CommandExt};
            use std::time::{Duration, Instant};

            let (mut ready_parent, ready_child) = UnixStream::pair().unwrap();
            let (resume_parent, resume_child) = UnixStream::pair().unwrap();
            ready_parent
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let close_ready = ready_parent.as_raw_fd();
            let close_resume = resume_parent.as_raw_fd();
            let worker = std::thread::spawn(move || {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args(["--list", "--exact", "no::such::test"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                let ready = ready_child.as_raw_fd();
                let resume = resume_child.as_raw_fd();
                // SAFETY: only async-signal-safe close/write/poll/read syscalls run after
                // fork. The parent holds both pairs until the spawn has completed, and the
                // poll timeout bounds cleanup even if the parent fails before releasing it.
                unsafe {
                    command.pre_exec(move || {
                        libc::close(close_ready);
                        libc::close(close_resume);
                        if libc::write(ready, b"x".as_ptr().cast(), 1) != 1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        let mut poll = libc::pollfd {
                            fd: resume,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        if libc::poll(&mut poll, 1, 10_000) <= 0 {
                            return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
                        }
                        let mut byte = 0u8;
                        if libc::read(resume, (&mut byte as *mut u8).cast(), 1) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let spawned = command.spawn();
                drop(ready_child);
                drop(resume_child);
                let mut child = spawned.unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        return status;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("the pre-exec child failed to exit");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            ready_parent
                .read_exact(&mut [0u8])
                .expect("the child reached pre-exec");
            PreExecChild {
                resume: resume_parent,
                worker,
            }
        }

        /// Let the child exec and exit, and reap it.
        fn release(self) {
            drop(self.resume);
            assert!(self.worker.join().unwrap().success());
        }
    }

    /// The catalog lock, whether a catalog or an offline command holds it, ends when its
    /// owner drops it, even while a child forked meanwhile still shares the locked
    /// descriptor before exec.
    #[cfg(unix)]
    #[test]
    fn catalog_lock_unlocks_during_an_unrelated_pre_exec_child() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::open(dir.path(), Default::default()).unwrap();
        drop(cat.create("ds", &Default::default()).unwrap());
        let child = PreExecChild::hold();
        drop(cat);
        let reopened = Catalog::open(dir.path(), Default::default());
        // reaped before asserting, so the expected failure before the fix also cleans up
        child.release();
        let reopened = reopened.expect("a pre-exec child kept the catalog's lock");
        assert!(reopened.get("ds").is_some());
        assert!(matches!(
            lock_data_dir(dir.path()),
            Err(Error::Locked { .. })
        ));
        drop(reopened);

        let guard = lock_data_dir(dir.path()).unwrap();
        let child = PreExecChild::hold();
        drop(guard);
        let again = lock_data_dir(dir.path());
        child.release();
        let again = again.expect("a pre-exec child kept the offline catalog lock");
        assert!(matches!(
            Catalog::open(dir.path(), Default::default()),
            Err(Error::Locked { .. })
        ));
        drop(again);
    }
}

#[test]
fn embedded_catalogs_inherit_the_supplied_shared_pool() {
    let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 4096).unwrap();
    let mut opts = CatalogOptions::default();
    opts.dataset.pool = Some(pool.clone());
    let dir = tempfile::tempdir().unwrap();
    for catalog in [
        Catalog::memory(opts.clone()),
        Catalog::open(dir.path(), opts).unwrap(),
    ] {
        assert!(Arc::ptr_eq(catalog.pool().unwrap(), &pool));
        let dataset = catalog
            .create(
                "embedded",
                &CreateDataset {
                    kind: DatasetKind::Memory,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(Arc::ptr_eq(dataset.pool().unwrap(), &pool));
        let snap = dataset.store().snapshot();
        let used = pool.domain_stats().retained_reserved;
        let space = 4096 - used;
        let held = snap.cache.reserve_retained(space).unwrap().unwrap();
        assert!(snap.cache.reserve_retained(1).is_err());
        drop(held);
        assert_eq!(pool.domain_stats().retained_reserved, used);
        assert_eq!(
            catalog.pool().unwrap().domain_stats().retained_capacity,
            4096
        );
    }
}
