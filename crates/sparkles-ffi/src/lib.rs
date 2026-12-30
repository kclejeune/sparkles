//! The native library of the JVM bindings (spec P04): the engine exported through UniFFI.
//!
//! Every call that moves RDF terms moves a batch of them in the encoding of
//! [`encode`], so a call across the boundary is paid once per batch. The objects are
//! [`FfiDataset`], [`FfiReadTxn`], [`FfiWriteTxn`], [`FfiQuery`] and [`FfiCursor`]. The
//! Kotlin library `sparkles-jena` builds Jena's `DatasetGraph` on them.

uniffi::setup_scaffolding!();

/// The library's own allocations go to mimalloc when the feature is on. The JVM keeps its
/// own heap, so this changes only the native side's allocations.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

mod admin;
mod algorithms;
pub mod encode;
mod error;
use sparkles::reasoning::policy as inference;
use sparkles_binding_support::{export, live_wire, services};
mod patch;
pub use patch::PatchReport;
mod advanced;
mod backups;
mod branches;
mod c_api;
mod catalog;
mod documents;
mod evidence;
mod extensions;
mod helpers;
#[cfg(feature = "ontology")]
mod ontology;
pub use helpers::{
    DiagnosticsRequest, EmbeddingEnvironment, GeoFeaturesRequest, RecallRequest, TextSearchRequest,
    build_info, check_data, check_iri, check_langtag, convert_geometries, format_document,
    lint_document, preview_schedule,
};
mod history;
mod settings;
pub use admin::{
    DescribeSettings, FfiDatasetMetrics, FfiDump, FfiOperation, FfiProgressListener,
    OperationProgress, SnapshotInfo, TextInfo, TextSettings,
};
pub use advanced::{
    GeoInfo, GeoSettings, GuardInfo, GuardSettings, ReasonInfo, ReasonSettings, ShaclReport,
    ShaclResult, ShexReport, ShexResult, VectorInfo, VectorSettings,
};
pub use algorithms::AlgorithmOpts;
pub use backups::{
    BackupInfo, BackupVerification, FfiBackupRepository, GcInfo, LockInfo, RepositoryTest,
    VerifyInfo,
};
pub use branches::{BranchInfo, ConflictCell, MergeInfo, MergeSettings};
pub use catalog::{CatalogFile, DatasetInfo, FfiCatalog, FfiReservation, catalog_inspect};
pub use documents::{
    BoundQuery, GroupsOpts, MappingInputs, MappingRunRequest, QueryChange, SchemaRequest,
};
pub use settings::{CompactionSettings, QuotaInfo, RetentionSettings, SnapshotSchedule};
mod cursor;
mod delivery;
pub use delivery::{Delivery, FfiDelivery};
mod jni_calls;
mod labels;
mod query;
mod read;

pub use cursor::FfiSelectCursor;
pub use error::{ErrorKind, FfiError, FfiResult};
pub use extensions::{
    FfiAggregateFunction, FfiCallbackError, FfiExtensions, FfiScalarFunction, FfiVolatility,
};
pub use query::{Execution, FfiPlan, FfiQuery, FfiQueryKind, QueryOpts, TimedExecution, Timing};
pub use read::{Batch, FfiCursor, FindResult};

use encode::{Indexed, Reader};
use labels::{LabelTable, Labels};
use oxrdf::{NamedNode, NamedOrBlankNode, Term};
use parking_lot::{Mutex, RwLock};
use read::{Slot, SnapReader};
use sparkles::Dataset;
use sparkles::embed::TxnWorker;
use sparkles::id::Id;
use sparkles::io::{RdfSyntax, Source};
use sparkles::store::{Snapshot, StoreOptions};
use std::collections::HashMap;
use std::sync::Arc;

/// The library's version and the version of its batch encoding, which the Kotlin side
/// checks against its own when it loads the library.
#[derive(uniffi::Record)]
pub struct VersionInfo {
    pub crate_version: String,
    pub encoding_version: u32,
}

#[uniffi::export]
pub fn ffi_version() -> VersionInfo {
    VersionInfo {
        crate_version: env!("CARGO_PKG_VERSION").to_string(),
        encoding_version: encode::ENCODING_VERSION,
    }
}

/// The query record layout is shared by JNI and UniFFI. Check it even
/// when the JVM has disabled the hand-written JNI calls.
#[uniffi::export]
pub fn jni_abi_version() -> i32 {
    jni_calls::ABI_VERSION
}

/// How blank node labels from Jena map to stored nodes (P04 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BlankNodeMode {
    /// a label written in a committed transaction names its node for as long as the
    /// dataset is open
    Dataset,
    /// labels are scoped to the transaction that writes them
    Transaction,
}

#[derive(Clone, uniffi::Record)]
pub struct DatasetOptions {
    pub blank_node_labels: BlankNodeMode,
    /// refuse every write
    pub read_only: bool,
    /// terms retained between batches across all open results of this dataset
    pub term_cache_size: u32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct CommitInfo {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub kind: String,
    pub inserted: u64,
    pub deleted: u64,
    pub quads: u64,
}

impl From<&sparkles::commit::CommitInfo> for CommitInfo {
    fn from(c: &sparkles::commit::CommitInfo) -> CommitInfo {
        CommitInfo {
            seq: c.seq,
            timestamp_ms: c.timestamp_ms,
            kind: format!("{:?}", c.kind).to_lowercase(),
            inserted: c.inserted,
            deleted: c.deleted,
            quads: c.quads,
        }
    }
}

/// What a commit did. `committed` is false when the transaction changed nothing, and
/// `commit` is then the unchanged head.
#[derive(Clone, Debug, uniffi::Record)]
pub struct Receipt {
    pub committed: bool,
    pub commit: CommitInfo,
    pub dataset_id: String,
}

impl From<&sparkles::commit::Receipt> for Receipt {
    fn from(r: &sparkles::commit::Receipt) -> Receipt {
        Receipt {
            committed: r.committed,
            commit: (&r.commit).into(),
            dataset_id: r.dataset_id.to_string(),
        }
    }
}

#[derive(Debug, uniffi::Record)]
pub struct UpdateStats {
    pub inserted: u64,
    pub deleted: u64,
    pub operations: u64,
    pub total_ms: f64,
}

#[derive(uniffi::Record)]
pub struct ApplyStats {
    pub inserted: u64,
    pub deleted: u64,
}

/// The extension functions, aggregates and property functions this build evaluates, by
/// IRI, and its optional features. The Kotlin fallback detector sends a query to ARQ when
/// it calls a function that Jena has and this list lacks.
#[derive(uniffi::Record)]
pub struct Capabilities {
    pub functions: Vec<String>,
    pub aggregates: Vec<String>,
    pub property_functions: Vec<String>,
    pub features: Vec<String>,
}

pub(crate) struct Inner {
    idle_read: Mutex<Option<Arc<FfiReadTxn>>>,
    pub(crate) ds: Dataset,
    labels: Option<Arc<RwLock<LabelTable>>>,
    opts: DatasetOptions,
    term_budget: Arc<encode::TermBudget>,
}

impl Inner {
    /// Refuse a call from a function of a query on this dataset. The query's thread may
    /// hold the lock, or be the thread, that the call would wait for.
    fn check_callback(&self) -> FfiResult<()> {
        let dataset = self.ds.store().owner_dataset_id();
        Ok(sparkles::sparql::extensions::check_dispatch(dataset)?)
    }

    pub(crate) fn labels(&self) -> Labels {
        Labels {
            dataset: self.labels.clone(),
            txn: None,
        }
    }

    pub(crate) fn term_cache(&self) -> Arc<encode::TermBudget> {
        self.term_budget.clone()
    }

    fn check_writable(&self) -> FfiResult<()> {
        if self.opts.read_only {
            return Err(FfiError::new(
                ErrorKind::NotPermitted,
                "the dataset was opened read-only",
            ));
        }
        Ok(())
    }
}

/// One open database.
#[derive(uniffi::Object)]
pub struct FfiDataset {
    inner: Arc<Inner>,
    /// what a clone that asked for the job records took of them
    cloned_jobs: Option<admin::ClonedJobs>,
}

impl FfiDataset {
    fn new(ds: Dataset, opts: DatasetOptions) -> Arc<FfiDataset> {
        Self::cloned(ds, opts, None)
    }

    /// The handle of a new clone, with the counts of the job records it took.
    fn cloned(
        ds: Dataset,
        opts: DatasetOptions,
        jobs: Option<sparkles::store::ClonedJobs>,
    ) -> Arc<FfiDataset> {
        let labels = (opts.blank_node_labels == BlankNodeMode::Dataset)
            .then(|| Arc::new(RwLock::new(LabelTable::default())));
        Arc::new(FfiDataset {
            inner: Arc::new(Inner {
                idle_read: Default::default(),
                ds,
                labels,
                term_budget: encode::TermBudget::new(opts.term_cache_size as usize),
                opts,
            }),
            cloned_jobs: jobs.map(Into::into),
        })
    }

    fn head(&self) -> Arc<Snapshot> {
        self.inner.ds.snapshot()
    }

    fn reader<'a>(&'a self, snap: &'a Arc<Snapshot>, labels: &'a Labels) -> SnapReader<'a> {
        SnapReader {
            snap,
            labels,
            term_cache: self.inner.term_cache(),
        }
    }
}

fn load_syntax(format: &str) -> FfiResult<RdfSyntax> {
    RdfSyntax::from_name(format)
        .or_else(|| RdfSyntax::from_extension(format))
        .ok_or_else(|| {
            FfiError::new(
                ErrorKind::Unsupported,
                format!("unknown RDF format {format}"),
            )
        })
}

impl FfiDataset {
    fn load_source(
        &self,
        mut src: Source,
        base: Option<String>,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Receipt> {
        self.inner.check_writable()?;
        operation.control.check()?;
        operation.report(0.0, "loading data");
        src.base = base;
        let opts = sparkles::guard::WriteOptions {
            cancel: Some(operation.control.cancel.flag()),
            deadline: operation.control.deadline,
            ..Default::default()
        };
        let receipt =
            self.inner
                .ds
                .store()
                .load_with(&[src], sparkles::commit::CommitKind::Load, &opts)?;
        operation.report(1.0, "loaded data");
        Ok((&receipt).into())
    }
}

fn graph_iri(graph: Option<String>) -> FfiResult<Option<NamedNode>> {
    graph
        .map(|g| NamedNode::new(g).map_err(|e| FfiError::new(ErrorKind::Invalid, e.to_string())))
        .transpose()
}

#[uniffi::export]
impl FfiDataset {
    /// Open or create a persistent database directory.
    #[uniffi::constructor]
    pub fn open(path: String, options: DatasetOptions) -> FfiResult<Arc<FfiDataset>> {
        let ds = Dataset::open_with(&path, StoreOptions::default())?;
        Ok(FfiDataset::new(ds, options))
    }

    /// A new, empty in-memory dataset.
    #[uniffi::constructor]
    pub fn memory(options: DatasetOptions) -> Arc<FfiDataset> {
        FfiDataset::new(Dataset::memory(), options)
    }

    pub fn dataset_id(&self) -> String {
        self.inner.ds.dataset_id().to_string()
    }
    pub fn owner_dataset_id(&self) -> String {
        self.inner.ds.store().owner_dataset_id().to_string()
    }
    /// Refuse an operation that one of this dataset's own query functions starts, which
    /// also fails the query. Java asks before it takes locks of its own that the engine
    /// cannot see. Anywhere else it does nothing.
    pub fn check_callback(&self) -> FfiResult<()> {
        self.inner.check_callback()
    }
    /// The native store's directory, for sharing ownership across path and catalog opens.
    pub fn directory(&self) -> Option<String> {
        self.inner
            .ds
            .store()
            .root()
            .map(|p| p.display().to_string())
    }

    /// The commit of the head snapshot, read without the writer lock.
    pub fn head_commit(&self) -> CommitInfo {
        let ds = &self.inner.ds;
        match ds.store().commit(ds.snapshot().commit) {
            Some(c) => (&c).into(),
            None => (&ds.head_commit()).into(),
        }
    }

    pub fn prefixes(&self) -> HashMap<String, String> {
        self.inner.ds.prefixes().into_iter().collect()
    }

    pub fn set_prefix(&self, prefix: String, iri: String) -> FfiResult<()> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.set_prefix(&prefix, &iri)?)
    }

    pub fn remove_prefix(&self, prefix: String) -> FfiResult<bool> {
        self.inner.check_writable()?;
        Ok(self.inner.ds.store().remove_prefix(&prefix)?)
    }

    /// Pin the head snapshot for a read transaction.
    pub fn begin_read(&self) -> Arc<FfiReadTxn> {
        FfiReadTxn::pin(self.inner.clone(), self.head())
    }

    /// Begin a write transaction on a worker thread, waiting for the writer lock. With
    /// `expect_commit` it is a promotion: it begins only if the head is still that commit
    /// once the lock is held, and returns `None` otherwise. With `record_labels` false,
    /// the blank node labels it writes never enter the dataset's label table (bulk
    /// loads).
    pub fn begin_write(
        &self,
        expect_commit: Option<u64>,
        record_labels: bool,
    ) -> FfiResult<Option<Arc<FfiWriteTxn>>> {
        self.begin_write_with(expect_commit, record_labels, FfiOperation::new(None))
    }

    /// Begin a writer with cancellation and a deadline while waiting for the lock.
    pub fn begin_write_with(
        &self,
        expect_commit: Option<u64>,
        record_labels: bool,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Option<Arc<FfiWriteTxn>>> {
        self.inner.check_writable()?;
        let opts = sparkles::guard::WriteOptions {
            cancel: Some(operation.control.cancel.flag()),
            deadline: operation.control.deadline,
            ..Default::default()
        };
        let Some(worker) = TxnWorker::begin_with(&self.inner.ds, expect_commit, opts)? else {
            return Ok(None);
        };
        Ok(Some(Arc::new(FfiWriteTxn {
            ds: self.inner.clone(),
            base: worker.base_commit(),
            worker: Mutex::new(Some(worker)),
            view: Mutex::new(None),
            pending: Arc::new(RwLock::new(LabelTable::default())),
            record_labels,
            aborted: Mutex::new(None),
        })))
    }

    /// `find` on the head snapshot, outside a transaction. The cursor pins the snapshot.
    pub fn find(&self, pattern: Vec<u8>, first_rows: u32) -> FfiResult<FindResult> {
        self.find_bytes(&pattern, first_rows)
    }

    /// Every quad of a pattern on the head snapshot, in one batch.
    pub fn find_all(&self, pattern: Vec<u8>) -> FfiResult<Vec<u8>> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).find_all(&pattern)
    }

    pub fn count(&self, pattern: Vec<u8>) -> FfiResult<u64> {
        self.count_bytes(&pattern)
    }

    pub fn contains(&self, quad: Vec<u8>) -> FfiResult<bool> {
        self.contains_bytes(&quad)
    }

    /// Whether each pattern of a batch matches a quad on the head snapshot, one byte
    /// per pattern.
    pub fn contains_all(&self, patterns: Vec<u8>) -> FfiResult<Vec<u8>> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).contains_all(&patterns)
    }

    pub fn graph_names(&self) -> FfiResult<Vec<u8>> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).graph_names()
    }

    /// A query on the head snapshot.
    pub fn prepare_query(&self, text: String, options: QueryOpts) -> FfiResult<Arc<FfiQuery>> {
        Ok(Arc::new(FfiQuery::prepare(
            self.head(),
            text,
            &options,
            &self.inner.ds,
            self.inner.labels(),
            self.inner.term_cache(),
            false,
        )?))
    }

    /// Parse and validate a SPARQL query once for repeated parameterized execution.
    pub fn prepare_plan(&self, text: String, options: QueryOpts) -> FfiResult<Arc<FfiPlan>> {
        Ok(Arc::new(FfiPlan::new(self.inner.clone(), text, &options)?))
    }

    /// Bulk-load files in one commit; the format is taken from each file's extension,
    /// Jena's syntaxes included.
    /// Triples go to `graph` when it is given. Blank node labels are scoped to the load.
    pub fn load_files(&self, paths: Vec<String>, graph: Option<String>) -> FfiResult<Receipt> {
        self.load_files_with(paths, graph, FfiOperation::new(None))
    }

    /// Bulk-load files with cancellation, deadline, and monotonic progress reporting.
    pub fn load_files_with(
        &self,
        paths: Vec<String>,
        graph: Option<String>,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Receipt> {
        self.inner.check_writable()?;
        operation.control.check()?;
        operation.report(0.0, "loading files");
        let g = graph_iri(graph)?;
        let sources = paths
            .iter()
            .map(|p| {
                let path = std::path::Path::new(p);
                let mut source = Source::from_path(path, g.clone())?;
                // Keep the native path for I/O, but resolve relative RDF references
                // against a file URL with escaped components and URL separators.
                let absolute = path.canonicalize().map_err(sparkles::Error::from)?;
                let base = url::Url::from_file_path(absolute)
                    .map_err(|()| invalid(&format!("cannot form a file URL for {p}")))?;
                source.base = Some(base.into());
                Ok(source)
            })
            .collect::<FfiResult<Vec<_>>>()?;
        let opts = sparkles::guard::WriteOptions {
            cancel: Some(operation.control.cancel.flag()),
            deadline: operation.control.deadline,
            ..Default::default()
        };
        let receipt =
            self.inner
                .ds
                .store()
                .load_with(&sources, sparkles::commit::CommitKind::Load, &opts)?;
        operation.report(1.0, "loaded files");
        Ok((&receipt).into())
    }

    /// Load RDF data in one commit. `format` is a media type, a format name or a file
    /// extension, for a W3C syntax or for Jena's TriX, RDF Thrift, RDF Protobuf and
    /// RDF/JSON.
    pub fn load_bytes(
        &self,
        data: Vec<u8>,
        format: String,
        base: Option<String>,
        graph: Option<String>,
    ) -> FfiResult<Receipt> {
        self.load_bytes_with(data, format, base, graph, FfiOperation::new(None))
    }

    /// Load RDF data with cancellation, deadline, and monotonic progress reporting.
    pub fn load_bytes_with(
        &self,
        data: Vec<u8>,
        format: String,
        base: Option<String>,
        graph: Option<String>,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Receipt> {
        let source = Source::from_bytes(data, load_syntax(&format)?, graph_iri(graph)?);
        self.load_source(source, base, operation)
    }

    /// A caller-owned spool. Its filename must never become the RDF base or select a
    /// syntax or codec. Open it before taking the writer and stream from the open file.
    pub fn load_staged(
        &self,
        path: String,
        format: String,
        base: Option<String>,
        operation: Arc<FfiOperation>,
    ) -> FfiResult<Receipt> {
        self.inner.check_writable()?;
        operation.control.check()?;
        let file = std::fs::File::open(path).map_err(sparkles::Error::from)?;
        let source = Source::from_reader(file, load_syntax(&format)?, None);
        self.load_source(source, base, operation)
    }

    pub fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    /// The number of blank node labels in the dataset's label table.
    pub fn label_count(&self) -> u64 {
        self.inner
            .labels
            .as_ref()
            .map_or(0, |t| t.read().len() as u64)
    }
}

#[uniffi::export]
pub fn capabilities() -> Capabilities {
    use sparkles::sparql::catalog;
    let mut features = Vec::new();
    if cfg!(feature = "text") {
        features.push("text".to_string());
    }
    if cfg!(feature = "geo") {
        features.push("geo".to_string());
    }
    for (enabled, name) in [
        (cfg!(feature = "reasoning"), "reasoning"),
        (cfg!(feature = "shacl"), "shacl"),
        (cfg!(feature = "shex"), "shex"),
        (cfg!(feature = "backup"), "backup"),
    ] {
        if enabled {
            features.push(name.into());
        }
    }
    Capabilities {
        functions: catalog::extension_functions(),
        aggregates: catalog::extension_aggregates(),
        property_functions: catalog::property_functions(),
        features,
    }
}

/// A read transaction: a pinned snapshot. Its calls run on the caller's thread.
#[derive(uniffi::Object)]
pub struct FfiReadTxn {
    pin: Option<ReadPin>,
}

#[doc(hidden)]
pub struct ReadPin {
    ds: Arc<Inner>,
    snap: Arc<Snapshot>,
}

impl std::ops::Deref for FfiReadTxn {
    type Target = ReadPin;
    fn deref(&self) -> &ReadPin {
        self.pin.as_ref().expect("live read owner")
    }
}

impl FfiReadTxn {
    fn pin(ds: Arc<Inner>, snap: Arc<Snapshot>) -> Arc<Self> {
        let idle = ds.idle_read.lock().take();
        let mut owner = idle.unwrap_or_else(|| Arc::new(Self { pin: None }));
        Arc::get_mut(&mut owner).expect("exclusive idle owner").pin = Some(ReadPin { ds, snap });
        owner
    }

    // Only the last counted release may recycle an allocation. Empty it
    // first so neither a historical snapshot nor its dataset stays pinned.
    // Kotlin always creates a fresh owner, Cleaner and transaction identity.
    fn recycle(mut owner: Arc<Self>) {
        if let Some(unique) = Arc::get_mut(&mut owner)
            && let Some(ReadPin { ds, snap }) = unique.pin.take()
        {
            drop(snap);
            *ds.idle_read.lock() = Some(owner);
        }
    }

    fn reader<'a>(&'a self, labels: &'a Labels) -> SnapReader<'a> {
        SnapReader {
            snap: &self.snap,
            labels,
            term_cache: self.ds.term_cache(),
        }
    }
}

#[uniffi::export]
impl FfiReadTxn {
    /// The commit the snapshot shows.
    pub fn commit_seq(&self) -> u64 {
        self.snap.commit
    }

    pub fn find(&self, pattern: Vec<u8>, first_rows: u32) -> FfiResult<FindResult> {
        self.find_bytes(&pattern, first_rows)
    }

    /// Every quad of a pattern in the transaction's snapshot, in one batch.
    pub fn find_all(&self, pattern: Vec<u8>) -> FfiResult<Vec<u8>> {
        let labels = self.ds.labels();
        self.reader(&labels).find_all(&pattern)
    }

    pub fn count(&self, pattern: Vec<u8>) -> FfiResult<u64> {
        self.count_bytes(&pattern)
    }

    pub fn contains(&self, quad: Vec<u8>) -> FfiResult<bool> {
        self.contains_bytes(&quad)
    }

    /// Whether each pattern of a batch matches a quad on the transaction's snapshot,
    /// one byte per pattern.
    pub fn contains_all(&self, patterns: Vec<u8>) -> FfiResult<Vec<u8>> {
        let labels = self.ds.labels();
        self.reader(&labels).contains_all(&patterns)
    }

    pub fn graph_names(&self) -> FfiResult<Vec<u8>> {
        let labels = self.ds.labels();
        self.reader(&labels).graph_names()
    }

    pub fn prepare_query(&self, text: String, options: QueryOpts) -> FfiResult<Arc<FfiQuery>> {
        Ok(Arc::new(FfiQuery::prepare(
            self.snap.clone(),
            text,
            &options,
            &self.ds.ds,
            self.ds.labels(),
            self.ds.term_cache(),
            false,
        )?))
    }
}

/// A write transaction. A worker thread holds the writer lock and applies the batches
/// sent to it; reads run on the caller's thread over a view of the transaction's state,
/// taken once after each change.
#[derive(uniffi::Object)]
pub struct FfiWriteTxn {
    ds: Arc<Inner>,
    base: u64,
    worker: Mutex<Option<TxnWorker>>,
    view: Mutex<Option<Arc<Snapshot>>>,
    /// the labels this transaction's writes used, merged into the dataset's at commit
    pending: Arc<RwLock<LabelTable>>,
    record_labels: bool,
    /// set by a failure that may have left part of its changes behind
    aborted: Mutex<Option<String>>,
}

fn ended() -> FfiError {
    FfiError::new(
        ErrorKind::TransactionEnded,
        "the write transaction has ended",
    )
}

/// The operations of a write batch: the terms the batch writes in full, each once, and
/// `(insert, [subject, predicate, object, graph])` per operation, whose slots index those
/// terms. A graph slot is [`Slot::DefaultGraph`] or a term, and the others are terms.
type Ops = (Vec<Term>, Vec<(bool, [Slot; 4])>);

impl FfiWriteTxn {
    pub(crate) fn labels(&self) -> Labels {
        Labels {
            dataset: self.ds.labels.clone(),
            txn: Some(self.pending.clone()),
        }
    }

    fn check_open(&self) -> FfiResult<()> {
        if let Some(why) = self.aborted.lock().as_ref() {
            return Err(FfiError::new(
                ErrorKind::TransactionEnded,
                format!("the transaction was aborted by an earlier failure: {why}"),
            ));
        }
        Ok(())
    }

    /// Run `f` on the worker; a change drops the cached view.
    fn run<R: Send + 'static>(
        &self,
        change: bool,
        f: impl FnOnce(&mut sparkles::Transaction<'_>) -> sparkles::Result<R> + Send + 'static,
    ) -> FfiResult<R> {
        // Before the lock, which a running update's caller holds until the update ends.
        self.ds.check_callback()?;
        self.check_open()?;
        let w = self.worker.lock();
        let w = w.as_ref().ok_or_else(ended)?;
        if change {
            *self.view.lock() = None;
        }
        Ok(w.run(f)?)
    }

    pub(crate) fn view(&self) -> FfiResult<Arc<Snapshot>> {
        if let Some(v) = self.view.lock().as_ref() {
            return Ok(v.clone());
        }
        let v = self.run(false, |tx| Ok(tx.snapshot()))?;
        *self.view.lock() = Some(v.clone());
        Ok(v)
    }

    fn with_reader<R>(&self, f: impl FnOnce(&SnapReader<'_>) -> FfiResult<R>) -> FfiResult<R> {
        let snap = self.view()?;
        let labels = self.labels();
        f(&SnapReader {
            snap: &snap,
            labels: &labels,
            term_cache: self.ds.term_cache(),
        })
    }

    /// [`apply`](Self::apply) on a borrowed batch, which the JNI entry point reads
    /// from the Java array without a second copy.
    pub(crate) fn apply_bytes(&self, batch: &[u8]) -> FfiResult<ApplyStats> {
        let (terms, ops) = self.decode_ops(batch)?;
        // a bulk load's labels stay in the worker's transaction, which maps them
        let record = self.record_labels;
        let r = self.run(true, move |tx| apply_ops(tx, &terms, &ops, record));
        match r {
            Ok((inserted, deleted, made)) => {
                if !made.is_empty() {
                    let mut p = self.pending.write();
                    for (l, id) in made {
                        p.insert(&l, id);
                    }
                }
                Ok(ApplyStats { inserted, deleted })
            }
            Err(e) => {
                if e.kind() != ErrorKind::TransactionEnded {
                    *self.aborted.lock() = Some(e.to_string());
                }
                Err(e)
            }
        }
    }

    /// Decode a write batch, keeping each term the batch writes in full once, so that
    /// a repeat (tag 11) of a shared IRI or literal is neither decoded nor interned again.
    /// The checks and the operations skipped are those of decoding every term in full.
    fn decode_ops(&self, batch: &[u8]) -> FfiResult<Ops> {
        self.labels().with(|resolve, _| {
            let mut r = Reader::new(batch, resolve);
            let mut terms: Vec<Term> = Vec::new();
            let mut ops = Vec::new();
            fn item(r: &mut Reader<'_>, terms: &mut Vec<Term>) -> FfiResult<Slot> {
                Ok(match r.indexed()? {
                    Indexed::None => Slot::None,
                    Indexed::DefaultGraph => Slot::DefaultGraph,
                    Indexed::UnionGraph => Slot::UnionGraph,
                    Indexed::First(t) => {
                        terms.push(t);
                        Slot::Term(terms.len() - 1)
                    }
                    Indexed::Repeat(i) => Slot::Term(i),
                })
            }
            while !r.at_end() {
                let insert = match r.byte()? {
                    encode::OP_ADD => true,
                    encode::OP_DELETE => false,
                    op => {
                        return Err(FfiError::new(
                            ErrorKind::Malformed,
                            format!("operation {op}"),
                        ));
                    }
                };
                let g = item(&mut r, &mut terms)?;
                let s = item(&mut r, &mut terms)?;
                let p = item(&mut r, &mut terms)?;
                let o = item(&mut r, &mut terms)?;
                let term = |slot: Slot| match slot {
                    Slot::Term(i) => Some(&terms[i]),
                    _ => None,
                };
                let graph = match (g, term(g)) {
                    (Slot::None | Slot::DefaultGraph, _) => Slot::DefaultGraph,
                    (_, Some(Term::NamedNode(n))) if n.as_str() == encode::DEFAULT_GRAPH_IRI => {
                        Slot::DefaultGraph
                    }
                    (Slot::UnionGraph, _) => return Err(read::not_writable("cannot change")),
                    (_, Some(Term::NamedNode(n))) if n.as_str() == encode::UNION_GRAPH_IRI => {
                        return Err(read::not_writable("cannot change"));
                    }
                    (_, Some(Term::NamedNode(_) | Term::BlankNode(_))) => g,
                    _ => return Err(invalid("a graph name is an IRI or a blank node")),
                };
                match term(s) {
                    Some(Term::NamedNode(_) | Term::BlankNode(_)) => {}
                    Some(Term::Triple(_) | Term::Literal(_)) if !insert => continue,
                    _ => return Err(invalid("a subject is an IRI or a blank node")),
                }
                match term(p) {
                    Some(Term::NamedNode(_)) => {}
                    Some(_) if !insert => continue,
                    _ => return Err(invalid("a predicate is an IRI")),
                }
                if term(o).is_none() {
                    return Err(invalid("a quad to write has an object"));
                }
                ops.push((insert, [s, p, o, graph]));
            }
            Ok((terms, ops))
        })
    }
}

/// The numbers inserted and deleted, and the labels whose nodes the inserts made or linked.
type Applied = (u64, u64, Vec<(String, Id)>);

/// Apply decoded write operations in a transaction: the number inserted and deleted, and
/// with `record`, the labels of the batch that name the nodes the inserts made or linked.
///
/// Each term is interned once, the first time an insert uses it, and its id serves every
/// later operation of the batch. Before the terms of an insert are interned, every term
/// of it not interned yet has its labels linked, as
/// [`insert_linked`](sparkles::Transaction::insert_linked) links those of a whole quad
/// before it interns any, so a label that names a stored node is linked to it exactly as
/// before. A term interned already is linked already, since interning entered its labels.
/// A removal looks its terms up without interning them, as
/// [`remove`](sparkles::Transaction::remove) does. A blank node takes the id an earlier
/// insert gave it, or its current lookup, which depends on the labels the inserts have
/// entered so far, and another term keeps the first id that a lookup finds, which a later
/// insert cannot change.
fn apply_ops(
    tx: &mut sparkles::Transaction<'_>,
    terms: &[Term],
    ops: &[(bool, [Slot; 4])],
    record: bool,
) -> sparkles::Result<Applied> {
    let (mut ins, mut del) = (0u64, 0u64);
    let mut made: Vec<(String, Id)> = Vec::new();
    // the id an insert interned for each term
    let mut interned: Vec<Option<Id>> = vec![None; terms.len()];
    // the id a removal found for each term other than a blank node
    let mut found: Vec<Option<Id>> = vec![None; terms.len()];
    for (insert, slots) in ops {
        let mut q = [Id::DEFAULT_GRAPH; 4];
        if *insert {
            for slot in slots {
                if let Slot::Term(i) = *slot
                    && interned[i].is_none()
                {
                    tx.link_term(terms[i].as_ref());
                }
            }
            for (k, slot) in slots.iter().enumerate() {
                let Slot::Term(i) = *slot else { continue };
                q[k] = match interned[i] {
                    Some(id) => id,
                    None => {
                        let id = tx.intern_term(&terms[i])?;
                        interned[i] = Some(id);
                        if record {
                            for_each_term_label(&terms[i], &mut |l| {
                                if let Some(b) = tx.blank_node(l)
                                    && b.as_str() != l
                                    && let Some(id) = sparkles::store::parse_bnode_label(b.as_str())
                                {
                                    made.push((l.to_string(), id));
                                }
                            });
                        }
                        id
                    }
                };
            }
            ins += tx.insert_ids(q)? as u64;
        } else {
            let mut present = true;
            for (k, slot) in slots.iter().enumerate() {
                let Slot::Term(i) = *slot else { continue };
                let id = match &terms[i] {
                    Term::BlankNode(_) => interned[i].or_else(|| tx.removal_id(terms[i].as_ref())),
                    t => found[i].or_else(|| {
                        let id = tx.removal_id(t.as_ref());
                        found[i] = id;
                        id
                    }),
                };
                match id {
                    Some(id) => q[k] = id,
                    None => {
                        present = false;
                        break;
                    }
                }
            }
            if present {
                del += tx.remove_ids(q)? as u64;
            }
        }
    }
    Ok((ins, del, made))
}

fn invalid(m: &str) -> FfiError {
    FfiError::new(ErrorKind::Invalid, m)
}

/// Each blank node label of a term, inside triple terms too.
fn for_each_term_label(t: &Term, f: &mut impl FnMut(&str)) {
    match t {
        Term::BlankNode(b) => f(b.as_str()),
        Term::Triple(tr) => {
            if let NamedOrBlankNode::BlankNode(b) = &tr.subject {
                f(b.as_str());
            }
            for_each_term_label(&tr.object, f);
        }
        _ => {}
    }
}

/// One immutable view for a multi-batch probe, including the writer's blank-node labels.
#[derive(uniffi::Object)]
pub struct FfiProbes {
    snap: Arc<Snapshot>,
    labels: Labels,
    ds: Arc<Inner>,
}

#[uniffi::export]
impl FfiProbes {
    pub fn contains_all(&self, patterns: Vec<u8>) -> FfiResult<Vec<u8>> {
        SnapReader {
            snap: &self.snap,
            labels: &self.labels,
            term_cache: self.ds.term_cache(),
        }
        .contains_all(&patterns)
    }
}

#[uniffi::export]
impl FfiWriteTxn {
    pub fn pin_probes(&self) -> FfiResult<Arc<FfiProbes>> {
        Ok(Arc::new(FfiProbes {
            snap: self.view()?,
            labels: self.labels(),
            ds: self.ds.clone(),
        }))
    }

    /// The commit the transaction started from.
    pub fn base_seq(&self) -> u64 {
        self.base
    }

    /// Apply a batch of operations in order: a byte (1 add, 2 delete) and four terms
    /// (graph, subject, predicate, object) each. A failure aborts the transaction.
    pub fn apply(&self, batch: Vec<u8>) -> FfiResult<ApplyStats> {
        self.apply_bytes(&batch)
    }

    /// Remove every quad of a pattern without sending the matches back.
    pub fn remove_matching(&self, pattern: Vec<u8>) -> FfiResult<u64> {
        let p = self
            .labels()
            .with(|resolve, _| read::decode_pattern(&pattern, resolve))?;
        let Some(p) = p else { return Ok(0) };
        self.run(true, move |tx| tx.remove_matching(&p))
    }

    pub fn find(&self, pattern: Vec<u8>, first_rows: u32) -> FfiResult<FindResult> {
        self.with_reader(|r| r.find(&pattern, first_rows))
    }

    /// Every quad of a pattern in the transaction's view, in one batch.
    pub fn find_all(&self, pattern: Vec<u8>) -> FfiResult<Vec<u8>> {
        self.with_reader(|r| r.find_all(&pattern))
    }

    pub fn count(&self, pattern: Vec<u8>) -> FfiResult<u64> {
        self.with_reader(|r| r.count(&pattern))
    }

    pub fn contains(&self, quad: Vec<u8>) -> FfiResult<bool> {
        self.with_reader(|r| r.contains(&quad))
    }

    /// Whether each pattern of a batch matches a quad in the transaction's view, one
    /// byte per pattern.
    pub fn contains_all(&self, patterns: Vec<u8>) -> FfiResult<Vec<u8>> {
        self.with_reader(|r| r.contains_all(&patterns))
    }

    pub fn graph_names(&self) -> FfiResult<Vec<u8>> {
        self.with_reader(|r| r.graph_names())
    }

    /// A query that sees the transaction's changes.
    pub fn prepare_query(&self, text: String, options: QueryOpts) -> FfiResult<Arc<FfiQuery>> {
        let snap = self.view()?;
        let query = FfiQuery::prepare(
            snap,
            text,
            &options,
            &self.ds.ds,
            self.labels(),
            self.ds.term_cache(),
            true,
        )?;
        Ok(Arc::new(query))
    }

    /// Run a SPARQL Update request in the transaction. A syntax error changes nothing;
    /// any other failure aborts the transaction, because the request may have stopped
    /// between operations.
    pub fn update(&self, text: String, options: QueryOpts) -> FfiResult<UpdateStats> {
        let opts = options.to_options(&self.labels(), Default::default())?;
        let r = self.run(true, move |tx| tx.update_with(&text, &opts));
        match r {
            Ok(s) => Ok(UpdateStats {
                inserted: s.inserted,
                deleted: s.deleted,
                operations: s.operations as u64,
                total_ms: s.timing.total_ms,
            }),
            Err(e) => {
                if !matches!(
                    e.kind(),
                    ErrorKind::SparqlSyntax | ErrorKind::TransactionEnded
                ) {
                    *self.aborted.lock() = Some(e.to_string());
                }
                Err(e)
            }
        }
    }

    /// Commit. The labels the transaction's writes used enter the dataset's table.
    pub fn commit(&self) -> FfiResult<Receipt> {
        self.ds.check_callback()?;
        let worker = self.worker.lock().take().ok_or_else(ended)?;
        *self.view.lock() = None;
        if let Some(why) = self.aborted.lock().clone() {
            worker.abort();
            return Err(FfiError::new(
                ErrorKind::TransactionEnded,
                format!(
                    "the transaction was aborted by an earlier failure and has been rolled back: {why}"
                ),
            ));
        }
        let receipt = worker.commit()?;
        if self.record_labels
            && let Some(t) = &self.ds.labels
        {
            let p = self.pending.read();
            if !p.is_empty() {
                t.write().merge(&p);
            }
        }
        Ok((&receipt).into())
    }

    /// Discard the transaction's changes and release the writer lock. A function of a
    /// query on the dataset cannot wait for that, so its call only makes sure that the
    /// transaction never commits.
    pub fn abort(&self) {
        if let Err(refused) = self.ds.check_callback() {
            *self.aborted.lock() = Some(refused.to_string());
            return;
        }
        *self.view.lock() = None;
        if let Some(w) = self.worker.lock().take() {
            w.abort();
        }
    }

    /// Whether the transaction can still commit.
    pub fn is_open(&self) -> bool {
        self.ds.check_callback().is_ok()
            && self.aborted.lock().is_none()
            && self.worker.lock().as_ref().is_some_and(|w| w.is_open())
    }
}

#[cfg(test)]
mod tests;

// The reads of a borrowed pattern, which the JNI entry points read from a Java array
// without a heap copy when the pattern is small.

impl FfiDataset {
    pub(crate) fn find_bytes(&self, pattern: &[u8], first_rows: u32) -> FfiResult<FindResult> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).find(pattern, first_rows)
    }

    pub(crate) fn count_bytes(&self, pattern: &[u8]) -> FfiResult<u64> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).count(pattern)
    }

    pub(crate) fn contains_bytes(&self, quad: &[u8]) -> FfiResult<bool> {
        let snap = self.head();
        let labels = self.inner.labels();
        self.reader(&snap, &labels).contains(quad)
    }
}

impl FfiReadTxn {
    pub(crate) fn find_bytes(&self, pattern: &[u8], first_rows: u32) -> FfiResult<FindResult> {
        let labels = self.ds.labels();
        self.reader(&labels).find(pattern, first_rows)
    }

    pub(crate) fn count_bytes(&self, pattern: &[u8]) -> FfiResult<u64> {
        let labels = self.ds.labels();
        self.reader(&labels).count(pattern)
    }

    pub(crate) fn contains_bytes(&self, quad: &[u8]) -> FfiResult<bool> {
        let labels = self.ds.labels();
        self.reader(&labels).contains(quad)
    }
}
