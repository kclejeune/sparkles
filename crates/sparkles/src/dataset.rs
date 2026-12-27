//! Embedded, term-level API (Jena `Dataset` / `DatasetGraph` / `Graph` /
//! `RDFConnection` equivalent): open or create a database, load data, run SPARQL, and
//! read or modify quads directly — no server involved.
//!
//! ```
//! use sparkles::Dataset;
//! use sparkles::io::RdfFormat;
//! use oxrdf::{NamedNode, Literal, Triple};
//!
//! let ds = Dataset::memory();
//! ds.load_str("@prefix ex: <http://ex.org/> . ex:alice ex:age 42 .", RdfFormat::Turtle)?;
//!
//! // SPARQL
//! let rows = ds.select("SELECT ?who ?age WHERE { ?who <http://ex.org/age> ?age }")?;
//! assert_eq!(rows.len(), 1);
//! assert_eq!(rows.iter().next().unwrap().get("age").unwrap().to_string(),
//!            "\"42\"^^<http://www.w3.org/2001/XMLSchema#integer>");
//!
//! // term-level access (Graph.find / add / delete)
//! let alice = NamedNode::new("http://ex.org/alice")?;
//! let name = NamedNode::new("http://ex.org/name")?;
//! ds.default_graph().insert(&Triple::new(alice.clone(), name.clone(), Literal::from("Alice")))?;
//! let found = ds.default_graph().find(Some(&alice.clone().into()), Some(&name), None)?;
//! assert_eq!(found.len(), 1);
//!
//! // transactions: all or nothing
//! ds.transaction(|tx| {
//!     tx.remove_triple(&found[0])?;
//!     tx.insert_triple(&Triple::new(alice, name, Literal::from("Alice A.")))?;
//!     Ok(())
//! })?;
//! # Ok::<_, Box<dyn std::error::Error>>(())
//! ```

use crate::commit::{CommitInfo, CommitKind, CommitPage, CommitRange, Receipt};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::{G, Key, O, P, Perm, S};
use crate::io::{RdfSyntax, Source};
use crate::lookup;
use crate::reasoning::ReasoningRecord;
use crate::sparql::rdfs::RdfsOnRead;
use crate::sparql::update::UpdateStats;
use crate::sparql::{QueryKind, QueryOptions, QueryResult};
use crate::store::{Snapshot, Store, StoreOptions, WriteTxn};
use crate::write_guard::WriteGuard;
use oxrdf::{
    GraphName, GraphNameRef, NamedNode, NamedNodeRef, NamedOrBlankNode, NamedOrBlankNodeRef, Quad,
    QuadRef, Term, Triple, TripleRef,
};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashSet;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_OPEN_ID: AtomicU64 = AtomicU64::new(1);

/// The name of the file in which a persistent clone records where it came from.
pub const ORIGIN_FILE: &str = "origin.json";

/// An RDF dataset (default graph + named graphs) backed by a Sparkles store.
///
/// Cheap to clone (shared handle). Reads work on consistent snapshots; writes are
/// serialized through a single-writer transaction (MR+SW, like TDB2).
///
/// Opening a dataset sets up what its directory configures, as the server does: the
/// write guard of `validation.json`, RDFS on read from `rdfs.json`, the stored queries
/// of `queries.json`, the GraphQL configuration of `graphql.json` (feature `graphql`),
/// the Cypher settings of `cypher.json` (feature `cypher`),
/// the reasoning record of `reasoning.json` and the clone origin of `origin.json`.
#[derive(Clone)]
pub struct Dataset {
    // Declared before `inner` so the last handle stops its worker while the
    // dataset is still alive, independently of temporary worker/host references.
    pub(crate) _lifetime: Arc<DatasetLifetime>,
    pub(crate) inner: Arc<DatasetState>,
    pub(crate) alias: Option<Arc<str>>,
}

// Keep only immutable settings and a weak view source. A resolved DESCRIBE
// handler would both pin this dataset and reuse a previous request's definition.
struct CachedQueryDefaults {
    revisions: (u64, u64),
    rdfs: Option<Arc<RdfsOnRead>>,
    extra: Vec<String>,
    describe: crate::sparql::describe::DescribeOptions,
    aggregate_errors: crate::sparql::AggregateErrors,
    views: Arc<crate::handles::views::Source>,
}

#[cfg(test)]
#[test]
fn named_describe_does_not_disable_select_or_ask_caching() {
    use crate::sparql::describe::{DescribeMode, DescribeOptions};
    let ds = Dataset::from_store(Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    }));
    ds.update("INSERT DATA { <urn:s> <urn:p> 1 }").unwrap();
    ds.store()
        .set_describe_settings(Some(DescribeOptions {
            mode: DescribeMode::Query("query:missing".into()),
            ..Default::default()
        }))
        .unwrap();
    assert!(!ds.query_options().no_cache);
    for query in ["SELECT ?s WHERE { ?s <urn:p> ?o }", "ASK { ?s <urn:p> ?o }"] {
        ds.query(query).unwrap();
        let hits = ds.store().result_cache().hits();
        ds.query(query).unwrap();
        assert!(ds.store().result_cache().hits() > hits, "{query}");
    }
    assert!(ds.query("DESCRIBE <urn:s>").is_err());
}

impl AsRef<Store> for Dataset {
    fn as_ref(&self) -> &Store {
        self.store()
    }
}

/// Shared only by Dataset handles, never by the views worker or its host.
pub(crate) struct DatasetLifetime(StateReference);

/// Built-in weak reference to one exact state allocation, never a permission.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct StateReference {
    pub(crate) link: Arc<crate::store::lifecycle::WeakLink<DatasetState>>,
}
impl StateReference {
    pub fn upgrade(&self) -> Option<Arc<DatasetState>> {
        self.link.upgrade()
    }
    pub fn try_upgrade(&self) -> Result<Option<Arc<DatasetState>>> {
        self.link.try_upgrade()
    }
    pub(crate) fn strong_count(&self) -> usize {
        self.link.strong_count()
    }
    pub(crate) fn as_ptr(&self) -> *const DatasetState {
        self.link.address() as *const DatasetState
    }
}

mod lifecycle;

/// Original ownership returned before any precommit panic is propagated.
pub(crate) struct RefusedClose {
    pub(crate) dataset: Dataset,
    pub(crate) panic: Option<Box<dyn std::any::Any + Send>>,
}

impl Drop for DatasetLifetime {
    fn drop(&mut self) {
        if let Some(state) = self.0.upgrade() {
            let views = state.views.clone();
            views.defer_close(move || state.views.close(&state.store));
        }
    }
}

/// How [`Dataset::open_with`] and [`Dataset::from_store_with`] open a dataset: the
/// store's options and the library's own settings. Every `StoreOptions` converts into
/// one.
#[derive(Clone, Debug)]
pub struct DatasetOptions {
    pub store: StoreOptions,
    /// the name a catalog or a server gives the dataset (see [`Dataset::name`])
    pub name: Option<String>,
    /// the largest closure kept in memory for incremental reasoning, in derived triples
    /// (`serve --reason-cache-triples`)
    pub closure_cache_triples: usize,
    /// the origin of an in-memory clone, which has no `origin.json`
    pub origin: Option<serde_json::Value>,
    /// the pool whose grants bound the memory of this dataset's queries and updates
    /// together with those of the other datasets that share it (spec X08 §4.4). A
    /// [`Catalog`](crate::Catalog) sets it from its memory options. Without a pool,
    /// only each query's own budget applies.
    pub pool: Option<Arc<crate::sparql::pool::QueryPool>>,
    /// the settings of the incremental views and live queries (spec F13)
    pub views: crate::incr::RuntimeOptions,
    /// Leave the views maintained at commit inactive until
    /// [`Dataset::start_views`] and [`Dataset::prepare_views`]. A server sets it, since
    /// its host decides what each view may read.
    #[doc(hidden)]
    pub defer_views: bool,
}

impl DatasetOptions {
    /// Reopening can publish a mapped index or start a build before the
    /// Dataset exists. Give even a standalone store a bound cache scope first.
    pub(crate) fn opening_store(&self) -> StoreOptions {
        use crate::store::caches::{CacheSizes, SharedCaches};
        let mut store = self.store.clone();
        if let Some(pool) = &self.pool {
            let scope = store.shared.get_or_insert_with(|| {
                SharedCaches::new(CacheSizes {
                    blocks: store.cache_bytes,
                    results: store.result_cache_bytes,
                    service: store.service_cache_bytes,
                    history: store.history_cache_bytes,
                })
                .scope()
            });
            scope.caches.bind_pool(pool);
        }
        store
    }
}

impl Default for DatasetOptions {
    fn default() -> DatasetOptions {
        DatasetOptions {
            store: StoreOptions::default(),
            name: None,
            closure_cache_triples: crate::reasoning::DEFAULT_CLOSURE_CACHE_TRIPLES,
            origin: None,
            pool: None,
            views: Default::default(),
            defer_views: false,
        }
    }
}

impl From<StoreOptions> for DatasetOptions {
    fn from(store: StoreOptions) -> DatasetOptions {
        DatasetOptions {
            store,
            ..DatasetOptions::default()
        }
    }
}

/// C08 response metadata for a materialization that Auto was allowed to read.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InferenceWarning {
    Unknown,
    Stale(Option<u64>),
}

/// The state of an open dataset beside its store: what [`Dataset::open`] reads from the
/// dataset's directory and what the dataset keeps between calls.
///
/// This is the engine-level view that the server reads through [`Dataset::state`]. It
/// may change between releases; programs use the methods of [`Dataset`].
#[doc(hidden)]
pub struct DatasetState {
    /// Process-local monotonic identifier assigned once per opened store instance.
    pub open_id: u64,
    pub(crate) branches: Mutex<BTreeMap<String, Dataset>>,
    pub(crate) branch_gates: Mutex<BTreeMap<uuid::Uuid, std::sync::Weak<Mutex<()>>>>,
    pub(crate) branch_handles: Mutex<Vec<StateReference>>,
    pub(crate) owner: Option<StateReference>,
    pub(crate) reference: StateReference,
    pub(crate) closure_cache_triples: usize,
    /// a server starts and prepares the views (see [`DatasetOptions::defer_views`])
    pub(crate) defer_views: bool,
    /// Set once the views maintained at commit were brought to the head after the open
    /// ([`Dataset::prepare_views_once`]). Lookups in the branch cache and in a server's
    /// catalog wait for it.
    pub(crate) views_prepared: std::sync::OnceLock<()>,
    /// runs once before the views of one of this dataset's branches are prepared
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) before_branch_views: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(crate) pool: Option<Arc<crate::sparql::pool::QueryPool>>,
    pub store: StoreHandle,
    pub name: Option<String>,
    /// the process-local state of the durable jobs (`jobs.json`): the boot epoch and
    /// the leases this process granted
    pub(crate) jobs: crate::jobs::Runtime,
    /// the stored queries (`queries.json`), which the merge gate reads too
    pub queries: Arc<crate::stored::Catalog>,
    /// the stored mappings (`mappings.json`), which a branch shares with its dataset
    pub mappings: Arc<crate::stored_mappings::Catalog>,
    /// the named projections of graph algorithms (`algo.json`)
    pub algo: Arc<crate::algo::catalog::Catalog>,
    /// the GraphQL configuration (`graphql.json`)
    #[cfg(feature = "graphql")]
    pub graphql: sparkles_graphql::Catalog,
    /// the Cypher settings (`cypher.json`)
    #[cfg(feature = "cypher")]
    pub(crate) cypher: sparkles_cypher::Catalog,
    /// the classes and predicates of the views that Cypher queries read last
    #[cfg(feature = "cypher")]
    pub(crate) cypher_facts: sparkles_cypher::FactsCache,
    /// held while a stored GraphQL query is checked and saved, and while the schema
    /// changes, so that neither is checked against a state the other replaces
    #[cfg(feature = "graphql")]
    pub(crate) graphql_definitions: Mutex<()>,
    /// the record of the last materialization (`reasoning.json`)
    reasoning: RwLock<Arc<RecordedReasoning>>,
    // The RDF writer must never wait for record persistence or the import
    // journal. This weak handle changes only at record publication.
    #[cfg(feature = "reasoning")]
    published_reasoning: Mutex<std::sync::Weak<RecordedReasoning>>,
    pub(crate) pending_imports: Mutex<crate::reasoning::imports::ImportJournal>,
    /// the closure of the last materialization, for the next incremental run
    #[cfg(feature = "reasoning")]
    pub closure: sparkles_reasoner::Cache,
    /// RDFS on read, when set (`rdfs.json`)
    pub rdfs: RwLock<Option<Arc<RdfsOnRead>>>,
    /// the query-time reasoning setting, when set (`query-reasoning.json`, spec F17 §2.2)
    pub query_reasoning: RwLock<Option<crate::reasoning::QuerySetting>>,
    /// monotonic counter bumped on every dataset query-config change (reasoning record,
    /// query-time reasoning setting, RDFS on read) so watchers detect A -> B -> A races
    query_config_revision: std::sync::atomic::AtomicU64,
    query_defaults: RwLock<Option<Arc<CachedQueryDefaults>>>,
    pub(crate) idle_writer: Mutex<Option<std::sync::mpsc::Sender<crate::embed::Session>>>,
    /// the installed write-time validation (`validation.json`)
    pub validation: RwLock<Option<WriteGuard>>,
    /// Serializes settings changes through publication to the dataset handle.
    #[cfg(any(feature = "shacl", feature = "shex"))]
    pub(crate) validation_update: Mutex<()>,
    /// why the write guard that `validation.json` asks for is not installed
    pub guard_error: RwLock<Option<String>>,
    /// the last schema reports computed, most recently used last, kept for their
    /// pagination cursors and to be maintained from later changes (at most
    /// [`SCHEMA_CACHE_ENTRIES`])
    pub schema_cache: Mutex<Vec<SchemaCacheEntry>>,
    /// the last ontologies opened by callers who read every graph, most recently used
    /// last (at most [`crate::handles::ontology::CACHE_ENTRIES`])
    #[cfg(feature = "ontology")]
    pub ontology_cache: Mutex<Vec<crate::handles::ontology::CacheEntry>>,
    /// the last OWL 2 EL classification of an ontology read by a caller who reads every
    /// graph, with the classifier's saturated state
    #[cfg(feature = "ontology")]
    pub(crate) classify_cache: Mutex<crate::handles::ontology::kept::KeptCache>,
    /// held while a kept classification runs, so that one runs at a time
    #[cfg(feature = "ontology")]
    pub classify_flight: Mutex<()>,
    /// serializes lazy disk reloads of each `(assertions, el_only)` persisted kept slot
    #[cfg(feature = "ontology")]
    pub(crate) classify_reload: [Mutex<()>; 4],
    /// the entity index of the ontology search, built at the first search and kept up
    /// to date from each commit's changes
    #[cfg(feature = "ontology")]
    pub entity_search: crate::handles::ontology::search::SearchSlot,
    /// the objects of predicates measured for reports of [`crate::schema::Basis::Statistics`]
    pub objects_cache: Mutex<ObjectsCache>,
    /// where a clone was made from (`origin.json`, or kept in memory for an in-memory
    /// clone)
    pub origin: Option<serde_json::Value>,
    /// the incremental views and live queries (spec F13)
    pub views: Arc<crate::incr::Runtime>,
    /// the thread that runs the views' passes, once started
    pub(crate) views_worker: std::sync::OnceLock<Arc<ViewsWorker>>,
}

/// Keep the handle separate from the dataset so idle close can join the
/// worker after releasing its pause, including after the store has dropped.
pub(crate) struct ViewsWorker(pub Mutex<Option<std::thread::JoinHandle<()>>>);

impl ViewsWorker {
    pub(crate) fn join(&self) {
        if let Some(handle) = self.0.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DatasetState {
    fn drop(&mut self) {
        // a clean close checkpoints the views' state
        self.views.close(&self.store);
    }
}

#[derive(Default)]
pub(crate) struct RecordedReasoning {
    pub(crate) value: Option<ReasoningRecord>,
    // Payload credit adopted from provisional import journal entries.
    _imports: Vec<sparkles_budget::MemoryLease>,
    #[cfg(feature = "reasoning")]
    _shared_imports: Vec<crate::reasoning::imports::RecordedImport>,
    // Release the reservation after the strings and transfer slots it covers.
    _memory: Option<sparkles_budget::MemoryLease>,
}

pub(crate) fn reasoning_strings_bytes(capacity: usize, bytes: impl Iterator<Item = usize>) -> u64 {
    bytes.fold(
        (capacity as u64).saturating_mul(size_of::<String>() as u64),
        |total, size| total.saturating_add(size as u64),
    )
}

impl RecordedReasoning {
    fn admit(
        record: Option<ReasoningRecord>,
        pool: Option<&Arc<crate::sparql::pool::QueryPool>>,
    ) -> Result<Self> {
        let bytes = record.as_ref().map_or(0, |record| {
            [&record.warnings, &record.fetched_imports]
                .into_iter()
                .map(|strings| {
                    reasoning_strings_bytes(
                        strings.capacity(),
                        strings.iter().map(String::capacity),
                    )
                })
                .fold(0, u64::saturating_add)
        });
        Ok(Self {
            value: record,
            _memory: Self::reserve(pool, bytes)?,
            _imports: Vec::new(),
            #[cfg(feature = "reasoning")]
            _shared_imports: Vec::new(),
        })
    }

    /// A private name needs only its payload lease. A shared name keeps an
    /// account reference so releasing the record returns one copy's credit.
    #[cfg(feature = "reasoning")]
    fn adopt_imports(&mut self, mut claims: Vec<crate::reasoning::imports::NameClaim>) {
        let mut shared = 0;
        for index in 0..claims.len() {
            if !claims[index].is_exclusive() {
                claims.swap(shared, index);
                shared += 1;
            }
        }
        self._imports = claims
            .drain(shared..)
            .map(|claim| claim.into_exclusive())
            .collect();
        self._shared_imports = claims.drain(..).map(|claim| claim.publish()).collect();
        if let Some(memory) = &mut self._memory {
            let unused = shared
                * (size_of::<sparkles_budget::MemoryLease>()
                    - size_of::<crate::reasoning::imports::RecordedImport>());
            memory
                .shrink(unused as u64)
                .expect("reserved transfer slots");
        }
    }

    pub(crate) fn reserve(
        pool: Option<&Arc<crate::sparql::pool::QueryPool>>,
        bytes: u64,
    ) -> Result<Option<sparkles_budget::MemoryLease>> {
        let Some(pool) = pool.filter(|_| bytes != 0) else {
            return Ok(None);
        };
        let parent = if pool.domain_stats().retained_capacity == 0 {
            pool.work_parent()
        } else {
            pool.retained_parent()
        };
        parent
            .reserve(bytes)
            .map(Some)
            .map_err(crate::reasoning::parent_error)
    }
}

impl DatasetState {
    /// Borrow the reasoning record kept with the dataset.
    pub fn read_reasoning(
        &self,
    ) -> parking_lot::MappedRwLockReadGuard<'_, Option<ReasoningRecord>> {
        parking_lot::RwLockReadGuard::map(self.reasoning.read(), |record| &record.value)
    }

    /// Describe an Auto warning without waiting for a publisher or reading
    /// history again. None means this request cannot use the current record.
    /// Unknown means the unchanged record itself has no comparable position.
    #[doc(hidden)]
    pub fn try_inference_warning(&self, revision: u64, at: u64) -> Option<InferenceWarning> {
        let guard = self.reasoning.try_read()?;
        // Record writers advance the revision before dropping the write guard.
        if revision != self.query_config_revision.load(Ordering::Acquire) {
            return None;
        }
        let record = guard.value.as_ref()?;
        if record.inherited_stale {
            return Some(InferenceWarning::Stale(None));
        }
        let Some(commit) = record.commit else {
            return Some(InferenceWarning::Unknown);
        };
        if record.position_source.as_deref() != Some("commit")
            || record.dataset_id.as_deref() != Some(self.store.dataset_id().to_string().as_str())
        {
            return Some(InferenceWarning::Unknown);
        }
        Some(InferenceWarning::Stale(at.checked_sub(commit)))
    }

    /// What `f` finds in the current reasoning record, or `None` while a publisher holds
    /// or waits for it.
    #[doc(hidden)]
    pub fn try_with_reasoning<T>(
        &self,
        f: impl FnOnce(Option<&ReasoningRecord>) -> T,
    ) -> Option<T> {
        self.reasoning
            .try_read()
            .map(|record| f(record.value.as_ref()))
    }

    /// Count commits for an already established stale read.
    #[doc(hidden)]
    pub fn try_reasoning_commits_since(&self, revision: u64, at: u64) -> Option<u64> {
        match self.try_inference_warning(revision, at)? {
            InferenceWarning::Stale(count) => count,
            InferenceWarning::Unknown => None,
        }
    }

    pub(crate) fn recorded_reasoning(&self) -> Arc<RecordedReasoning> {
        self.reasoning.read().clone()
    }

    /// Install a record restored by a newly opened dataset.
    pub(crate) fn restore_reasoning(&self, record: Option<ReasoningRecord>) -> Result<()> {
        self.replace_reasoning(Arc::new(RecordedReasoning::admit(
            record,
            self.pool.as_ref(),
        )?));
        Ok(())
    }

    /// Branches share both the immutable record and the pool that backs it.
    pub(crate) fn inherit_reasoning(&self, source: &Self) -> Result<()> {
        let journal = source.pending_imports.lock();
        let pending = journal.loaded.fork(self.pool.as_ref())?;
        self.replace_reasoning(source.recorded_reasoning());
        drop(journal);
        self.pending_imports.lock().loaded = pending;
        Ok(())
    }

    pub(crate) fn bump_query_config_revision(&self) {
        self.query_config_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    fn replace_reasoning(&self, record: Arc<RecordedReasoning>) {
        let retired = {
            let mut current = self.reasoning.write();
            let retired = std::mem::replace(&mut *current, record);
            #[cfg(feature = "reasoning")]
            {
                *self.published_reasoning.lock() = Arc::downgrade(&current);
            }
            self.bump_query_config_revision();
            retired
        };
        drop(retired);
    }

    /// Update the reasoning record in memory and, for a persistent dataset, in its
    /// directory.
    pub fn set_reasoning(&self, record: Option<ReasoningRecord>) -> Result<()> {
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            let mut journal = self.pending_imports.lock();
            let clear = record.is_none();
            self.write_reasoning(
                RecordedReasoning::admit(record, self.pool.as_ref())?,
                Arc::new,
            )?;
            if clear {
                #[cfg(feature = "reasoning")]
                {
                    journal.published_run = journal.prepare_run();
                }
                journal.clear_loaded(&self.store)?;
            }
            Ok(())
        })
    }

    /// Change only the schedule, serialized with journal publication. A
    /// completed refresh or clear must not be overwritten by a stale copy.
    #[cfg(feature = "reasoning")]
    #[doc(hidden)]
    pub fn set_reasoning_schedule(
        &self,
        auto: Option<crate::reasoning::AutoSetting>,
    ) -> Result<bool> {
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            let _journal = self.pending_imports.lock();
            let Some(mut record) = self.read_reasoning().clone() else {
                return Ok(false);
            };
            record.auto = auto;
            self.write_reasoning(
                RecordedReasoning::admit(Some(record), self.pool.as_ref())?,
                Arc::new,
            )?;
            Ok(true)
        })
    }

    #[cfg(feature = "reasoning")]
    pub(crate) fn finish_reasoning_clear(&self, run: u64, cache_generation: u64) -> Result<()> {
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(move || {
            let mut journal = self.pending_imports.lock();
            if run >= journal.published_run {
                // RDF clear has succeeded. Reject older publications even if writing
                // the metadata fails. Newer preparations keep their own sequence.
                self.closure
                    .clear_at_generation((!journal.is_latest(run)).then_some(cache_generation));
                journal.published_run = run;
                self.write_reasoning(RecordedReasoning::default(), Arc::new)?;
            }
            journal.finish_clear(&self.store, run)
        })
    }

    #[cfg(feature = "reasoning")]
    pub(crate) fn set_reasoning_admitted(
        &self,
        record: ReasoningRecord,
        memory: Option<sparkles_budget::MemoryLease>,
        claims: Vec<crate::reasoning::imports::NameClaim>,
        run: u64,
    ) -> Result<()> {
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(move || {
            let mut record = RecordedReasoning {
                value: Some(record),
                _memory: memory,
                _imports: Vec::new(),
                _shared_imports: Vec::new(),
            };
            let mut journal = self.pending_imports.lock();
            // Preparation runs under the RDF writer. A delayed facade can finish
            // after a later transaction has already published, even at the same head.
            if run < journal.published_run {
                return Err(Error::Component(Box::new(
                    crate::error::ComponentError::new(
                        "reasoner",
                        crate::reasoning::run::SUPERSEDED,
                        "a later materialization or clear superseded this record",
                    ),
                )));
            }
            // A schedule change can race the interval between RDF commit
            // and publication of its metadata. Keep the latest setting.
            record.value.as_mut().expect("prepared run").auto =
                self.read_reasoning().as_ref().and_then(|r| r.auto.clone());
            let mut retired = Ok(());
            self.write_reasoning(record, |mut record| {
                // The record is already durable. If the journal rewrite fails,
                // publish it with shared credit for the still-readable journal.
                if journal.can_retire(run) {
                    retired = journal.retire(
                        &self.store,
                        &record
                            .value
                            .as_ref()
                            .expect("published record")
                            .fetched_imports,
                    );
                }
                record.adopt_imports(claims);
                journal.published_run = run;
                Arc::new(record)
            })?;
            retired
        })
    }

    fn write_reasoning(
        &self,
        record: RecordedReasoning,
        publish: impl FnOnce(RecordedReasoning) -> Arc<RecordedReasoning>,
    ) -> Result<()> {
        // Save and replace under the same lock so concurrent writes publish in
        // file order. Release either reservation after unlocking.
        let retired = {
            let mut current = self.reasoning.write();
            if let Some(root) = self.store.root() {
                crate::reasoning::write_record(root, record.value.as_ref())?;
            }
            let published = publish(record);
            let retired = std::mem::replace(&mut *current, published);
            #[cfg(feature = "reasoning")]
            {
                *self.published_reasoning.lock() = Arc::downgrade(&current);
            }
            self.bump_query_config_revision();
            retired
        };
        drop(retired);
        // views and live queries switch to the new default graph
        self.views.mode_changed();
        Ok(())
    }
}

/// A dataset's store: its own, or a branch's, which the branch set of the dataset that
/// owns the branch keeps open. It derefs to the [`Store`].
#[doc(hidden)]
#[allow(clippy::large_enum_variant)]
pub enum StoreHandle {
    Own(Store),
    Branch(Arc<Store>),
}

impl std::ops::Deref for StoreHandle {
    type Target = Store;
    fn deref(&self) -> &Store {
        match self {
            StoreHandle::Own(s) => s,
            StoreHandle::Branch(s) => s,
        }
    }
}

impl From<Store> for StoreHandle {
    fn from(s: Store) -> StoreHandle {
        StoreHandle::Own(s)
    }
}

impl From<Arc<Store>> for StoreHandle {
    fn from(s: Arc<Store>) -> StoreHandle {
        StoreHandle::Branch(s)
    }
}

/// The most schema reports a dataset keeps: one for each selection that callers alternate
/// between, such as the default graph that the asking pipeline describes and the union
/// graph that `check_query` reads.
pub const SCHEMA_CACHE_ENTRIES: usize = 4;

/// The objects of the predicates measured at one state, for every selection.
#[derive(Default)]
pub struct ObjectsCache {
    /// the commit and the snapshot identity the entries belong to: past snapshots share
    /// one version, so the commit tells them apart
    pub state: (u64, u64),
    /// by (selection hash, predicate IRI)
    pub entries:
        std::collections::HashMap<(u64, String), Option<Arc<crate::schema::PredicateObjects>>>,
}

/// A computed schema report and what it was computed for.
pub struct SchemaCacheEntry {
    /// the commit the report was computed at
    pub identity: u64,
    /// hash of the selection parameters
    pub selection: u64,
    pub report: Arc<crate::schema::SchemaReport>,
    /// the state the report was computed at, for an in-memory dataset, whose past states
    /// a later report cannot otherwise be compared with
    pub mark: Option<crate::store::StateMark>,
}

impl Dataset {
    /// A new, empty in-memory dataset (Jena `DatasetFactory.createTxnMem()`).
    pub fn memory() -> Dataset {
        Dataset::from_store(Store::in_memory(StoreOptions::default()))
    }

    /// Open (or create) a persistent database directory (Jena `TDB2Factory.connectDataset`).
    /// The directory is locked for the lifetime of the dataset.
    pub fn open(path: impl AsRef<Path>) -> Result<Dataset> {
        Dataset::open_with(path, StoreOptions::default())
    }

    /// [`open`](Self::open) with options: a [`DatasetOptions`], or a `StoreOptions`.
    pub fn open_with(path: impl AsRef<Path>, opts: impl Into<DatasetOptions>) -> Result<Dataset> {
        let opts = opts.into();
        let store = Store::open(path.as_ref(), opts.opening_store())?;
        Dataset::try_from_store_with(store, opts)
    }

    /// [`open_with`](Self::open_with) for a database directory that must exist: one
    /// that does not, or that lost its `CURRENT` file, is an error, and nothing is
    /// created. The check is made again under the directory's lock
    /// ([`Store::open_existing`]), so a database removed meanwhile is not recreated.
    pub fn open_existing_with(
        path: impl AsRef<Path>,
        opts: impl Into<DatasetOptions>,
    ) -> Result<Dataset> {
        let opts = opts.into();
        let store = Store::open_existing(path.as_ref(), opts.opening_store(), None)?;
        Dataset::try_from_store_with(store, opts)
    }

    /// The dataset of an open store, with the state its directory configures.
    pub fn from_store(store: Store) -> Dataset {
        Dataset::from_store_with(store, DatasetOptions::default())
    }

    /// [`from_store`](Self::from_store) with the library's settings of `opts` (its
    /// `store` options are those `store` was opened with and are not read).
    pub fn from_store_with(store: impl Into<StoreHandle>, opts: DatasetOptions) -> Dataset {
        let store: StoreHandle = store.into();
        let reasoning = Self::admit_saved_reasoning(&store, &opts).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not admit the dataset's saved reasoning record");
            Default::default()
        });
        Self::from_store_and_record(store, None, opts, reasoning)
    }

    pub(crate) fn try_from_store_with(
        store: impl Into<StoreHandle>,
        opts: DatasetOptions,
    ) -> Result<Dataset> {
        Self::try_from_store_with_owner(store.into(), None, opts)
    }

    fn try_from_store_with_owner(
        store: StoreHandle,
        owner: Option<StateReference>,
        opts: DatasetOptions,
    ) -> Result<Dataset> {
        let reasoning = Self::admit_saved_reasoning(&store, &opts)?;
        Ok(Self::from_store_and_record(store, owner, opts, reasoning))
    }

    fn admit_saved_reasoning(
        store: &Store,
        opts: &DatasetOptions,
    ) -> Result<(RecordedReasoning, crate::reasoning::imports::PendingImports)> {
        let record = RecordedReasoning::admit(
            store.root().and_then(crate::reasoning::read_record),
            opts.pool.as_ref(),
        )?;
        let pending = store
            .root()
            .map(|root| {
                crate::reasoning::imports::PendingImports::read(
                    root,
                    store,
                    opts.pool.as_ref(),
                    record
                        .value
                        .as_ref()
                        .map_or(&[], |r| r.fetched_imports.as_slice()),
                )
            })
            .transpose()?
            .unwrap_or_default();
        Ok((record, pending))
    }

    fn from_store_and_record(
        store: StoreHandle,
        owner: Option<StateReference>,
        opts: DatasetOptions,
        (reasoning, pending): (RecordedReasoning, crate::reasoning::imports::PendingImports),
    ) -> Dataset {
        if let Some(pool) = &opts.pool {
            store.bind_bulk_pool(pool);
        }
        let shown = || {
            opts.name
                .as_deref()
                .map(|n| format!("/{n}"))
                .or_else(|| store.root().map(|r| r.display().to_string()))
                .unwrap_or_else(|| "(memory)".into())
        };
        // a new in-memory clone brings its source's validation and stored queries
        let cloned = match &store {
            StoreHandle::Own(s) => s.take_cloned_settings(),
            StoreHandle::Branch(_) => Vec::new(),
        };
        let queries = cloned
            .iter()
            .find(|(name, _)| name == crate::stored::FILE)
            // the clone was refused if these bytes do not parse
            .and_then(|(_, bytes)| crate::stored::Catalog::from_settings(bytes).ok())
            .unwrap_or_else(|| crate::stored::Catalog::open_or_broken(store.root()));
        let queries = Arc::new(queries);
        if let Some(e) = queries.broken() {
            tracing::error!(
                "stored queries of {}: {e}; they cannot be changed until it is fixed",
                shown()
            );
        }
        // an in-memory clone captures the queries with its snapshot
        store.register_queries(Arc::downgrade(&queries));
        // The dataset's merge gate reads its stored queries from this open catalog. It is
        // installed first, so the write guard keeps it and the file is read once.
        if let StoreHandle::Own(s) = &store {
            crate::gate::merge::install_with_catalog(s, queries.clone());
        }
        let installed = match store.root() {
            Some(_) => crate::write_guard::install(&store),
            None => crate::write_guard::install_cloned(&store, &cloned),
        };
        let (validation, guard_error) = match installed {
            Ok(Some(g)) => (Some(g), None),
            // a clone of an in-memory dataset whose own guard is missing
            Ok(None) => (None, store.guard_missing_reason()),
            Err(e) => {
                let why = e.to_string();
                tracing::error!(
                    "write-time validation of {}: {why}; writes are refused until it is fixed",
                    shown()
                );
                store.set_guard_missing_reason(Some(why.clone()));
                (None, Some(why))
            }
        };
        let rdfs = crate::reasoning::rdfs::load(&store);
        let query_reasoning = crate::reasoning::setting::load(&store);
        // Stored mappings are per dataset (spec F19 §8): a branch uses the open catalog of
        // the dataset it belongs to, so a change through either is seen by both.
        let mappings = match owner.as_ref().and_then(StateReference::upgrade) {
            Some(owner) => owner.mappings.clone(),
            None => {
                let own = crate::stored_mappings::Catalog::open_or_broken(store.root());
                if let Some(e) = own.broken() {
                    tracing::error!(
                        "stored mappings of {}: {e}; they cannot be changed until it is fixed",
                        shown()
                    );
                }
                Arc::new(own)
            }
        };
        let algo = Arc::new(crate::algo::catalog::Catalog::open_or_broken(store.root()));
        if let Some(e) = algo.broken() {
            tracing::error!(
                "named projections of {}: {e}; they cannot be changed until it is fixed",
                shown()
            );
        }
        #[cfg(feature = "graphql")]
        let graphql = sparkles_graphql::Catalog::open_or_broken(store.root());
        #[cfg(feature = "graphql")]
        if let Some(e) = graphql.broken() {
            tracing::error!(
                "GraphQL configuration of {}: {e}; it cannot be changed until it is fixed",
                shown()
            );
        }
        #[cfg(feature = "cypher")]
        let cypher = sparkles_cypher::Catalog::open_or_broken(store.root());
        #[cfg(feature = "cypher")]
        if let Some(e) = cypher.broken() {
            tracing::error!(
                "Cypher settings of {}: {e}; the defaults apply, and they cannot be changed until the file is fixed",
                shown()
            );
        }
        let origin = match store.root() {
            Some(root) => read_origin(&root.join(ORIGIN_FILE)),
            None => opts.origin,
        };
        // a branch's views are Phase 2: a branch keeps no view definitions
        let views_root = match &store {
            StoreHandle::Own(s) => s.root().map(Path::to_path_buf),
            StoreHandle::Branch(_) => None,
        };
        let seed = match &store {
            StoreHandle::Own(s) => s.take_cloned_views(),
            StoreHandle::Branch(_) => Vec::new(),
        };
        let views = crate::incr::Runtime::open_seeded(
            views_root,
            store.dataset_id(),
            opts.views.clone(),
            opts.pool.clone(),
            seed,
        );
        // backups and clones capture the views' definitions from the runtime, at the
        // same writer-lock boundary as the data
        if let StoreHandle::Own(s) = &store {
            let source: Arc<dyn crate::store::DefinitionSource> = views.clone();
            s.register_definitions(Arc::downgrade(&source));
        }
        let open_id = NEXT_OPEN_ID.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "reasoning")]
        let retained_parent = opts.pool.as_ref().map(|pool| pool.retained_parent());
        let reasoning = Arc::new(reasoning);
        let inner = Arc::new_cyclic(|weak| DatasetState {
            open_id,
            reference: StateReference {
                link: crate::store::lifecycle::WeakLink::new(weak.clone()),
            },
            views,
            views_worker: std::sync::OnceLock::new(),
            branches: Mutex::new(BTreeMap::new()),
            branch_gates: Default::default(),
            branch_handles: Mutex::new(Vec::new()),
            owner,
            closure_cache_triples: opts.closure_cache_triples,
            defer_views: opts.defer_views,
            views_prepared: std::sync::OnceLock::new(),
            #[cfg(test)]
            before_branch_views: Mutex::new(None),
            pool: opts.pool,
            name: opts.name,
            queries,
            mappings,
            algo,
            #[cfg(feature = "graphql")]
            graphql,
            #[cfg(feature = "cypher")]
            cypher,
            #[cfg(feature = "cypher")]
            cypher_facts: Default::default(),
            #[cfg(feature = "graphql")]
            graphql_definitions: Mutex::new(()),
            #[cfg(feature = "reasoning")]
            published_reasoning: Mutex::new(Arc::downgrade(&reasoning)),
            reasoning: RwLock::new(reasoning),
            pending_imports: Mutex::new(pending.into()),
            #[cfg(feature = "reasoning")]
            closure: sparkles_reasoner::Cache::new(opts.closure_cache_triples)
                .with_retained_parent(retained_parent),
            rdfs: RwLock::new(rdfs),
            query_reasoning: RwLock::new(query_reasoning),
            query_config_revision: std::sync::atomic::AtomicU64::new(0),
            query_defaults: Default::default(),
            idle_writer: Default::default(),
            validation: RwLock::new(validation),
            #[cfg(any(feature = "shacl", feature = "shex"))]
            validation_update: Mutex::new(()),
            guard_error: RwLock::new(guard_error),
            schema_cache: Mutex::new(Vec::new()),
            #[cfg(feature = "ontology")]
            ontology_cache: Mutex::new(Vec::new()),
            #[cfg(feature = "ontology")]
            classify_cache: Mutex::new(Default::default()),
            #[cfg(feature = "ontology")]
            classify_flight: Mutex::new(()),
            #[cfg(feature = "ontology")]
            classify_reload: std::array::from_fn(|_| Mutex::new(())),
            #[cfg(feature = "ontology")]
            entity_search: Default::default(),
            objects_cache: Mutex::new(ObjectsCache::default()),
            origin,
            jobs: Default::default(),
            store,
        });
        #[cfg(feature = "reasoning")]
        Self::configure_ql_check(&inner, inner.query_reasoning.read().as_ref());
        let ds = Dataset {
            _lifetime: Arc::new(DatasetLifetime(inner.reference.clone())),
            inner,
            alias: None,
        };
        // a view with `onFailure: reject` holds from the first write on
        if !ds.inner.defer_views {
            ds.prepare_views();
        }
        ds
    }

    /// A dataset around a store others share (a branch's, which its dataset keeps open),
    /// with the state the branch's directory configures.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn from_shared(store: Arc<Store>, opts: DatasetOptions) -> Result<Dataset> {
        Dataset::try_from_store_with(StoreHandle::Branch(store), opts)
    }

    /// A dataset around a store others share (a branch's, which its dataset keeps open),
    /// with the state the branch's directory configures and a weak link to its owner.
    pub(crate) fn from_shared_with_owner(
        store: Arc<Store>,
        owner: StateReference,
        opts: DatasetOptions,
    ) -> Result<Dataset> {
        Dataset::try_from_store_with_owner(StoreHandle::Branch(store), Some(owner), opts)
    }

    /// Upgrade this branch handle's owning dataset state, if it is a branch handle whose
    /// owner is still open.
    pub(crate) fn owner_state(&self) -> Option<Arc<DatasetState>> {
        self.inner.owner.as_ref()?.upgrade()
    }

    fn branches_in_use(&self) -> bool {
        let branches = self.state().branches.lock();
        let mut handles = self.state().branch_handles.lock();
        handles.retain(|weak| weak.strong_count() > 0);
        handles.iter().any(|weak| {
            let cached = branches
                .values()
                .filter(|ds| std::ptr::eq(Arc::as_ptr(&ds.inner), weak.as_ptr()))
                .count();
            // Counts only avoid a conservative preflight false positive. The
            // final close still requires exact unique owning allocations.
            weak.strong_count() > cached
        })
    }

    /// The views runtimes of this dataset and of the branches it keeps open, each
    /// once, for a catalog that pauses their workers around a close. `None` when a
    /// branch cache stays locked until `until`. A thread that drops a cached branch
    /// holds the cache while it waits for that branch's views round, and the round can
    /// be the caller, so the wait for the cache is bounded.
    pub(crate) fn views_runtimes(
        &self,
        until: std::time::Instant,
    ) -> Option<Vec<Arc<crate::incr::Runtime>>> {
        fn collect(
            state: &DatasetState,
            until: std::time::Instant,
            out: &mut Vec<Arc<crate::incr::Runtime>>,
        ) -> bool {
            if out.iter().any(|r| Arc::ptr_eq(r, &state.views)) {
                return true;
            }
            out.push(state.views.clone());
            let Some(branches) = state.branches.try_lock_until(until) else {
                return false;
            };
            branches
                .values()
                .all(|branch| collect(&branch.inner, until, out))
        }
        let mut out = Vec::new();
        collect(&self.inner, until, &mut out).then_some(out)
    }

    /// A worker round holds its own snapshot. Let it finish before
    /// attributing that snapshot to a reader and resetting the idle timer.
    #[doc(hidden)]
    pub fn idle_pinned(&self) -> bool {
        let until = std::time::Instant::now() + crate::catalog::WORKER_WAIT;
        let Some(_pause) = self.inner.views.pause_worker(until) else {
            return true;
        };
        self.idle_pinned_paused()
    }

    /// The paused views worker owns one commit receiver. Every other
    /// receiver and every live view subscription is an independent pin.
    pub(crate) fn idle_pinned_paused(&self) -> bool {
        let worker = self.inner.views_worker.get().is_some_and(|worker| {
            worker
                .0
                .lock()
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
        });
        self.inner.views.live_count() != 0
            || self.inner.read_reasoning().is_some()
            || self.store().idle_pinned(worker)
    }

    pub(crate) fn in_use_without_self(&self) -> bool {
        Arc::strong_count(&self.inner) > 2 || self.branches_in_use()
    }

    pub(crate) fn in_use(&self) -> bool {
        Arc::strong_count(&self.inner) > 1 || self.branches_in_use()
    }

    /// The underlying store (ids, snapshots, low-level scans).
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The dataset's state beside its store, for the server. Programs use the methods of
    /// `Dataset` and its handles.
    #[doc(hidden)]
    pub fn state(&self) -> &DatasetState {
        &self.inner
    }

    /// The shared state, for hosts that keep a weak reference to it.
    #[doc(hidden)]
    pub fn inner_state(&self) -> &Arc<DatasetState> {
        &self.inner
    }
    /// A built-in weak lifetime reference which preserves exact opening identity.
    #[doc(hidden)]
    pub fn state_reference(&self) -> StateReference {
        self.inner.reference.clone()
    }

    pub(crate) fn close_for_disposal(
        self,
        release_entries: impl FnOnce(),
        on_closed: impl FnOnce(u64, &Store),
    ) -> std::result::Result<Option<ReasoningRecord>, RefusedClose> {
        lifecycle::close(self, release_entries, on_closed)
    }

    /// The name a catalog or a server gave the dataset, if any.
    pub fn name(&self) -> Option<&str> {
        self.alias.as_deref().or(self.inner.name.as_deref())
    }

    /// The installed write-time validation, if any.
    pub fn write_guard(&self) -> Option<WriteGuard> {
        self.inner.validation.read().clone()
    }

    /// Record the guard that a new configuration installed on the store (or `None` once
    /// it is removed): the guard an earlier open could not install no longer applies.
    #[doc(hidden)]
    pub fn set_write_guard(&self, g: Option<WriteGuard>) {
        *self.inner.validation.write() = g;
        *self.inner.guard_error.write() = None;
        self.inner.store.set_guard_missing_reason(None);
    }

    /// Why the write guard that the dataset's `validation.json` asks for could not be
    /// installed. While this is set, writes fail with [`Error::GuardMissing`].
    pub fn guard_error(&self) -> Option<String> {
        self.inner.guard_error.read().clone()
    }

    /// The reasoning record of the last materialization, if any.
    pub fn reasoning_record(&self) -> Option<ReasoningRecord> {
        self.inner.read_reasoning().clone()
    }

    /// Read the record for a request without waiting past its stop condition.
    #[cfg(feature = "reasoning")]
    pub(crate) fn reasoning_record_with(
        &self,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<ReasoningRecord>> {
        loop {
            check()?;
            if let Some(guard) = self
                .inner
                .reasoning
                .try_read_for(std::time::Duration::from_millis(10))
            {
                let record = Arc::clone(&*guard);
                drop(guard);
                check()?;
                return Ok(record.value.clone());
            }
        }
    }

    /// The query-time reasoning setting (spec F17 §2.2), if any.
    pub fn query_reasoning(&self) -> Option<crate::reasoning::QuerySetting> {
        self.inner.query_reasoning.read().clone()
    }

    /// Set (or with `None` remove) the query-time reasoning setting, in memory and, for a
    /// persistent dataset, in its directory. The setting is checked first.
    pub fn set_query_reasoning(
        &self,
        setting: Option<crate::reasoning::QuerySetting>,
    ) -> Result<()> {
        if let Some(s) = &setting {
            s.validate()?;
        }
        // one change at a time: the file and the setting in memory change together, and
        // the file's temporary copy has one writer
        let mut current = self.inner.query_reasoning.write();
        if let Some(root) = self.inner.store.root() {
            crate::reasoning::setting::write(root, setting.as_ref())?;
        }
        #[cfg(feature = "reasoning")]
        Self::configure_ql_check(&self.inner, setting.as_ref());
        *current = setting;
        self.inner.bump_query_config_revision();
        Ok(())
    }

    #[cfg(feature = "reasoning")]
    fn configure_ql_check(
        state: &Arc<DatasetState>,
        setting: Option<&crate::reasoning::QuerySetting>,
    ) {
        use sparkles_reasoner::{Profile, ProfileRequest, query::QueryReasoner};
        let Some(setting) = setting.filter(|s| {
            matches!(
                s.profile_request(),
                Ok(Some(ProfileRequest::Explicit(Profile::OwlQl)))
            )
        }) else {
            state.store.set_terminology_check(None);
            return;
        };
        let explicit = setting.run_inputs().ok().flatten();
        // The publisher holds the writer. Bound even a cold check on an
        // unpooled dataset. Queries can retry a refused build independently.
        const DEFAULT_CHECK_MILLIS: u64 = 1_000;
        const DEFAULT_CHECK_BYTES: u64 = 64 << 20;
        let timeout = std::time::Duration::from_millis(
            setting.budget.max_millis.unwrap_or(DEFAULT_CHECK_MILLIS),
        );
        let weak = Arc::downgrade(state);
        let check = move |snap: Arc<crate::store::Snapshot>| {
            let Some(state) = weak.upgrade() else { return };
            let commit = snap.commit;
            let run = || -> Result<()> {
                let start = std::time::Instant::now();
                let inputs = match &explicit {
                    Some(inputs) => inputs.clone(),
                    None => {
                        let record = state
                            .published_reasoning
                            .lock()
                            .upgrade()
                            .expect("the open dataset owns its published record");
                        record
                            .value
                            .as_ref()
                            .map(|r| r.run_inputs())
                            .transpose()?
                            .unwrap_or_default()
                    }
                };
                let req = crate::sparql::reasoning::SessionRequest {
                    snap,
                    readable: None,
                    stop: Arc::new(move || {
                        if start.elapsed() >= timeout {
                            Err(Error::Timeout)
                        } else {
                            Ok(())
                        }
                    }),
                    no_cache: false,
                    max_memory: state.pool.is_none().then_some(DEFAULT_CHECK_BYTES),
                    memory_parent: state.pool.as_ref().map(|pool| pool.work_parent()),
                };
                let reasoner = QueryReasoner::new(Profile::OwlQl, &Default::default(), inputs)
                    .map_err(crate::handles::from_anyhow)?;
                reasoner.owl_ql_tbox_guarded(&req)?;
                Ok(())
            };
            if let Err(error) = run() {
                tracing::warn!(commit, %error, "OWL QL check failed after publication");
            }
        };
        state
            .store
            .set_terminology_check(Some(crate::store::TerminologyCheck(Box::new(check))));
    }

    /// Monotonic revision that advances on every change to dataset-level query settings
    /// (materialized reasoning record, query-time reasoning setting, RDFS on read),
    /// including changes that restore a previous value.
    pub fn query_config_revision(&self) -> u64 {
        self.inner
            .query_config_revision
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The reasoning mode of a query that names none: the setting's default, else
    /// materialized reasoning, which reads the inferred graph while the dataset has one.
    /// HTTP queries and `sparkles query` follow it. [`Dataset::query`] and the other
    /// query methods read the materialized inferences as before, and a caller follows the
    /// setting with `inference_view(default_reasoning_mode())`.
    pub fn default_reasoning_mode(&self) -> crate::reasoning::ReasoningMode {
        self.inner
            .query_reasoning
            .read()
            .as_ref()
            .and_then(|s| s.default_mode())
            .unwrap_or_default()
    }

    /// The query-time reasoner of this dataset (spec F17), for
    /// [`QueryOptions::reasoning`] with `reasoner.provider()`. With `profile`, it has
    /// that profile's rules. Without, it has the profile and rules of the query-time
    /// setting, else those of the last materialization, and fails when the dataset has
    /// neither. It reads the input graphs the setting names, else those of the last
    /// materialization (the default graph and its imports when there is none), and the
    /// vocabularies of the last materialization when the profile is the same. Backward
    /// rules of a custom rule set take part, which materialization skips.
    #[cfg(feature = "reasoning")]
    pub fn query_reasoner(
        &self,
        profile: Option<sparkles_reasoner::Profile>,
    ) -> Result<sparkles_reasoner::query::QueryReasoner> {
        let record = self.reasoning_record();
        let setting = self.query_reasoning();
        let profile = match (
            profile,
            setting.as_ref().and_then(|s| s.profile().transpose()),
        ) {
            (Some(p), _) => p,
            (None, Some(p)) => p?,
            (None, None) => match &record {
                Some(r) => r.profile()?,
                None => {
                    return Err(Error::invalid(
                        "query-time reasoning needs a profile: name one, set the dataset's \
                         query-time reasoning, or materialize the dataset first so that its \
                         profile applies",
                    ));
                }
            },
        };
        let extras = match &record {
            Some(r) if r.profile == profile.name() => r.extras()?,
            _ => Default::default(),
        };
        let inputs = match setting.as_ref().and_then(|s| s.run_inputs().transpose()) {
            Some(i) => i?,
            None => match &record {
                Some(r) => r.run_inputs()?,
                None => Default::default(),
            },
        };
        let mut reasoner = sparkles_reasoner::query::QueryReasoner::new(profile, &extras, inputs)
            .map_err(crate::handles::from_anyhow)?;
        if let Some(pool) = &self.inner.pool {
            reasoner = reasoner.with_pool(pool.clone());
        }
        Ok(reasoner)
    }

    /// Under the `owl-ql` query-time profile (spec F17 §7), what the rewriting reads of
    /// the ontology in the input graphs that `opts` reads at the head: the axioms of
    /// OWL 2 QL, and those outside it or unused, which the rewriting ignores. `None`
    /// when the dataset's query-time profile is another.
    #[cfg(feature = "reasoning")]
    pub fn owl_ql_status(&self, opts: &QueryOptions) -> Result<Option<serde_json::Value>> {
        use sparkles_reasoner::{Profile, ProfileRequest};
        let Some(setting) = self.query_reasoning() else {
            return Ok(None);
        };
        let profile = setting.profile_request()?;
        if !matches!(
            profile,
            Some(ProfileRequest::Explicit(Profile::OwlQl) | ProfileRequest::Auto)
        ) {
            return Ok(None);
        }
        let req = self.reasoning_status_request(opts)?;
        if matches!(profile, Some(ProfileRequest::Auto))
            && self.routing_for_request(&setting, &req)?["resolvedProfile"] != "owl-ql"
        {
            return Ok(None);
        }
        let reasoner = self.query_reasoner(Some(Profile::OwlQl))?;
        let Some(t) = reasoner.owl_ql_tbox_for_read(&req)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::json!({
            "axioms": t.axioms,
            "outsideCount": t.outside_count,
            "outside": t.outside,
            "unused": t.unused,
            "unmapped": t.unmapped,
            "untyped": t.untyped,
            "checkedAt": t.checked_at,
        })))
    }

    /// Resolve a query-time `"auto"` profile setting against the current snapshot as the
    /// caller of `opts` reads it, returning its snapshot-qualified routing decision.
    #[cfg(feature = "reasoning")]
    pub fn query_routing_status(&self, opts: &QueryOptions) -> Result<Option<serde_json::Value>> {
        let Some(setting) = self.query_reasoning() else {
            return Ok(None);
        };
        if !matches!(
            setting.profile_request()?,
            Some(sparkles_reasoner::ProfileRequest::Auto)
        ) {
            return Ok(None);
        }
        let req = self.reasoning_status_request(opts)?;
        self.routing_for_request(&setting, &req).map(Some)
    }

    #[cfg(feature = "reasoning")]
    fn reasoning_status_request(
        &self,
        opts: &QueryOptions,
    ) -> Result<crate::sparql::reasoning::SessionRead> {
        use crate::sparql::reasoning::SessionRequest;
        let opts = crate::overview::one_deadline(opts)?;
        let cancel = opts.cancel.clone();
        let cancellation = opts.cancellation.clone();
        let deadline = opts.deadline;
        let stop = move || {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
            {
                return Err(crate::Error::Cancelled);
            }
            if let Some(cancellation) = &cancellation {
                cancellation.check()?;
            }
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                return Err(crate::Error::Timeout);
            }
            Ok(())
        };
        stop()?;
        let snap = self.snapshot();
        if let Some(policy) = &opts.graphs {
            policy.validate_bound_snapshot(&snap)?;
        }
        let memory_parent = opts.grant.as_ref().map(|g| g.memory_parent()).or_else(|| {
            opts.pool
                .as_ref()
                .or(self.inner.pool.as_ref())
                .map(|p| p.work_parent())
        });
        SessionRequest {
            snap,
            readable: opts.graphs.clone(),
            stop: Arc::new(stop),
            max_memory: opts.max_memory_bytes,
            memory_parent,
            no_cache: opts.no_cache,
        }
        .prepare_read_only()
    }

    #[cfg(feature = "reasoning")]
    fn routing_for_request(
        &self,
        setting: &crate::reasoning::QuerySetting,
        req: &crate::sparql::reasoning::SessionRead,
    ) -> Result<serde_json::Value> {
        let access_scope = if req.readable.is_some() || req.snap.has_mask() {
            "restricted"
        } else {
            "all"
        };
        let record = self.reasoning_record_with(&*req.stop)?;
        let inputs = match setting.run_inputs()? {
            Some(i) => i,
            None => match &record {
                Some(r) => r.run_inputs()?,
                None => Default::default(),
            },
        };
        let extras = match &record {
            Some(r) => r.extras()?,
            None => Default::default(),
        };
        let allow_materialized = setting.default.as_deref() == Some("auto");
        let provider = crate::reasoning::auto::AutoProfileProvider::new(
            self.clone(),
            inputs.clone(),
            extras.clone(),
            allow_materialized,
            setting.stale_allowed(),
            setting.budget.max_derived,
            setting.budget.max_union,
            self.inner.pool.clone(),
        );
        let decision = provider.resolve_prepared(req)?;
        let digest = sparkles_reasoner::effective_program_digest(
            &decision.resolved_profile,
            &extras,
            &inputs,
        );
        let mut out = serde_json::json!({
            "requestedProfile": decision.requested_profile,
            "resolvedProfile": decision.resolved_profile.name(),
            "routerVersion": decision.router_version,
            "routeReasons": decision.route_reasons,
            "sourceCommit": decision.source_commit,
            "accessScope": access_scope,
            "programDigest": digest,
        });
        if decision.coverage.outside_rl_axioms > 0 {
            out["outsideRlAxioms"] = decision.coverage.outside_rl_axioms.into();
        }
        Ok(out)
    }

    /// Where a clone was made from: the `origin.json` of a persistent clone, or what an
    /// in-memory clone keeps.
    pub fn origin(&self) -> Option<&serde_json::Value> {
        self.inner.origin.as_ref()
    }

    /// Current read snapshot.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.inner.store.snapshot()
    }

    /// The shared query memory pool attached to this dataset, if any.
    pub fn pool(&self) -> Option<&Arc<crate::sparql::pool::QueryPool>> {
        self.inner.pool.as_ref()
    }

    // ------------------------------------------------------------------ loading ------

    /// Load a file; the format is taken from the extension (`.ttl`, `.nt.gz`, `.trig`, …).
    /// Jena's TriX (`.trix`), RDF Thrift (`.rt`, `.trdf`), RDF Protobuf (`.rpb`,
    /// `.pbrdf`) and RDF/JSON (`.rj`) are read too, straight from the file.
    /// Returns the number of new quads.
    pub fn load_file(&self, path: impl AsRef<Path>) -> Result<u64> {
        self.load_files([path])
    }

    /// Load a file's triples into a named graph. Named graphs of a quad syntax are kept.
    pub fn load_file_into(&self, path: impl AsRef<Path>, graph: &str) -> Result<u64> {
        let g = NamedNode::new(graph).map_err(|e| Error::invalid(e.to_string()))?;
        let sources = crate::syntax::file_sources([path], Some(g))?;
        self.load_sources(sources)
    }

    /// Load many files at once (parallel bulk path for large inputs), in the syntaxes
    /// [`load_file`](Self::load_file) reads.
    pub fn load_files(&self, paths: impl IntoIterator<Item = impl AsRef<Path>>) -> Result<u64> {
        let sources = crate::syntax::file_sources(paths, None)?;
        self.load_sources(sources)
    }

    /// Load RDF text in a W3C syntax ([`RdfFormat`](crate::io::RdfFormat)) or one of Jena's
    /// ([`JenaFormat`](crate::jena_formats::JenaFormat)).
    pub fn load_str(&self, data: &str, format: impl Into<RdfSyntax>) -> Result<u64> {
        self.load_bytes(data.as_bytes(), format, None, None)
    }

    /// Load RDF text into a named graph.
    pub fn load_str_into(
        &self,
        data: &str,
        format: impl Into<RdfSyntax>,
        graph: &str,
    ) -> Result<u64> {
        self.load_bytes(data.as_bytes(), format, None, Some(graph))
    }

    /// Load RDF in any syntax, including the binary ones (RDF Thrift and RDF Protobuf).
    /// Relative IRIs resolve against `base` when there is one, and triples go to
    /// `graph` when there is one. Named graphs of a quad syntax are kept. A gzip, bzip2,
    /// xz, zstd, lz4 or snappy compressed body is decompressed as a file would be.
    pub fn load_bytes(
        &self,
        data: &[u8],
        format: impl Into<RdfSyntax>,
        base: Option<&str>,
        graph: Option<&str>,
    ) -> Result<u64> {
        let g = graph
            .map(|g| NamedNode::new(g).map_err(|e| Error::invalid(e.to_string())))
            .transpose()?;
        let mut source = Source::from_bytes(data.to_vec(), format, g);
        source.base = base.map(str::to_owned);
        self.load_sources(vec![source])
    }

    fn load_sources(&self, sources: Vec<Source>) -> Result<u64> {
        self.inner.store.load(&sources)
    }

    /// Load sources in one commit and return its receipt.
    pub fn load_sources_receipt(&self, sources: Vec<Source>) -> Result<Receipt> {
        self.inner.store.load_as(&sources, CommitKind::Load)
    }

    /// Load sources in one commit under `ctl`, which can cancel the load, bound its time
    /// and receive its progress. Set
    /// [`WriteOptions::load_progress`](crate::guard::WriteOptions::load_progress) on
    /// [`Store::load_with`](crate::store::Store::load_with) instead to receive the
    /// predicted time remaining as well.
    pub fn load_sources_with_control(
        &self,
        sources: Vec<Source>,
        ctl: &crate::task::Control,
    ) -> Result<Receipt> {
        self.inner
            .store
            .load_with_control(&sources, CommitKind::Load, &Default::default(), ctl)
    }

    // ------------------------------------------------------------------ commits ------

    /// The dataset id: a UUID created with the database, naming its commit history.
    pub fn dataset_id(&self) -> uuid::Uuid {
        self.inner.store.dataset_id()
    }

    /// The dataset's replication role (`Primary`, `Replica`, or `Demoted`).
    pub fn role(&self) -> crate::replication::Role {
        self.inner.store.role()
    }

    /// Set the dataset's replication role durably in `replication.json`.
    pub fn set_role(&self, role: crate::replication::Role) -> Result<()> {
        self.inner.store.set_role(role)
    }

    /// Previous dataset identities recorded across promotions (spec F10 §4.7).
    pub fn lineage(&self) -> Vec<crate::replication::LineageEntry> {
        self.inner.store.lineage()
    }

    /// Apply replicated commits in order with batched WAL fsync (spec F10 §4.2).
    pub fn apply_replicated(
        &self,
        commits: &[crate::replication::ReplicatedCommit],
    ) -> Result<u64> {
        self.inner.store.apply_replicated(commits)
    }

    /// Online adoption of a verified copied generation whose head is at or after this
    /// replica's head (spec F10 §4.3).
    pub fn adopt_generation(&self, staged: &std::path::Path) -> Result<CommitInfo> {
        self.inner.store.adopt_generation(staged)
    }

    /// Promote a replica dataset to a writable primary, minting a new dataset UUID and
    /// appending its prior identity to `lineage` (spec F10 §2.7).
    pub fn promote(&self) -> Result<(uuid::Uuid, crate::replication::LineageEntry)> {
        self.inner.store.promote()
    }

    /// Validate every typed followed settings file staged in `dir` BEFORE touching live
    /// dataset files or prefixes (spec F10 §4.6, R14a; P1-5).
    pub fn validate_followed_settings_dir(&self, dir: &std::path::Path) -> Result<()> {
        crate::formats::check_dataset_dir(dir)?;
        // Stored queries (`queries.json`).
        let _ = crate::stored::Catalog::open(Some(dir))?;
        // RDFS on read (`rdfs.json` + optional `rdfs-schema.nt`).
        let _ = crate::reasoning::rdfs::try_load_dir(dir)?;
        // Query-time reasoning (`query-reasoning.json`).
        let _ = crate::reasoning::setting::try_read(dir)?;
        // Materialized reasoning record (`reasoning.json`) + memory admission.
        if let Some(rec) = crate::reasoning::try_read_record(dir)? {
            let _ = RecordedReasoning::admit(Some(rec), self.inner.pool.as_ref())?;
        }
        // Write-time validation (`validation.json` + shapes/schema files + candidate guard).
        crate::write_guard::validate_dir(dir, &self.inner.store)?;
        // Auxiliary index configs (`text.json`, `geo.json`, `vector.json`).
        if let Ok(bytes) = std::fs::read(dir.join("text.json")) {
            let _cfg: crate::text::TextConfig =
                crate::formats::settings_from_slice("text.json", &bytes)?;
        }
        let _ = crate::geo::read_config(dir)?;
        if let Ok(bytes) = std::fs::read(dir.join(crate::vector::config::CONFIG_FILE)) {
            let cfg: crate::vector::config::VectorConfigFile = serde_json::from_slice(&bytes)
                .map_err(|e| {
                    Error::invalid(format!("{}: {e}", crate::vector::config::CONFIG_FILE))
                })?;
            cfg.validate()?;
        }
        Ok(())
    }

    /// Reload live in-memory dataset settings (`queries.json`, `rdfs.json`,
    /// `query-reasoning.json`, `reasoning.json`, `validation.json`) from disk after a
    /// read replica installs followed settings from its primary (spec F10 §4.6, R14a).
    pub fn reload_followed_settings(&self) -> Result<()> {
        self.inner.queries.reload_from_disk()?;
        let (rdfs, query_reasoning, raw_record) = match self.inner.store.root() {
            Some(root) => (
                crate::reasoning::rdfs::try_load_dir(root)?,
                crate::reasoning::setting::try_read(root)?,
                crate::reasoning::try_read_record(root)?,
            ),
            None => (None, None, None),
        };
        let record = RecordedReasoning::admit(raw_record, self.inner.pool.as_ref())?;
        *self.inner.rdfs.write() = rdfs;
        {
            let mut current = self.inner.query_reasoning.write();
            #[cfg(feature = "reasoning")]
            Self::configure_ql_check(&self.inner, query_reasoning.as_ref());
            *current = query_reasoning;
        }
        self.inner.replace_reasoning(Arc::new(record));
        match crate::write_guard::install(&self.inner.store) {
            Ok(g) => {
                if g.is_none() {
                    self.inner.store.set_guard(None);
                    self.inner.store.set_guard_required(false);
                }
                *self.inner.validation.write() = g;
                *self.inner.guard_error.write() = None;
                self.inner.store.set_guard_missing_reason(None);
                Ok(())
            }
            Err(e) => {
                let why = e.to_string();
                *self.inner.validation.write() = None;
                *self.inner.guard_error.write() = Some(why.clone());
                self.inner.store.set_guard_missing_reason(Some(why));
                Err(e)
            }
        }
    }

    /// The latest commit.
    pub fn head_commit(&self) -> CommitInfo {
        self.inner.store.head_commit()
    }

    /// A page of commit metadata (newest first for [`CommitRange::Latest`] and
    /// [`CommitRange::Before`], oldest first for [`CommitRange::After`]).
    pub fn commits(&self, range: CommitRange, limit: usize) -> CommitPage {
        self.inner.store.commits(range, limit)
    }

    // ------------------------------------------------------------------- SPARQL ------

    /// Run any SPARQL query and get the full result (solutions, boolean or triples, plus
    /// the executed plan and timings), with the dataset's query defaults (see
    /// [`query_options`](Self::query_options)).
    pub fn query(&self, query: &str) -> Result<QueryResult> {
        crate::sparql::query(self.inner.store.snapshot(), query, &self.query_options())
    }

    /// [`query`](Self::query) with options. The dataset fills each of its defaults that
    /// `opts` leaves unset, as [`with_query_defaults`](Self::with_query_defaults)
    /// describes, and every field `opts` sets wins.
    pub fn query_with(&self, query: &str, opts: &QueryOptions) -> Result<QueryResult> {
        crate::sparql::query(
            self.inner.store.snapshot(),
            query,
            &self.with_query_defaults(opts),
        )
    }

    /// Open a snapshot-owning SELECT batch cursor. Unsupported operators have
    /// visible, budgeted eager fallback; the ordinary query APIs remain eager.
    pub fn select_cursor(&self, query: &str) -> Result<crate::sparql::QueryCursor> {
        self.select_cursor_with(query, &self.query_options(), &Default::default())
    }

    /// Open a SELECT cursor with explicit query budgets and batch/fallback options.
    pub fn select_cursor_with(
        &self,
        query: &str,
        opts: &QueryOptions,
        cursor: &crate::sparql::CursorOptions,
    ) -> Result<crate::sparql::QueryCursor> {
        crate::sparql::select_cursor(
            self.inner.store.snapshot(),
            query,
            &self.with_query_defaults(opts),
            cursor,
        )
    }

    pub fn query_cursor_with(
        &self,
        query: &str,
        opts: &QueryOptions,
        cursor: &crate::sparql::CursorOptions,
    ) -> Result<crate::sparql::QueryExecution> {
        crate::sparql::query_cursor(
            self.inner.store.snapshot(),
            query,
            &self.with_query_defaults(opts),
            cursor,
        )
    }

    /// Run a query in the default [`ExecutionMode::Auto`](crate::sparql::ExecutionMode),
    /// which opens a cursor for every query, as
    /// [`QueryExecution`](crate::sparql::QueryExecution) describes.
    /// [`Dataset::query`] always runs eagerly.
    pub fn query_execution(&self, query: &str) -> Result<crate::sparql::QueryExecution> {
        self.query_execution_with(
            query,
            &self.query_options(),
            &Default::default(),
            Default::default(),
        )
    }

    /// Open eager, explicit pull, or conservatively selected automatic execution.
    pub fn query_execution_with(
        &self,
        query: &str,
        opts: &QueryOptions,
        cursor: &crate::sparql::CursorOptions,
        mode: crate::sparql::ExecutionMode,
    ) -> Result<crate::sparql::QueryExecution> {
        crate::sparql::query_execution(
            self.inner.store.snapshot(),
            query,
            &self.with_query_defaults(opts),
            cursor,
            mode,
        )
    }

    /// Open a snapshot-owning CONSTRUCT/DESCRIBE cursor with default options.
    pub fn graph_cursor(&self, query: &str) -> Result<crate::sparql::GraphCursor> {
        self.graph_cursor_with(query, &self.query_options(), &Default::default())
    }

    pub fn graph_cursor_with(
        &self,
        query: &str,
        opts: &QueryOptions,
        cursor: &crate::sparql::CursorOptions,
    ) -> Result<crate::sparql::GraphCursor> {
        crate::sparql::graph_cursor(
            self.inner.store.snapshot(),
            query,
            &self.with_query_defaults(opts),
            cursor,
        )
    }

    /// The options a query of this dataset runs with by default. They hold RDFS on read
    /// when the dataset has it set, the graph of materialized inferences
    /// ([`INFERRED_GRAPH`](crate::reasoning::INFERRED_GRAPH)) as part of the default
    /// graph while the dataset has a reasoning record, the dataset's DESCRIBE
    /// setting and its reading of errors in aggregates. Their `defaults_applied` is set, so the dataset uses them as given: a
    /// caller changes a field to override a default, such as clearing
    /// `default_graph_extra` to leave the inferences out or setting `rdfs` to `None` to
    /// turn RDFS on read off for one query.
    pub fn query_options(&self) -> QueryOptions {
        let defaults = self.cached_defaults();
        self.options_with_views(
            defaults.rdfs.clone(),
            defaults.extra.clone(),
            defaults.describe.clone(),
            defaults.aggregate_errors,
            defaults.views.clone(),
        )
    }

    fn cached_defaults(&self) -> Arc<CachedQueryDefaults> {
        let state = &self.inner;
        let revisions = || {
            (
                self.query_config_revision(),
                state.store.query_config_revision(),
            )
        };
        loop {
            let before = revisions();
            // DatasetState exposes the RDFS lock publicly. A caller may replace
            // its Arc directly without incrementing either revision. Do not
            // nest the cache and RDFS locks or rely on pointer addresses after
            // dropping the owning Arc.
            let cached = state.query_defaults.read().clone();
            if let Some(hit) = cached
                && hit.revisions == before
                && hit.rdfs.as_ref().map(Arc::as_ptr) == state.rdfs.read().as_ref().map(Arc::as_ptr)
                && revisions() == before
            {
                return hit;
            }
            // Do not hold the cache lock while sampling mutable settings.
            let (rdfs, extra) = crate::reasoning::mode::materialized(state);
            let defaults = Arc::new(CachedQueryDefaults {
                revisions: before,
                rdfs,
                extra,
                describe: state.store.describe_settings(),
                aggregate_errors: state.store.aggregate_errors(),
                views: self.view_source(),
            });
            let mut slot = state.query_defaults.write();
            if before == revisions() {
                *slot = Some(defaults.clone());
                return defaults;
            }
        }
    }

    fn view_source(&self) -> Arc<crate::handles::views::Source> {
        Arc::new(crate::handles::views::Source {
            evaluated: None,
            state: self.inner.reference.clone(),
        })
    }

    /// Build default [`QueryOptions`] from already-sampled dataset and store settings
    /// without re-reading mutable setting locks.
    pub fn query_options_from_sampled(
        &self,
        rdfs: Option<Arc<RdfsOnRead>>,
        default_graph_extra: Vec<String>,
        describe: crate::sparql::describe::DescribeOptions,
        aggregate_errors: crate::sparql::AggregateErrors,
    ) -> QueryOptions {
        self.options_with_views(
            rdfs,
            default_graph_extra,
            describe,
            aggregate_errors,
            self.view_source(),
        )
    }

    fn options_with_views(
        &self,
        rdfs: Option<Arc<RdfsOnRead>>,
        default_graph_extra: Vec<String>,
        describe: crate::sparql::describe::DescribeOptions,
        aggregate_errors: crate::sparql::AggregateErrors,
        views: Arc<crate::handles::views::Source>,
    ) -> QueryOptions {
        let state = &self.inner;
        QueryOptions {
            rdfs,
            default_graph_extra,
            stored_describe: self.stored_describe(&describe.mode),
            describe,
            aggregate_errors: Some(aggregate_errors),
            pool: state.pool.clone(),
            algo_projections: Some(state.algo.clone()),
            views: Some(views),
            defaults_applied: true,
            ..Default::default()
        }
    }

    /// Give `opts` the handler that their DESCRIBE mode names, after a request changed
    /// the mode of [`query_options`](Self::query_options). A `query:NAME` mode gets the
    /// dataset's stored query of that name, which is looked up when a DESCRIBE first
    /// describes a resource. A handler in
    /// [`describe_handler`](QueryOptions::describe_handler) is kept and used instead.
    pub fn select_describe_handler(&self, opts: &mut QueryOptions) {
        opts.stored_describe = self.stored_describe(&opts.describe.mode);
    }

    /// The dataset's stored query for a `query:NAME` mode. Query options are sampled before
    /// the statement is parsed, so the catalog is read only when a DESCRIBE requests a
    /// resource.
    pub(crate) fn stored_describe(
        &self,
        mode: &crate::sparql::describe::DescribeMode,
    ) -> Option<crate::sparql::describe::StoredDescribe> {
        let crate::sparql::describe::DescribeMode::Query(mode) = mode else {
            return None;
        };
        Some(crate::sparql::describe::StoredDescribe::new(
            mode.clone(),
            self.inner.queries.clone(),
        ))
    }

    /// `opts` under the dataset's memory pool, unless they name a pool or a grant.
    fn with_pool<'o>(&self, opts: &'o QueryOptions) -> Cow<'o, QueryOptions> {
        match &self.inner.pool {
            Some(p) if opts.pool.is_none() && opts.grant.is_none() => {
                let mut o = opts.clone();
                o.pool = Some(p.clone());
                Cow::Owned(o)
            }
            _ => Cow::Borrowed(opts),
        }
    }

    /// `opts` with the dataset's query defaults in the fields it leaves unset. A field
    /// is unset when it has its `Default` value: `rdfs` is `None`, `default_graph_extra`
    /// is empty, or `describe` equals `DescribeOptions::default()`. Options whose
    /// `defaults_applied` is set, such as those of
    /// [`query_options`](Self::query_options), are returned as given. Updates take their
    /// options as given, because the defaults change only what queries read.
    pub fn with_query_defaults<'o>(&self, opts: &'o QueryOptions) -> Cow<'o, QueryOptions> {
        if opts.defaults_applied {
            return Cow::Borrowed(opts);
        }
        let defaults = self.query_options();
        let mut o = opts.clone();
        if o.rdfs.is_none() {
            o.rdfs = defaults.rdfs;
        }
        if o.default_graph_extra.is_empty() {
            o.default_graph_extra = defaults.default_graph_extra;
        }
        if o.describe == crate::sparql::describe::DescribeOptions::default() {
            o.describe = defaults.describe.clone();
        }
        if o.aggregate_errors.is_none() {
            o.aggregate_errors = defaults.aggregate_errors;
        }
        if o.pool.is_none() && o.grant.is_none() {
            o.pool = defaults.pool;
        }
        if o.algo_projections.is_none() {
            o.algo_projections = defaults.algo_projections;
        }
        if o.views.is_none() {
            o.views = defaults.views;
        }
        self.select_describe_handler(&mut o);
        o.defaults_applied = true;
        Cow::Owned(o)
    }

    /// Run a SELECT query and return its solutions as terms.
    pub fn select(&self, query: &str) -> Result<Solutions> {
        let r = self.query(query)?;
        if r.kind != QueryKind::Select {
            return Err(Error::invalid("not a SELECT query"));
        }
        Solutions::from_result(&r)
    }

    /// Run an ASK query.
    pub fn ask(&self, query: &str) -> Result<bool> {
        let r = self.query(query)?;
        if r.kind != QueryKind::Ask {
            return Err(Error::invalid("not an ASK query"));
        }
        Ok(r.boolean)
    }

    /// Run a CONSTRUCT or DESCRIBE query: the triples of the default graph.
    pub fn construct(&self, query: &str) -> Result<ConstructedGraph> {
        let r = self.query(query)?;
        if !matches!(r.kind, QueryKind::Construct | QueryKind::Describe) {
            return Err(Error::invalid("not a CONSTRUCT or DESCRIBE query"));
        }
        Ok(ConstructedGraph { result: r })
    }

    /// Run a CONSTRUCT or DESCRIBE query as quads: the default graph's triples, then the
    /// quads of a CONSTRUCT template's `GRAPH` blocks (Jena ARQ's quad templates).
    pub fn construct_quads(&self, query: &str) -> Result<ConstructedDataset> {
        let result = self.query(query)?;
        if !matches!(result.kind, QueryKind::Construct | QueryKind::Describe) {
            return Err(Error::invalid("not a CONSTRUCT or DESCRIBE query"));
        }
        Ok(ConstructedDataset { result })
    }

    /// Run a SPARQL Update request (all operations in one transaction).
    pub fn update(&self, update: &str) -> Result<UpdateStats> {
        self.update_with(update, &QueryOptions::default())
    }

    /// [`update`](Self::update) with options. An update takes its options as given,
    /// except that a call to a graph algorithm in its WHERE clause finds the dataset's
    /// named projections when `opts` has none.
    pub fn update_with(&self, update: &str, opts: &QueryOptions) -> Result<UpdateStats> {
        let mut o = self.with_pool(opts);
        if o.algo_projections.is_none() {
            o.to_mut().algo_projections = Some(self.inner.algo.clone());
        }
        crate::sparql::update::update(&self.inner.store, update, &o)
    }

    /// Apply an RDF Patch, in the text form or (`binary`) the RDF Thrift form, as one
    /// commit (see [`Store::apply_patch`]).
    pub fn apply_patch(
        &self,
        patch: impl std::io::Read,
        binary: bool,
    ) -> Result<crate::store::PatchOutcome> {
        self.inner.store.apply_patch(
            patch,
            &crate::store::PatchOptions {
                binary,
                ..Default::default()
            },
        )
    }

    // --------------------------------------------------------------- quads/graphs ------

    /// The default graph.
    pub fn default_graph(&self) -> GraphView<'_> {
        GraphView {
            ds: self,
            graph: GraphSel::Default,
        }
    }

    /// A named graph (it need not exist yet; inserting creates it).
    pub fn named_graph(&self, iri: &str) -> Result<GraphView<'_>> {
        let n = NamedNode::new(iri).map_err(|e| Error::invalid(e.to_string()))?;
        Ok(GraphView {
            ds: self,
            graph: GraphSel::Named(n),
        })
    }

    /// The union of all named graphs (Jena `getUnionGraph`, read-only).
    pub fn union_graph(&self) -> GraphView<'_> {
        GraphView {
            ds: self,
            graph: GraphSel::Union,
        }
    }

    /// Names of the non-empty named graphs.
    pub fn graph_names(&self) -> Result<Vec<NamedOrBlankNode>> {
        let snap = self.inner.store.snapshot();
        Ok(snap
            .graph_ids()?
            .into_iter()
            .filter_map(|g| match snap.term(g)? {
                Term::NamedNode(n) => Some(NamedOrBlankNode::NamedNode(n)),
                Term::BlankNode(b) => Some(NamedOrBlankNode::BlankNode(b)),
                _ => None,
            })
            .collect())
    }

    /// Quads matching a pattern (`None` = wildcard, Jena `Node.ANY`). `graph: None`
    /// matches every graph including the default graph.
    pub fn find(
        &self,
        graph: Option<GraphNameRef<'_>>,
        subject: Option<&NamedOrBlankNode>,
        predicate: Option<&NamedNode>,
        object: Option<&Term>,
    ) -> Result<Vec<Quad>> {
        let snap = self.inner.store.snapshot();
        let sel = match graph {
            None => GraphSel::Any,
            Some(GraphNameRef::DefaultGraph) => GraphSel::Default,
            Some(GraphNameRef::NamedNode(n)) => GraphSel::Named(n.into_owned()),
            Some(GraphNameRef::BlankNode(b)) => GraphSel::Blank(b.into_owned()),
        };
        find_quads(&snap, &sel, subject, predicate, object)
    }

    /// The quads of [`find`](Self::find), read from the current snapshot in batches of
    /// keys and decoded as the iterator advances, so a large match is never collected.
    /// Later commits are not seen.
    pub fn quads(
        &self,
        graph: Option<GraphNameRef<'_>>,
        subject: Option<&NamedOrBlankNode>,
        predicate: Option<&NamedNode>,
        object: Option<&Term>,
    ) -> QuadIter {
        let snap = self.inner.store.snapshot();
        let sel = match graph {
            None => GraphSel::Any,
            Some(GraphNameRef::DefaultGraph) => GraphSel::Default,
            Some(GraphNameRef::NamedNode(n)) => GraphSel::Named(n.into_owned()),
            Some(GraphNameRef::BlankNode(b)) => GraphSel::Blank(b.into_owned()),
        };
        let plan = scan_plan(&snap, &sel, subject, predicate, object, false);
        QuadIter::new(snap, plan)
    }

    /// [`quads`](Self::quads) over every graph, read from an index that orders the
    /// quads of one triple next to each other, so that a caller can group a triple's
    /// graphs without collecting the match.
    pub fn quads_by_triple(
        &self,
        subject: Option<&NamedOrBlankNode>,
        predicate: Option<&NamedNode>,
        object: Option<&Term>,
    ) -> QuadIter {
        let snap = self.inner.store.snapshot();
        let plan = scan_plan(&snap, &GraphSel::Any, subject, predicate, object, true);
        QuadIter::new(snap, plan)
    }

    pub fn contains(&self, quad: QuadRef<'_>) -> Result<bool> {
        crate::embed::contains_quad_in(&self.inner.store.snapshot(), quad)
    }

    /// Whether each quad is in the dataset, in the order given. Every answer is read
    /// from one snapshot, so the answers describe one state of the dataset, and a
    /// binding crosses into the engine once for the whole batch. The quads' ids are
    /// collected first, so that a batch reads each index block once
    /// ([`Snapshot::contains_all`]), which takes about 80 bytes for each quad.
    pub fn contains_all<'a>(
        &self,
        quads: impl IntoIterator<Item = QuadRef<'a>>,
    ) -> Result<Vec<bool>> {
        let snap = self.inner.store.snapshot();
        let ids: Vec<_> = quads.into_iter().map(|q| quad_ids(&snap, q)).collect();
        snap.contains_all(&ids)
    }

    /// Number of quads in the dataset.
    pub fn len(&self) -> u64 {
        self.inner.store.snapshot().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Insert a quad (auto-committed); returns true if it was new.
    pub fn insert(&self, quad: QuadRef<'_>) -> Result<bool> {
        self.transaction(|tx| tx.insert(quad))
    }

    /// Remove a quad (auto-committed); returns true if it was present.
    pub fn remove(&self, quad: QuadRef<'_>) -> Result<bool> {
        self.transaction(|tx| tx.remove(quad))
    }

    /// Insert many quads in one transaction (large batches use the bulk rebuild path).
    pub fn extend<'a>(&self, quads: impl IntoIterator<Item = QuadRef<'a>>) -> Result<u64> {
        self.transaction(|tx| {
            let mut n = 0;
            for q in quads {
                n += tx.insert(q)? as u64;
            }
            Ok(n)
        })
    }

    /// Run `f` in a write transaction: committed if `f` returns `Ok`, discarded otherwise
    /// (Jena `Txn.executeWrite`). Only one write transaction runs at a time.
    pub fn transaction<R>(&self, f: impl FnOnce(&mut Transaction<'_>) -> Result<R>) -> Result<R> {
        Ok(self.transaction_receipt(f)?.0)
    }

    /// [`transaction`](Self::transaction), also returning the commit receipt (whose
    /// `committed` is false when the transaction changed nothing).
    pub fn transaction_receipt<R>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R>,
    ) -> Result<(R, Receipt)> {
        self.transaction_receipt_with(Default::default(), f)
    }

    /// Run a transaction with cancellation, a deadline, writer admission and commit
    /// options. Controls apply while waiting for the writer and before publishing.
    pub fn transaction_receipt_with<R>(
        &self,
        opts: crate::guard::WriteOptions,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R>,
    ) -> Result<(R, Receipt)> {
        self.transaction_receipt_as(CommitKind::Transaction, opts, f)
    }

    /// [`transaction_receipt_with`](Self::transaction_receipt_with), recording the commit
    /// as `kind`, as a binding's load does when it inserts a small input itself.
    pub fn transaction_receipt_as<R>(
        &self,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<R>,
    ) -> Result<(R, Receipt)> {
        let mut tx = Transaction {
            txn: self.inner.store.pattern_writer(kind, opts)?,
            labels: HashMap::new(),
            ds: self,
        };
        let r = f(&mut tx)?;
        let receipt = tx.txn.commit()?;
        Ok((r, receipt))
    }

    // --------------------------------------------------------------------- admin ------

    pub fn prefixes(&self) -> BTreeMap<String, String> {
        self.inner.store.prefixes()
    }

    pub fn set_prefix(&self, prefix: &str, iri: &str) -> Result<()> {
        self.inner.store.add_prefixes(
            [(prefix.to_string(), iri.to_string())]
                .into_iter()
                .collect(),
        )
    }

    /// Serialize the dataset in a W3C syntax ([`RdfFormat`](crate::io::RdfFormat)) or one of Jena's
    /// ([`JenaFormat`](crate::jena_formats::JenaFormat)). Quad syntaxes (N-Quads, TriG,
    /// TriX, RDF Thrift, RDF Protobuf) write every graph, and triple syntaxes write the
    /// default graph only.
    pub fn dump(&self, w: impl Write, format: impl Into<crate::RdfSyntax>) -> Result<u64> {
        let format = match format.into() {
            RdfSyntax::Rdf(f) => f,
            RdfSyntax::Jena(j) => return self.dump_jena(w, j),
            RdfSyntax::OwlFunctional => {
                return Err(crate::Error::Unsupported(
                    "the OWL functional-style syntax is read, not written: the ontology handle writes axioms".into(),
                ));
            }
        };
        let snap = self.inner.store.snapshot().without_cache_fill();
        let quads_format = format.supports_datasets();
        let prefixes: Vec<(String, String)>;
        let fast_fmt = match format {
            oxrdfio::RdfFormat::NQuads => Some(crate::dump::DumpFormat::NQuads),
            oxrdfio::RdfFormat::NTriples => Some(crate::dump::DumpFormat::NTriples),
            oxrdfio::RdfFormat::Turtle => {
                prefixes = self.inner.store.prefixes().into_iter().collect();
                Some(crate::dump::DumpFormat::Turtle {
                    prefixes: &prefixes,
                })
            }
            oxrdfio::RdfFormat::TriG => {
                prefixes = self.inner.store.prefixes().into_iter().collect();
                Some(crate::dump::DumpFormat::TriG {
                    prefixes: &prefixes,
                })
            }
            _ => None,
        };
        if let Some(dfmt) = fast_fmt {
            return crate::dump::dump_snapshot_format(
                &snap,
                w,
                crate::dump::DumpOptions {
                    format: dfmt,
                    graph: if quads_format {
                        None
                    } else {
                        Some(Id::DEFAULT_GRAPH)
                    },
                    parallel: true,
                },
                &crate::task::Control::none(),
            );
        }
        let ser = crate::io::with_prefixes(
            oxrdfio::RdfSerializer::from_format(format),
            self.inner.store.prefixes(),
        );
        let mut out = ser.for_writer(w);
        let mut n = 0;
        snap.for_each_quad(|q| {
            if !quads_format && q[3] != Id::DEFAULT_GRAPH {
                return Ok(());
            }
            if let Some(quad) = snap.quad_to_terms(q) {
                if quads_format {
                    out.serialize_quad(&quad)?;
                } else {
                    out.serialize_triple(TripleRef::new(
                        &quad.subject,
                        &quad.predicate,
                        &quad.object,
                    ))?;
                }
                n += 1;
            }
            Ok(())
        })?;
        out.finish()?;
        Ok(n)
    }

    fn dump_jena(&self, w: impl Write, format: crate::jena_formats::JenaFormat) -> Result<u64> {
        let snap = self.inner.store.snapshot().without_cache_fill();
        let quads_format = format.quads();
        if let Some(dfmt) = match format {
            crate::jena_formats::JenaFormat::Thrift => {
                Some(crate::dump::DumpFormat::Thrift { quads: true })
            }
            crate::jena_formats::JenaFormat::Protobuf => {
                Some(crate::dump::DumpFormat::Protobuf { quads: true })
            }
            _ => None,
        } {
            return crate::dump::dump_snapshot_format(
                &snap,
                w,
                crate::dump::DumpOptions {
                    format: dfmt,
                    graph: None,
                    parallel: true,
                },
                &crate::task::Control::none(),
            );
        }
        let mut out = crate::jena_formats::RdfWriter::new(format, w);
        let mut n = 0;
        snap.for_each_quad(|q| {
            if !quads_format && q[3] != Id::DEFAULT_GRAPH {
                return Ok(());
            }
            if let Some(quad) = snap.quad_to_terms(q) {
                if quads_format {
                    out.quad(&quad)?;
                } else {
                    out.triple(&oxrdf::Triple::new(
                        quad.subject,
                        quad.predicate,
                        quad.object,
                    ))?;
                }
                n += 1;
            }
            Ok(())
        })?;
        out.finish()?;
        Ok(n)
    }

    /// Remove one prefix; whether it was defined.
    pub fn remove_prefix(&self, prefix: &str) -> Result<bool> {
        self.inner.store.remove_prefix(prefix)
    }

    /// Replace the content of `target` (a graph, the default graph, or every graph) with
    /// the quads of `sources`, in one commit. The sources are parsed before anything is
    /// cleared.
    pub fn replace(
        &self,
        target: crate::store::ReplaceTarget,
        sources: &[Source],
    ) -> Result<Receipt> {
        Ok(self
            .inner
            .store
            .replace_as(target, sources, CommitKind::GspPut)?
            .1)
    }

    /// Remove every quad of every graph; the quads removed.
    pub fn clear(&self) -> Result<u64> {
        Ok(self.update("CLEAR SILENT ALL")?.deleted)
    }

    /// Serialize one graph's triples (the default graph for
    /// [`GraphNameRef::DefaultGraph`]) in a triple format; the triples written.
    pub fn dump_graph(
        &self,
        graph: GraphNameRef<'_>,
        w: impl Write,
        format: impl Into<RdfSyntax>,
    ) -> Result<u64> {
        let format = match format.into() {
            RdfSyntax::Rdf(f) => f,
            RdfSyntax::Jena(j) => return self.dump_graph_jena(graph, w, j),
            RdfSyntax::OwlFunctional => {
                return Err(crate::Error::Unsupported(
                    "the OWL functional-style syntax is read, not written: the ontology handle writes axioms".into(),
                ));
            }
        };
        let snap = self.inner.store.snapshot().without_cache_fill();
        let graph_id = match graph {
            GraphNameRef::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            GraphNameRef::NamedNode(n) => snap.lookup_iri(n.as_str()),
            GraphNameRef::BlankNode(b) => crate::store::parse_bnode_label(b.as_str()),
        };
        let prefixes: Vec<(String, String)>;
        let fast_fmt = match format {
            oxrdfio::RdfFormat::NTriples => Some(crate::dump::DumpFormat::NTriples),
            oxrdfio::RdfFormat::Turtle => {
                prefixes = self.inner.store.prefixes().into_iter().collect();
                Some(crate::dump::DumpFormat::Turtle {
                    prefixes: &prefixes,
                })
            }
            _ => None,
        };
        if let Some(dfmt) = fast_fmt {
            if let Some(gid) = graph_id {
                return crate::dump::dump_snapshot_format(
                    &snap,
                    w,
                    crate::dump::DumpOptions {
                        format: dfmt,
                        graph: Some(gid),
                        parallel: true,
                    },
                    &crate::task::Control::none(),
                );
            } else {
                // Graph does not exist: write prelude (for Turtle) and return 0.
                return crate::dump::dump_snapshot_graphs(
                    &snap,
                    &[],
                    w,
                    dfmt,
                    false,
                    &crate::task::Control::none(),
                );
            }
        }
        let ser = crate::io::with_prefixes(
            oxrdfio::RdfSerializer::from_format(format),
            self.inner.store.prefixes(),
        );
        let mut out = ser.for_writer(w);
        let mut n = 0;
        for q in self.quads(Some(graph), None, None, None) {
            let q = q?;
            out.serialize_triple(TripleRef::new(&q.subject, &q.predicate, &q.object))?;
            n += 1;
        }
        out.finish()?;
        Ok(n)
    }

    fn dump_graph_jena(
        &self,
        graph: GraphNameRef<'_>,
        w: impl Write,
        format: crate::jena_formats::JenaFormat,
    ) -> Result<u64> {
        let snap = self.inner.store.snapshot().without_cache_fill();
        let graph_id = match graph {
            GraphNameRef::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            GraphNameRef::NamedNode(n) => snap.lookup_iri(n.as_str()),
            GraphNameRef::BlankNode(b) => crate::store::parse_bnode_label(b.as_str()),
        };
        if let Some(dfmt) = match format {
            crate::jena_formats::JenaFormat::Thrift => {
                Some(crate::dump::DumpFormat::Thrift { quads: false })
            }
            crate::jena_formats::JenaFormat::Protobuf => {
                Some(crate::dump::DumpFormat::Protobuf { quads: false })
            }
            _ => None,
        } {
            return match graph_id {
                Some(gid) => crate::dump::dump_snapshot_format(
                    &snap,
                    w,
                    crate::dump::DumpOptions {
                        format: dfmt,
                        graph: Some(gid),
                        parallel: true,
                    },
                    &crate::task::Control::none(),
                ),
                None => Ok(0),
            };
        }
        let mut out = crate::jena_formats::RdfWriter::new(format, w);
        let mut n = 0;
        for q in self.quads(Some(graph), None, None, None) {
            let q = q?;
            out.triple(&oxrdf::Triple::new(q.subject, q.predicate, q.object))?;
            n += 1;
        }
        out.finish()?;
        Ok(n)
    }

    /// The plan of a query without running it, as text and as the plan's summary. The
    /// dataset's query defaults fill the fields `opts` leaves unset, as in
    /// [`query_with`](Self::query_with).
    pub fn explain(
        &self,
        query: &str,
        opts: &QueryOptions,
    ) -> Result<(String, crate::sparql::PlanInfo)> {
        crate::sparql::explain(self.snapshot(), query, &self.with_query_defaults(opts))
    }

    /// Drop the cached query results.
    pub fn clear_cache(&self) {
        self.inner.store.result_cache().clear();
    }

    /// Start automatic compaction for this dataset. Keep the returned guard
    /// for as long as the worker should run. Dropping it cancels and joins the
    /// worker and releases its dataset handle.
    pub fn auto_compact(
        &self,
        options: crate::store::AutoCompactionOptions,
    ) -> Result<crate::store::CompactionScheduler> {
        crate::store::CompactionScheduler::start(self.clone(), options)
    }

    /// Merge updates into a freshly built index generation (TDB2 compaction).
    pub fn compact(&self) -> Result<()> {
        self.inner.store.compact()
    }

    /// [`compact`](Self::compact) with options, cancelled by `ctl` (the generation is
    /// then unchanged). Progress reaches 1.0 only after a successful switch.
    pub fn compact_with(
        &self,
        opts: &crate::store::CompactOptions,
        ctl: &crate::task::Control,
    ) -> Result<crate::store::CompactReport> {
        self.inner.store.compact_controlled(opts, ctl)
    }

    /// Write a compressed N-Quads backup into `dir` (zstd, or gzip in builds without zstd);
    /// returns the file path.
    pub fn backup(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let name = self
            .inner
            .store
            .root()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "dataset".into());
        self.inner.store.backup(dir.as_ref(), &name)
    }
}

// -------------------------------------------------------------------------- graphs ----

#[derive(Clone, Debug)]
pub(crate) enum GraphSel {
    Default,
    Named(NamedNode),
    Blank(oxrdf::BlankNode),
    /// union of the named graphs (triples deduplicated)
    Union,
    /// every graph including the default graph
    Any,
}

/// One graph of a [`Dataset`] (Jena `Graph`): triple-level find / insert / remove.
pub struct GraphView<'a> {
    ds: &'a Dataset,
    graph: GraphSel,
}

impl GraphView<'_> {
    fn graph_name(&self) -> Result<GraphName> {
        match &self.graph {
            GraphSel::Default => Ok(GraphName::DefaultGraph),
            GraphSel::Named(n) => Ok(GraphName::NamedNode(n.clone())),
            GraphSel::Blank(b) => Ok(GraphName::BlankNode(b.clone())),
            GraphSel::Union | GraphSel::Any => Err(Error::invalid("the union graph is read-only")),
        }
    }

    /// Triples matching a pattern (`None` = wildcard).
    pub fn find(
        &self,
        subject: Option<&NamedOrBlankNode>,
        predicate: Option<&NamedNode>,
        object: Option<&Term>,
    ) -> Result<Vec<Triple>> {
        let snap = self.ds.inner.store.snapshot();
        let quads = find_quads(&snap, &self.graph, subject, predicate, object)?;
        let mut seen = FxHashSet::default();
        Ok(quads
            .into_iter()
            .map(|q| Triple::new(q.subject, q.predicate, q.object))
            .filter(|t| seen.insert(t.clone()))
            .collect())
    }

    /// All triples of the graph.
    pub fn triples(&self) -> Result<Vec<Triple>> {
        self.find(None, None, None)
    }

    pub fn contains(&self, t: &Triple) -> Result<bool> {
        Ok(!self
            .find(Some(&t.subject), Some(&t.predicate), Some(&t.object))?
            .is_empty())
    }

    pub fn len(&self) -> Result<u64> {
        let snap = self.ds.inner.store.snapshot();
        match &self.graph {
            GraphSel::Default => snap.count(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]),
            GraphSel::Named(n) => match snap.lookup_iri(n.as_str()) {
                Some(g) => snap.count(Perm::Gspo, &[g.0]),
                None => Ok(0),
            },
            _ => Ok(self.triples()?.len() as u64),
        }
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    pub fn insert(&self, t: &Triple) -> Result<bool> {
        let g = self.graph_name()?;
        self.ds.insert(t.as_ref().in_graph(g.as_ref()))
    }

    pub fn remove(&self, t: &Triple) -> Result<bool> {
        let g = self.graph_name()?;
        self.ds.remove(t.as_ref().in_graph(g.as_ref()))
    }

    /// Remove every triple of the graph. The union graph is read-only, so it is refused.
    pub fn clear(&self) -> Result<u64> {
        let target = match &self.graph {
            GraphSel::Default => "DEFAULT".to_string(),
            GraphSel::Named(n) => format!("GRAPH <{}>", n.as_str()),
            GraphSel::Union | GraphSel::Any => return self.graph_name().map(|_| 0),
            GraphSel::Blank(_) => return Err(Error::unsupported("clearing a blank-node graph")),
        };
        Ok(self.ds.update(&format!("CLEAR SILENT {target}"))?.deleted)
    }
}

// --------------------------------------------------------------------- transactions ----

/// A write transaction over terms (Jena `Txn` + `DatasetGraph.add/delete`).
/// Blank node labels in inserted data are scoped to the transaction.
pub struct Transaction<'s> {
    pub(crate) txn: WriteTxn<'s>,
    pub(crate) labels: HashMap<String, Id>,
    /// the dataset, for its query defaults
    pub(crate) ds: &'s Dataset,
}

impl Transaction<'_> {
    pub fn insert(&mut self, quad: QuadRef<'_>) -> Result<bool> {
        let s = self.intern_ref(quad.subject.into())?;
        let p = self.intern_ref(quad.predicate.into())?;
        let o = self.intern_ref(quad.object)?;
        let g = match quad.graph_name {
            GraphNameRef::DefaultGraph => Id::DEFAULT_GRAPH,
            GraphNameRef::NamedNode(n) => self.intern_ref(n.into())?,
            GraphNameRef::BlankNode(b) => self.intern_ref(b.into())?,
        };
        self.txn.insert([s, p, o, g])
    }

    fn intern_ref(&mut self, term: oxrdf::TermRef<'_>) -> Result<Id> {
        use oxrdf::TermRef;
        match term {
            TermRef::BlankNode(b) => {
                if let Some(id) = self.labels.get(b.as_str()) {
                    return Ok(*id);
                }
                let id = self.txn.new_bnode();
                self.labels.insert(b.as_str().to_owned(), id);
                return Ok(id);
            }
            TermRef::Triple(_) => {
                return self.txn.intern_scoped(&term.into_owned(), &mut self.labels);
            }
            TermRef::Literal(l) => {
                if let Some(id) = crate::id::inline_literal(l.value(), l.datatype().as_str()) {
                    return Ok(id);
                }
                if crate::sparql::cdt::is_cdt(l.datatype().as_str()) && l.value().contains("_:") {
                    return self.txn.intern_scoped(&term.into_owned(), &mut self.labels);
                }
            }
            TermRef::NamedNode(_) => {}
        }
        let mut key = Vec::with_capacity(crate::id::term_key_len(term).unwrap_or_default());
        crate::id::write_term_ref_key(term, &mut key);
        self.txn.intern_key(&key)
    }

    pub fn insert_triple(&mut self, t: &Triple) -> Result<bool> {
        self.insert(t.as_ref().in_graph(GraphNameRef::DefaultGraph))
    }

    /// Stage prefixes to be persisted jointly with this transaction's commit.
    pub(crate) fn stage_prefixes(&mut self, prefixes: BTreeMap<String, String>) {
        self.txn.stage_prefixes(prefixes);
    }

    /// Remove a quad; blank nodes are matched by the labels this store hands out
    /// (`find` results) or by labels inserted earlier in this transaction.
    pub fn remove(&mut self, quad: QuadRef<'_>) -> Result<bool> {
        let s = self.removal_id(quad.subject.into());
        let p = self.removal_id(quad.predicate.into());
        let o = self.removal_id(quad.object);
        let g = match quad.graph_name {
            GraphNameRef::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            GraphNameRef::NamedNode(n) => self.removal_id(n.into()),
            GraphNameRef::BlankNode(b) => self.removal_id(b.into()),
        };
        match (s, p, o, g) {
            (Some(s), Some(p), Some(o), Some(g)) => self.txn.delete([s, p, o, g]),
            _ => Ok(false),
        }
    }

    pub fn remove_triple(&mut self, t: &Triple) -> Result<bool> {
        self.remove(t.as_ref().in_graph(GraphNameRef::DefaultGraph))
    }

    /// Pattern match that sees this transaction's own changes.
    pub fn find(
        &self,
        graph: Option<GraphNameRef<'_>>,
        subject: Option<&NamedOrBlankNode>,
        predicate: Option<&NamedNode>,
        object: Option<&Term>,
    ) -> Result<Vec<Quad>> {
        let sel = match graph {
            None => GraphSel::Any,
            Some(GraphNameRef::DefaultGraph) => GraphSel::Default,
            Some(GraphNameRef::NamedNode(n)) => GraphSel::Named(n.into_owned()),
            Some(GraphNameRef::BlankNode(b)) => GraphSel::Blank(b.into_owned()),
        };
        find_quads(&self.txn.view(), &sel, subject, predicate, object)
    }

    /// [`insert`](Self::insert), except that a blank node whose label names a stored
    /// node (`b…`, as [`find`](Self::find) and the dataset's reads hand it out) is that
    /// node rather than a new one. Other labels are scoped to the transaction as in
    /// `insert`, and a `b…` label that names no stored node is such a label. The labels
    /// inside a composite literal (`cdt:List`, `cdt:Map`) are linked the same way.
    pub fn insert_linked(&mut self, quad: QuadRef<'_>) -> Result<bool> {
        self.link_term(quad.subject.into());
        self.link_term(quad.object);
        if let GraphNameRef::BlankNode(b) = quad.graph_name {
            self.link_term(b.into());
        }
        self.insert(quad)
    }

    /// Link the blank node labels of one term as [`insert_linked`](Self::insert_linked)
    /// links those of a quad: a `b…` label that names a stored node and that this
    /// transaction has not used yet names that node from now on. The labels of a blank
    /// node, of a triple term and of a composite literal are linked. A caller that
    /// interns a quad's terms one at a time with [`intern_term`](Self::intern_term)
    /// links every term of the quad first, as `insert_linked` does.
    pub fn link_term(&mut self, t: oxrdf::TermRef<'_>) {
        let mut link = |b: &str| {
            if self.labels.contains_key(b) {
                return;
            }
            if let Some(id) = crate::store::parse_bnode_label(b)
                && self.txn.bnode_allocated(id)
            {
                self.labels.insert(b.to_string(), id);
            }
        };
        each_blank_node(t, &mut |b| link(b.as_str()));
        if let oxrdf::TermRef::Literal(l) = t
            && crate::sparql::cdt::is_cdt(l.datatype().as_str())
        {
            crate::sparql::cdt::relabel_literal(&l.into_owned(), &mut |b| {
                link(b);
                b.to_string()
            });
        }
    }

    /// The id that [`remove`](Self::remove) gives a term of a quad, or `None` when the
    /// store has no such term, so that no quad with it can be removed. A blank node is
    /// the node that this transaction's inserts made or linked for its label, or the
    /// stored node its label names. Unlike [`intern_term`](Self::intern_term), nothing
    /// is added to the vocabulary.
    pub fn removal_id(&self, t: oxrdf::TermRef<'_>) -> Option<Id> {
        match t {
            oxrdf::TermRef::BlankNode(b) => self
                .labels
                .get(b.as_str())
                .copied()
                .or_else(|| crate::store::parse_bnode_label(b.as_str())),
            oxrdf::TermRef::NamedNode(n) => self.txn.lookup_key(&crate::id::iri_key(n.as_str())),
            t => {
                if let oxrdf::TermRef::Literal(l) = t
                    && let Some(id) = crate::id::inline_literal(l.value(), l.datatype().as_str())
                {
                    return Some(id);
                }
                let mut key = Vec::with_capacity(crate::id::term_key_len(t).unwrap_or_default());
                crate::id::write_term_ref_key(t, &mut key);
                self.txn.lookup_key(&key)
            }
        }
    }

    /// Remove the quad of ids (subject, predicate, object, graph) that
    /// [`removal_id`](Self::removal_id) or [`intern_term`](Self::intern_term) gave, or
    /// [`Id::DEFAULT_GRAPH`]; true if it was present.
    pub fn remove_ids(&mut self, q: [Id; 4]) -> Result<bool> {
        self.txn.delete(q)
    }

    /// The stored blank node that `label` names in this transaction: the node an
    /// earlier insert made or linked for the label, or `None` when no insert has used
    /// it. Its label is the one later reads and writes use for the node.
    pub fn blank_node(&self, label: &str) -> Option<oxrdf::BlankNode> {
        self.labels
            .get(label)
            .map(|id| crate::store::bnode_for(*id))
    }

    /// Run a SPARQL query that sees this transaction's changes, with the dataset's query
    /// defaults in the fields `opts` leaves unset, as in [`Dataset::query_with`]. The
    /// full-text index covers committed data only, so a `text:query` call returns
    /// [`Error::Unsupported`](crate::Error::Unsupported) once the transaction has
    /// changed data.
    pub fn query_with(&self, query: &str, opts: &QueryOptions) -> Result<QueryResult> {
        crate::sparql::query(
            Arc::new(self.txn.view()),
            query,
            &self.ds.with_query_defaults(opts),
        )
    }

    /// Run a SPARQL Update request in this transaction. Its operations see the
    /// transaction's changes, and they commit or roll back with it. A `text:query` call
    /// fails once the transaction has changed data, as in [`Transaction::query_with`].
    pub fn update_with(&mut self, update: &str, opts: &QueryOptions) -> Result<UpdateStats> {
        let mut o = self.ds.with_pool(opts);
        if o.algo_projections.is_none() {
            o.to_mut().algo_projections = Some(self.ds.inner.algo.clone());
        }
        crate::sparql::update::update_in(&mut self.txn, update, &o)
    }
}

/// Call `f` on each blank node of a term, inside triple terms too.
fn each_blank_node<'a>(t: oxrdf::TermRef<'a>, f: &mut impl FnMut(oxrdf::BlankNodeRef<'a>)) {
    match t {
        oxrdf::TermRef::BlankNode(b) => f(b),
        oxrdf::TermRef::Triple(tr) => {
            if let oxrdf::NamedOrBlankNode::BlankNode(b) = &tr.subject {
                f(b.as_ref());
            }
            each_blank_node(tr.object.as_ref(), f);
        }
        _ => {}
    }
}

/// The default graph of a CONSTRUCT or DESCRIBE, retaining its original query
/// context and physical admission. Clones share the same immutable payload.
#[derive(Clone)]
pub struct ConstructedGraph {
    result: QueryResult,
}
impl ConstructedGraph {
    pub fn len(&self) -> usize {
        self.result.triples().len()
    }
    pub fn is_empty(&self) -> bool {
        self.result.triples().is_empty()
    }
    pub fn triples(&self) -> &[Triple] {
        self.result.triples()
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Triple> {
        self.triples().iter()
    }
    pub fn contains(&self, triple: &Triple) -> bool {
        self.triples().contains(triple)
    }
}
impl std::ops::Index<usize> for ConstructedGraph {
    type Output = Triple;
    fn index(&self, index: usize) -> &Triple {
        &self.triples()[index]
    }
}
impl<'a> IntoIterator for &'a ConstructedGraph {
    type Item = &'a Triple;
    type IntoIter = std::slice::Iter<'a, Triple>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl std::fmt::Debug for ConstructedGraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// CONSTRUCT's default and named graphs backed by the actual query result.
/// Iteration borrows terms and adds default graph names without allocating copies.
#[derive(Clone)]
pub struct ConstructedDataset {
    result: QueryResult,
}
impl ConstructedDataset {
    pub fn len(&self) -> usize {
        self.result.triples().len() + self.result.quads().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn iter(&self) -> ConstructedQuadIter<'_> {
        ConstructedQuadIter {
            graph: self,
            front: 0,
            end: self.len(),
        }
    }
    pub fn get(&self, index: usize) -> Option<oxrdf::QuadRef<'_>> {
        if index < self.result.triples().len() {
            Some(
                self.result.triples()[index]
                    .as_ref()
                    .in_graph(oxrdf::GraphNameRef::DefaultGraph),
            )
        } else {
            self.result
                .quads()
                .get(index - self.result.triples().len())
                .map(oxrdf::Quad::as_ref)
        }
    }
}
/// An allocation-free borrowed iterator that cannot outlive the graph owner.
pub struct ConstructedQuadIter<'a> {
    graph: &'a ConstructedDataset,
    front: usize,
    end: usize,
}
impl<'a> Iterator for ConstructedQuadIter<'a> {
    type Item = oxrdf::QuadRef<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.front == self.end {
            return None;
        }
        let index = self.front;
        self.front += 1;
        self.graph.get(index)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.front;
        (n, Some(n))
    }
}
impl DoubleEndedIterator for ConstructedQuadIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front == self.end {
            return None;
        }
        self.end -= 1;
        self.graph.get(self.end)
    }
}
impl ExactSizeIterator for ConstructedQuadIter<'_> {}
impl std::iter::FusedIterator for ConstructedQuadIter<'_> {}
impl<'a> IntoIterator for &'a ConstructedDataset {
    type Item = oxrdf::QuadRef<'a>;
    type IntoIter = ConstructedQuadIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl std::fmt::Debug for ConstructedDataset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

// ------------------------------------------------------------------------ solutions ----

/// SELECT solutions with one immutable decoded backing. Retaining a solution
/// deliberately also retains the original result's names, IDs and plan; shallow
/// clones never copy its payload or grant additional receiving credit.
#[derive(Clone)]
pub struct Solutions {
    result: QueryResult,
    rows: crate::sparql::output::OwnedRows,
}

/// One solution retaining its actual immutable row and original variable owner.
#[derive(Clone)]
pub struct Solution {
    result: QueryResult,
    values: crate::sparql::output::OwnedRow,
}

impl Solutions {
    pub(crate) fn from_result(result: &QueryResult) -> Result<Self> {
        let rows = result.rows()?;
        Ok(Self {
            result: result.clone(),
            rows,
        })
    }
    pub fn variables(&self) -> &[String] {
        self.result.variables()
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn iter(&self) -> SolutionsIter<'_> {
        SolutionsIter {
            source: SolutionsSource::Borrowed(self),
            remaining: 0..self.len(),
        }
    }
}

#[derive(Clone)]
enum SolutionsSource<'a> {
    Borrowed(&'a Solutions),
    Owned(Solutions),
}

/// Lazy exact-size iteration over shallow credited solution handles. No adapter
/// vector or detached term storage is allocated by either iterator form.
#[derive(Clone)]
pub struct SolutionsIter<'a> {
    source: SolutionsSource<'a>,
    remaining: std::ops::Range<usize>,
}
impl SolutionsIter<'_> {
    fn solution(&self, row: usize) -> Solution {
        let source = match &self.source {
            SolutionsSource::Borrowed(source) => source,
            SolutionsSource::Owned(source) => source,
        };
        Solution {
            result: source.result.clone(),
            values: source
                .rows
                .row_handle(row)
                .expect("iterator's immutable row range"),
        }
    }
}
impl Iterator for SolutionsIter<'_> {
    type Item = Solution;
    fn next(&mut self) -> Option<Self::Item> {
        self.remaining.next().map(|row| self.solution(row))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}
impl DoubleEndedIterator for SolutionsIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.remaining.next_back().map(|row| self.solution(row))
    }
}
impl ExactSizeIterator for SolutionsIter<'_> {}
impl std::iter::FusedIterator for SolutionsIter<'_> {}

impl IntoIterator for Solutions {
    type Item = Solution;
    type IntoIter = SolutionsIter<'static>;
    fn into_iter(self) -> Self::IntoIter {
        let len = self.len();
        SolutionsIter {
            source: SolutionsSource::Owned(self),
            remaining: 0..len,
        }
    }
}
impl<'a> IntoIterator for &'a Solutions {
    type Item = Solution;
    type IntoIter = SolutionsIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Solution {
    pub fn variables(&self) -> &[String] {
        self.result.variables()
    }
    /// Value of a variable (with or without the leading `?`).
    pub fn get(&self, var: &str) -> Option<&Term> {
        let var = var.trim_start_matches(['?', '$']);
        let i = self.variables().iter().position(|name| name == var)?;
        self.values.values()[i].as_ref()
    }
    /// `(variable, term)` pairs borrowing the retained immutable row.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Term)> {
        self.variables()
            .iter()
            .zip(self.values.values())
            .filter_map(|(name, term)| term.as_ref().map(|term| (name.as_str(), term)))
    }
    pub fn values(&self) -> &[Option<Term>] {
        self.values.values()
    }
}
impl std::fmt::Debug for Solutions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Solutions")
            .field("vars", &self.variables())
            .field("rows", &self.rows)
            .finish()
    }
}
impl std::fmt::Debug for Solution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Solution")
            .field("vars", &self.variables())
            .field("values", &self.values)
            .finish()
    }
}

// ---------------------------------------------------------------------- matching ----

// The ids of a pattern's terms come through `crate::lookup`, which remembers what the base
// vocabulary answered for the terms a thread asked for last.

fn subject_id(snap: &Snapshot, s: &NamedOrBlankNode) -> Option<Id> {
    match s {
        NamedOrBlankNode::NamedNode(n) => lookup::iri_id(snap, n.as_str()),
        NamedOrBlankNode::BlankNode(b) => crate::store::parse_bnode_label(b.as_str()),
    }
}

pub(crate) fn quad_ids(snap: &Snapshot, q: QuadRef<'_>) -> Option<[Id; 4]> {
    Some([
        match q.subject {
            NamedOrBlankNodeRef::NamedNode(n) => lookup::iri_id(snap, n.as_str())?,
            NamedOrBlankNodeRef::BlankNode(b) => crate::store::parse_bnode_label(b.as_str())?,
        },
        lookup::iri_id(snap, q.predicate.as_str())?,
        lookup::term_id(snap, q.object)?,
        match q.graph_name {
            GraphNameRef::DefaultGraph => Id::DEFAULT_GRAPH,
            GraphNameRef::NamedNode(n) => lookup::iri_id(snap, n.as_str())?,
            GraphNameRef::BlankNode(b) => crate::store::parse_bnode_label(b.as_str())?,
        },
    ])
}

/// How to read the quads of a pattern: the permutation with the longest bound prefix,
/// the prefix, the bound components to check past it, and whether only named graphs
/// count (the union graph, whose triples are deduplicated).
pub(crate) struct ScanPlan {
    pub(crate) perm: Perm,
    pub(crate) prefix: Vec<u64>,
    pub(crate) bound: [Option<u64>; 4],
    pub(crate) named_only: bool,
}

impl ScanPlan {
    /// Whether a quad of the scan matches the components past the prefix.
    pub(crate) fn matches(&self, q: &[Id; 4]) -> bool {
        !(0..4).any(|c| self.bound[c].is_some_and(|b| b != q[c].0))
            && !(self.named_only && q[3] == Id::DEFAULT_GRAPH)
    }
}

/// The scan of a pattern, or `None` when a bound term is not in the store (no match).
/// With `graph_last`, the scan reads a permutation that ends with the graph, so the
/// quads of one triple are adjacent.
pub(crate) fn scan_plan(
    snap: &Snapshot,
    graph: &GraphSel,
    subject: Option<&NamedOrBlankNode>,
    predicate: Option<&NamedNode>,
    object: Option<&Term>,
    graph_last: bool,
) -> Option<ScanPlan> {
    let mut bound: [Option<u64>; 4] = [None; 4];
    if let Some(s) = subject {
        bound[S] = Some(subject_id(snap, s)?.0);
    }
    if let Some(p) = predicate {
        bound[P] = Some(lookup::iri_id(snap, p.as_str())?.0);
    }
    if let Some(o) = object {
        bound[O] = Some(lookup::term_id(snap, o.as_ref())?.0);
    }
    let default_is_union = snap.union_default_graph;
    let (graph_eq, named_only) = match graph {
        GraphSel::Default if default_is_union => (None, true),
        GraphSel::Default => (Some(Id::DEFAULT_GRAPH.0), false),
        GraphSel::Named(n) => (Some(lookup::iri_id(snap, n.as_str())?.0), false),
        GraphSel::Blank(b) => (Some(crate::store::parse_bnode_label(b.as_str())?.0), false),
        GraphSel::Union => (None, true),
        GraphSel::Any => (None, false),
    };
    bound[G] = graph_eq;
    Some(plan_ids(bound, named_only, graph_last))
}

/// The scan of a pattern whose bound terms are ids already, in the order subject,
/// predicate, object and graph.
pub(crate) fn plan_ids(bound: [Option<u64>; 4], named_only: bool, graph_last: bool) -> ScanPlan {
    // permutation with the longest prefix of bound components
    let (perm, plen) = Perm::ALL
        .iter()
        .filter(|&&p| !(graph_last && p.order()[3] != G))
        .map(|&p| {
            (
                p,
                p.order()
                    .iter()
                    .take_while(|c| bound[**c].is_some())
                    .count(),
            )
        })
        .max_by_key(|&(_, n)| n)
        .unwrap();
    let order = perm.order();
    let prefix: Vec<u64> = order[..plen].iter().map(|c| bound[*c].unwrap()).collect();
    ScanPlan {
        perm,
        prefix,
        bound,
        named_only,
    }
}

// Graph-last permutations place all named occurrences together, including
// across refill boundaries. Preserve graph-first iteration order on ties.
pub(crate) enum UnionSeen {
    Adjacent(Option<[Id; 3]>),
    Unordered(FxHashSet<[Id; 3]>),
}
impl UnionSeen {
    fn new(plan: Option<&ScanPlan>) -> Self {
        if plan.is_some_and(|p| p.named_only && p.perm.order()[3] != G) {
            Self::Unordered(Default::default())
        } else {
            Self::Adjacent(None)
        }
    }

    pub(crate) fn insert(&mut self, triple: [Id; 3]) -> bool {
        match self {
            Self::Adjacent(last) => last.replace(triple) != Some(triple),
            Self::Unordered(set) => set.insert(triple),
        }
    }
}

/// Index-backed pattern matching: picks the permutation with the longest bound prefix.
fn find_quads(
    snap: &Snapshot,
    graph: &GraphSel,
    subject: Option<&NamedOrBlankNode>,
    predicate: Option<&NamedNode>,
    object: Option<&Term>,
) -> Result<Vec<Quad>> {
    let Some(plan) = scan_plan(snap, graph, subject, predicate, object, false) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut seen = UnionSeen::new(Some(&plan));
    for k in snap.scan_keys(plan.perm, &plan.prefix)? {
        let q = plan.perm.to_quad(&k);
        if !plan.matches(&q) {
            continue;
        }
        if plan.named_only && !seen.insert([q[0], q[1], q[2]]) {
            continue;
        }
        if let Some(quad) = snap.quad_to_terms(&q) {
            out.push(quad);
        }
    }
    Ok(out)
}

/// Keys read per batch by [`QuadIter`].
const QUAD_BATCH: usize = 4096;

#[cfg(feature = "inline-scans")]
type ScanKeys = smallvec::SmallVec<[Key; 16]>;
#[cfg(not(feature = "inline-scans"))]
type ScanKeys = Vec<Key>;

/// The quads of a pattern on one snapshot, from [`Dataset::quads`]. It reads up to 4096
/// keys at a time and decodes each quad when it is returned. An error ends the
/// iteration after it is returned.
pub struct QuadIter {
    _reader: Option<Arc<()>>,
    snap: Arc<Snapshot>,
    pub(crate) plan: Option<ScanPlan>,
    /// where the next batch starts; `None` once the scan is done
    next: Option<Key>,
    hi: Key,
    pub(crate) batch: <ScanKeys as IntoIterator>::IntoIter,
    /// triples already returned (union graph only)
    pub(crate) seen: UnionSeen,
    pub(crate) exclude_default: bool,
    /// The IRIs at the pattern's bound positions that the caller gave. Every quad has
    /// them, so they are copied instead of read from the vocabulary again.
    known: [Option<NamedNode>; 4],
}

impl QuadIter {
    pub(crate) fn new(snap: Arc<Snapshot>, plan: Option<ScanPlan>) -> QuadIter {
        let pad = |v: u64| -> Key {
            let mut k = [v; 4];
            if let Some(p) = &plan {
                k[..p.prefix.len()].copy_from_slice(&p.prefix);
            }
            k
        };
        QuadIter {
            _reader: snap.reader_lease(),
            next: plan.as_ref().map(|_| pad(0)),
            hi: pad(u64::MAX),
            snap,
            seen: UnionSeen::new(plan.as_ref()),
            exclude_default: false,
            plan,
            batch: ScanKeys::new().into_iter(),
            known: [None, None, None, None],
        }
    }

    /// Give the IRIs from which the pattern's ids were looked up, in the order subject,
    /// predicate, object and graph. One at a position that the pattern leaves open is
    /// ignored.
    pub(crate) fn with_known(mut self, iris: [Option<NamedNodeRef<'_>>; 4]) -> Self {
        if let Some(plan) = &self.plan {
            for ((known, iri), bound) in self.known.iter_mut().zip(iris).zip(&plan.bound) {
                *known = iri
                    .filter(|_| bound.is_some())
                    .map(NamedNodeRef::into_owned);
            }
        }
        self
    }

    /// The terms of a quad of the scan.
    fn decode(&mut self, q: &[Id; 4]) -> Option<Quad> {
        if self.known.iter().all(Option::is_none) {
            return self.snap.quad_to_terms(q);
        }
        // The last quad takes the IRIs, which spares a lookup of one quad a second copy.
        let last = self.next.is_none() && self.batch.len() == 0;
        let mut known = |i: usize| {
            if last {
                self.known[i].take()
            } else {
                self.known[i].clone()
            }
        };
        let (s, p, o, g) = (known(S), known(P), known(O), known(G));
        let term = |known: Option<NamedNode>, i: usize| match known {
            Some(iri) => Some(Term::NamedNode(iri)),
            None => self.snap.term(q[i]),
        };
        let Term::NamedNode(p) = term(p, P)? else {
            return None;
        };
        let node = |t: Term| match t {
            Term::NamedNode(n) => Some(NamedOrBlankNode::NamedNode(n)),
            Term::BlankNode(b) => Some(NamedOrBlankNode::BlankNode(b)),
            _ => None,
        };
        let s = node(term(s, S)?)?;
        let o = term(o, O)?;
        let g = if q[G] == Id::DEFAULT_GRAPH {
            GraphName::DefaultGraph
        } else {
            node(term(g, G)?)?.into()
        };
        Some(Quad::new(s, p, o, g))
    }

    /// Skip the stored default graph without deduplicating named occurrences.
    /// A wildcard GSPO scan can seek directly past the entire default range.
    #[doc(hidden)]
    pub fn named_graphs_only(mut self) -> Self {
        if let Some(plan) = &self.plan
            && plan.perm == Perm::Gspo
            && plan.prefix.is_empty()
            && self.batch.len() == 0
            && let Some(next) = &mut self.next
        {
            next[0] = next[0].max(Id::DEFAULT_GRAPH.0 + 1);
        }
        self.exclude_default = true;
        self
    }

    /// The snapshot the quads are read from.
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snap
    }

    /// Read the next batch of keys; false when the scan is done.
    pub(crate) fn fill(&mut self) -> Result<bool> {
        self.fill_checked(None)
    }

    /// [`fill`](Self::fill), with `check` run by the index read as it reads, including
    /// while it passes over keys that the snapshot's staged deletions remove, so that a
    /// batch made of few visible keys among many deleted ones can still be stopped.
    pub(crate) fn fill_checked(&mut self, check: Option<&dyn Fn() -> Result<()>>) -> Result<bool> {
        let (Some(plan), Some(lo)) = (&self.plan, self.next) else {
            return Ok(false);
        };
        let mut keys = ScanKeys::new();
        let visit = |c: crate::store::Chunk<'_>| {
            match c {
                crate::store::Chunk::Block(b, s, e) => {
                    let e = e.min(s + (QUAD_BATCH - keys.len()));
                    keys.extend((s..e).map(|i| b.key(i)));
                }
                crate::store::Chunk::Row(k) => keys.push(k),
            }
            Ok(keys.len() < QUAD_BATCH)
        };
        match check {
            Some(check) => self
                .snap
                .scan_between_checked(plan.perm, lo, self.hi, check, visit)?,
            None => self.snap.scan_between(plan.perm, lo, self.hi, visit)?,
        }
        // a full batch continues after its last key
        self.next = if keys.len() < QUAD_BATCH {
            None
        } else {
            keys.last().and_then(successor)
        };
        let more = !keys.is_empty();
        self.batch = keys.into_iter();
        Ok(more)
    }
}

/// The key right after `k` in key order, if any.
fn successor(k: &Key) -> Option<Key> {
    let mut n = *k;
    for c in (0..4).rev() {
        if n[c] < u64::MAX {
            n[c] += 1;
            return Some(n);
        }
        n[c] = 0;
    }
    None
}

impl Iterator for QuadIter {
    type Item = Result<Quad>;

    fn next(&mut self) -> Option<Result<Quad>> {
        loop {
            let Some(k) = self.batch.next() else {
                match self.fill() {
                    Ok(true) => continue,
                    Ok(false) => return None,
                    Err(e) => {
                        self.next = None;
                        return Some(Err(e));
                    }
                }
            };
            let plan = self.plan.as_ref()?;
            let q = plan.perm.to_quad(&k);
            if (self.exclude_default && q[G] == Id::DEFAULT_GRAPH) || !plan.matches(&q) {
                continue;
            }
            if plan.named_only && !self.seen.insert([q[0], q[1], q[2]]) {
                continue;
            }
            if let Some(quad) = self.decode(&q) {
                return Some(Ok(quad));
            }
        }
    }
}

/// The informational `origin.json` of a clone, or `None` when it is absent, does not
/// parse, or was written by a newer release (which is logged).
fn read_origin(path: &Path) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if let Err(e) = crate::formats::check_settings(ORIGIN_FILE, &v) {
        tracing::warn!("{}: {e}; its content is ignored", path.display());
        return None;
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::RdfFormat;
    use oxrdf::Literal;

    fn check_followed_record_publication(fail_validation: bool) {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:x> a <urn:C> }").unwrap();
        let mut record = ReasoningRecord {
            profile: "rdfs".into(),
            commit: Some(ds.snapshot().commit),
            position_source: Some("commit".into()),
            dataset_id: Some(ds.store().dataset_id().to_string()),
            ..Default::default()
        };
        ds.state().set_reasoning(Some(record.clone())).unwrap();
        ds.update("INSERT DATA { <urn:y> a <urn:D> }").unwrap();
        let head = ds.snapshot().commit;
        let before = ds.query_config_revision();
        let count = |revision| ds.state().try_reasoning_commits_since(revision, head);
        assert_eq!(count(before), Some(1));
        record.commit = Some(head);
        crate::reasoning::write_record(dir.path(), Some(&record)).unwrap();
        assert_eq!(count(before), Some(1));
        if fail_validation {
            // The validator is installed after the reasoning record is published.
            std::fs::write(dir.path().join("validation.json"), b"{").unwrap();
            assert!(ds.reload_followed_settings().is_err());
            assert!(ds.guard_error().unwrap().contains("validation.json"));
        } else {
            ds.reload_followed_settings().unwrap();
        }
        assert_eq!(ds.reasoning_record().unwrap().commit, Some(head));
        assert_eq!(count(before), None);
        let after = ds.query_config_revision();
        assert_ne!(before, after);
        assert_eq!(count(after), Some(0));
        if !fail_validation {
            ds.reload_followed_settings().unwrap();
            assert_eq!(
                count(after),
                None,
                "even an identical republication retires the revision"
            );
        }
    }

    #[test]
    fn followed_settings_reload_retires_the_previous_count() {
        check_followed_record_publication(false);
    }

    #[test]
    fn failed_validator_install_still_retires_the_previous_count() {
        check_followed_record_publication(true);
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn session_warnings_survive_record_replacement_and_contention() {
        use crate::reasoning::{QuerySetting, ReasonRequest};
        use crate::sparql::reasoning::ReadWarning;

        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <http://ex.org/x> a <http://ex.org/C> }")
            .unwrap();
        // A backward rule forces the session path even for the forward type pattern.
        let rules = "@prefix ex: <http://ex.org/>.
            [fwd: (?x rdf:type ex:C) -> (?x rdf:type ex:B)]
            [bwd: (?x ex:knows ?y) <- (?x rdf:type ex:B), (?y rdf:type ex:B)]";
        let record = ds
            .reasoning()
            .run(&ReasonRequest {
                profile: sparkles_reasoner::Profile::Rules(rules.into()),
                ..Default::default()
            })
            .unwrap()
            .record;
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            stale: Some("allow".into()),
            budget: crate::reasoning::setting::Budget {
                max_millis: Some(30_000),
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
        ds.update("INSERT DATA { <http://ex.org/y> a <http://ex.org/C> }")
            .unwrap();
        let mut opts = ds
            .inference_view(ds.default_reasoning_mode())
            .unwrap()
            .query_options();
        opts.no_cache = true;
        let read = || {
            let result = ds
                .query_with("SELECT ?s { ?s a <http://ex.org/B> }", &opts)
                .unwrap();
            assert_eq!(result.len(), 1);
            assert!(result.reasoning().unwrap().reads_inferred());
            result
        };
        let stale = read();
        let mut legacy = record.clone();
        legacy.commit = None;
        ds.state().set_reasoning(Some(legacy)).unwrap();
        let unknown = read();
        ds.state().set_reasoning(Some(record)).unwrap();
        let revision = ds.query_config_revision();
        let seq = ds.snapshot().commit;
        assert_eq!(
            ds.state().try_reasoning_commits_since(revision, seq),
            Some(1)
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let writer = ds.inner.reasoning.write();
            scope.spawn(|| {
                tx.send((
                    stale.read_warning(),
                    unknown.read_warning(),
                    ds.state().try_reasoning_commits_since(revision, seq),
                ))
                .unwrap();
            });
            let seen = rx.recv_timeout(std::time::Duration::from_secs(3));
            drop(writer);
            assert_eq!(
                seen,
                Ok((Some(ReadWarning::Stale), Some(ReadWarning::Unknown), None))
            );
        });
    }

    #[test]
    fn stale_header_count_requires_an_unchanged_available_record() {
        let ds = Dataset::memory();
        let record = ReasoningRecord {
            commit: Some(7),
            position_source: Some("commit".into()),
            dataset_id: Some(ds.store().dataset_id().to_string()),
            ..Default::default()
        };
        ds.state().set_reasoning(Some(record.clone())).unwrap();
        let revision = ds.query_config_revision();
        let count = |at| ds.state().try_reasoning_commits_since(revision, at);
        let warning = |at| ds.state().try_inference_warning(revision, at);
        assert_eq!(warning(6), Some(InferenceWarning::Stale(None)));
        assert_eq!(warning(7), Some(InferenceWarning::Stale(Some(0))));
        assert_eq!(warning(9), Some(InferenceWarning::Stale(Some(2))));
        assert_eq!(count(6), None);
        assert_eq!(count(7), Some(0));
        assert_eq!(count(9), Some(2));

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let writer = ds.inner.reasoning.write();
            scope.spawn(|| {
                let recorded = ds.state().try_with_reasoning(|r| r.is_some());
                tx.send((warning(9), recorded)).unwrap()
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(3));
            drop(writer);
            assert_eq!(result, Ok((None, None)));
        });
        assert_eq!(ds.state().try_with_reasoning(|r| r.is_some()), Some(true));
        ds.state().set_reasoning(Some(record.clone())).unwrap();
        assert_eq!(count(9), None);
        assert_eq!(warning(9), None);
        for invalid in [
            ReasoningRecord {
                inherited_stale: true,
                ..record.clone()
            },
            ReasoningRecord {
                position_source: None,
                ..record.clone()
            },
            ReasoningRecord {
                dataset_id: Some("foreign".into()),
                ..record.clone()
            },
            ReasoningRecord {
                commit: None,
                ..record
            },
        ] {
            let expected = if invalid.inherited_stale {
                InferenceWarning::Stale(None)
            } else {
                InferenceWarning::Unknown
            };
            ds.state().set_reasoning(Some(invalid)).unwrap();
            let current = ds.query_config_revision();
            assert_eq!(ds.state().try_inference_warning(current, 9), Some(expected));
            assert_eq!(ds.state().try_reasoning_commits_since(current, 9), None);
            assert_eq!(warning(9), None);
        }
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn routing_stops_while_the_reasoning_record_is_locked() {
        use std::time::{Duration, Instant};
        let ds = Dataset::memory();
        ds.set_query_reasoning(Some(crate::reasoning::QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            ..Default::default()
        }))
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let held = ds.inner.reasoning.write();
            scope.spawn(|| {
                let opts = QueryOptions {
                    deadline: Some(Instant::now() + Duration::from_millis(100)),
                    ..Default::default()
                };
                tx.send(ds.query_routing_status(&opts)).unwrap();
            });
            let stopped = rx.recv_timeout(Duration::from_secs(3));
            drop(held);
            assert!(matches!(stopped, Ok(Err(Error::Timeout))), "{stopped:?}");
        });
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn journal_retirement_wakes_readers_after_publication() {
        use crate::sparql::pool::{GRANULE, QueryPool};
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        drop(Dataset::open(dir.path()).unwrap());
        std::fs::write(
            dir.path().join("reasoning-imports.json"),
            r#"{"format":1,"imports":["urn:import"],"publishing":[]}"#,
        )
        .unwrap();
        let pool = QueryPool::new(16 << 20);
        let ds = Dataset::open_with(
            dir.path(),
            DatasetOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let state = ds.state();
        let record = ReasoningRecord {
            fetched_imports: vec!["urn:import".into()],
            ..Default::default()
        };
        let run = state.pending_imports.lock().prepare_run();
        let bytes = reasoning_strings_bytes(1, record.fetched_imports.iter().map(String::capacity));
        let memory = RecordedReasoning::reserve(Some(&pool), bytes).unwrap();
        // Only releasing a journal link or its payload makes the waiter fit.
        let _blocker = pool
            .work_parent()
            .reserve(pool.capacity() - GRANULE - pool.granted() + 1)
            .unwrap();
        let (seen, observed) = mpsc::channel();
        let reader = ds.clone();
        let _ticket = pool.enter(
            GRANULE,
            Some(Arc::new(move || {
                // A blocking reasoning_record() would deadlock inside the write lock.
                let record = reader
                    .state()
                    .reasoning
                    .try_read()
                    .and_then(|r| r.value.clone());
                let _ = seen.send(record.map(|r| r.fetched_imports));
            })),
        );
        state
            .set_reasoning_admitted(record, memory, Vec::new(), run)
            .unwrap();
        assert_eq!(
            observed
                .try_recv()
                .expect("journal release did not wake waiter"),
            Some(vec!["urn:import".into()])
        );
    }

    #[test]
    fn a_newer_origin_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ORIGIN_FILE);
        let newer = crate::formats::settings_file(ORIGIN_FILE).unwrap().writes + 1;
        std::fs::write(&path, format!(r#"{{"originFormat": {newer}}}"#)).unwrap();
        assert!(read_origin(&path).is_none());
        std::fs::write(&path, r#"{"source": "x"}"#).unwrap();
        assert!(read_origin(&path).is_some());
    }

    const EX: &str = "http://ex.org/";
    fn n(l: &str) -> NamedNode {
        NamedNode::new(format!("{EX}{l}")).unwrap()
    }

    #[test]
    fn warmed_defaults_follow_direct_rdfs_replacement() {
        use crate::sparql::rdfs::SchemaSource;
        let ds = Dataset::memory();
        assert!(ds.query_options().rdfs.is_none());
        for graph in [None, Some("urn:schema".to_owned())] {
            let schema = Arc::new(RdfsOnRead::new(SchemaSource::Graph(graph)));
            *ds.state().rdfs.write() = Some(schema.clone());
            assert!(Arc::ptr_eq(&ds.query_options().rdfs.unwrap(), &schema));
            assert!(Arc::ptr_eq(&ds.query_options().rdfs.unwrap(), &schema));
        }
        *ds.state().rdfs.write() = None;
        assert!(ds.query_options().rdfs.is_none());
    }

    #[test]
    fn defaults_follow_both_revisions_and_do_not_keep_the_dataset_alive() {
        let ds = Dataset::memory();
        let weak = ds.state_reference();
        let first = ds.cached_defaults();
        assert!(Arc::ptr_eq(&first, &ds.cached_defaults()));
        ds.inner.bump_query_config_revision();
        let second = ds.cached_defaults();
        assert!(!Arc::ptr_eq(&first, &second));
        ds.store()
            .set_aggregate_errors_setting(Some(crate::sparql::AggregateErrors::Spec))
            .unwrap();
        assert_eq!(
            ds.query_options().aggregate_errors,
            Some(crate::sparql::AggregateErrors::Spec)
        );
        ds.store().set_aggregate_errors_setting(None).unwrap();
        assert!(!Arc::ptr_eq(&second, &ds.cached_defaults()));
        drop(ds);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn embedded_api_roundtrip() {
        for persistent in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let ds = if persistent {
                Dataset::open(dir.path().join("db")).unwrap()
            } else {
                Dataset::memory()
            };
            assert!(ds.is_empty());
            ds.load_str(
                "@prefix ex: <http://ex.org/> . ex:a ex:p 1, 2 ; ex:q ex:b . ex:b ex:p 3 .",
                RdfFormat::Turtle,
            )
            .unwrap();
            ds.load_str_into(
                "<http://ex.org/a> <http://ex.org/p> 9 .",
                RdfFormat::Turtle,
                "http://ex.org/g",
            )
            .unwrap();
            assert_eq!(ds.len(), 5);
            let g = ds.default_graph();
            assert_eq!(g.len().unwrap(), 4);
            assert_eq!(
                g.find(Some(&n("a").into()), Some(&n("p")), None)
                    .unwrap()
                    .len(),
                2
            );
            assert_eq!(g.find(None, Some(&n("p")), None).unwrap().len(), 3);
            assert_eq!(g.find(None, None, Some(&n("b").into())).unwrap().len(), 1);
            assert!(
                g.find(Some(&n("zzz").into()), None, None)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(ds.named_graph("http://ex.org/g").unwrap().len().unwrap(), 1);
            assert_eq!(ds.union_graph().triples().unwrap().len(), 1);
            assert_eq!(ds.find(None, None, Some(&n("p")), None).unwrap().len(), 4);
            assert_eq!(ds.graph_names().unwrap().len(), 1);

            let t = Triple::new(n("c"), n("name"), Literal::from("C"));
            assert!(g.insert(&t).unwrap());
            assert!(!g.insert(&t).unwrap());
            assert!(g.contains(&t).unwrap());
            assert!(g.remove(&t).unwrap());
            assert!(!g.contains(&t).unwrap());

            // transaction: rolled back on error
            let r: Result<()> = ds.transaction(|tx| {
                tx.insert_triple(&Triple::new(n("x"), n("p"), Literal::from(1)))?;
                Err(Error::invalid("abort"))
            });
            assert!(r.is_err());
            assert!(!ds.ask("ASK { <http://ex.org/x> ?p ?o }").unwrap());
            // committed, blank nodes scoped to the transaction
            ds.transaction(|tx| {
                let b = oxrdf::BlankNode::new("n1").unwrap();
                tx.insert_triple(&Triple::new(b.clone(), n("p"), Literal::from(7)))?;
                tx.insert_triple(&Triple::new(b, n("q"), n("a")))?;
                assert_eq!(
                    tx.find(None, None, Some(&n("q")), Some(&n("a").into()))
                        .unwrap()
                        .len(),
                    1
                );
                Ok(())
            })
            .unwrap();
            let rows = ds.select("SELECT ?v WHERE { ?b <http://ex.org/q> <http://ex.org/a> ; <http://ex.org/p> ?v }").unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows.iter().next().unwrap().get("?v").unwrap(),
                &Term::Literal(Literal::from(7))
            );
            // removing a found blank-node triple round-trips its label
            let found = g.find(None, Some(&n("q")), Some(&n("a").into())).unwrap();
            assert!(ds.transaction(|tx| tx.remove_triple(&found[0])).unwrap());

            assert_eq!(
                ds.construct("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }")
                    .unwrap()
                    .len(),
                5
            );
            ds.update("DELETE WHERE { <http://ex.org/b> ?p ?o }")
                .unwrap();
            assert_eq!(g.find(Some(&n("b").into()), None, None).unwrap().len(), 0);
            let mut buf = Vec::new();
            ds.dump(&mut buf, RdfFormat::NQuads).unwrap();
            assert!(
                String::from_utf8(buf)
                    .unwrap()
                    .contains("<http://ex.org/g>")
            );
            assert_eq!(
                ds.named_graph("http://ex.org/g").unwrap().clear().unwrap(),
                1
            );
        }
    }

    /// Two quads in the default graph and one, with a triple term, in a named graph.
    fn jena_fixture() -> Dataset {
        let ds = Dataset::memory();
        ds.load_str(
            "@prefix ex: <http://ex.org/> . ex:a ex:p 1, \"x\"@en . \
             ex:g { ex:b ex:p <<( ex:a ex:p ex:b )>> }",
            RdfFormat::TriG,
        )
        .unwrap();
        ds
    }

    fn canonical(ds: &Dataset) -> String {
        let mut buf = Vec::new();
        ds.dump(&mut buf, RdfFormat::NQuads).unwrap();
        let mut lines: Vec<_> = String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        lines.sort();
        lines.join("\n")
    }

    #[test]
    fn jena_quad_syntaxes_round_trip_through_dump_and_load_file() {
        use crate::jena_formats::JenaFormat;
        let ds = jena_fixture();
        let dir = tempfile::tempdir().unwrap();
        for (format, name) in [
            (JenaFormat::TriX, "d.trix"),
            (JenaFormat::Thrift, "d.rt"),
            (JenaFormat::Protobuf, "d.rpb"),
        ] {
            let path = dir.path().join(name);
            let written = ds
                .dump(std::fs::File::create(&path).unwrap(), format)
                .unwrap();
            assert_eq!(written, 3, "{name}");
            let back = Dataset::memory();
            assert_eq!(back.load_file(&path).unwrap(), 3, "{name}");
            assert_eq!(canonical(&back), canonical(&ds), "{name}");
        }
        let trix = std::fs::read_to_string(dir.path().join("d.trix")).unwrap();
        assert_eq!(trix.matches("<graph>").count(), 2, "{trix}");
    }

    #[test]
    fn rdf_json_dump_writes_the_default_graph() {
        let ds = jena_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.rj");
        let written = ds
            .dump(
                std::fs::File::create(&path).unwrap(),
                crate::jena_formats::JenaFormat::RdfJson,
            )
            .unwrap();
        assert_eq!(written, 2);
        let back = Dataset::memory();
        assert_eq!(back.load_file(&path).unwrap(), 2);
        assert!(back.graph_names().unwrap().is_empty());
    }

    #[test]
    fn compressed_jena_files_load_with_load_files_and_into_a_graph() {
        let ds = jena_fixture();
        let dir = tempfile::tempdir().unwrap();
        let gz = dir.path().join("d.trix.gz");
        let mut w = crate::codec::Codec::Gzip
            .writer(std::fs::File::create(&gz).unwrap(), None, 1)
            .unwrap();
        ds.dump(&mut w, crate::jena_formats::JenaFormat::TriX)
            .unwrap();
        w.finish().unwrap();
        let ttl = dir.path().join("more.ttl");
        std::fs::write(&ttl, "<http://ex.org/c> <http://ex.org/p> 9 .").unwrap();
        let back = Dataset::memory();
        assert_eq!(back.load_files([&gz, &ttl]).unwrap(), 4);
        let into = Dataset::memory();
        into.load_file_into(&gz, "http://ex.org/target").unwrap();
        assert_eq!(
            into.named_graph("http://ex.org/target")
                .unwrap()
                .len()
                .unwrap(),
            2
        );
        assert_eq!(
            into.named_graph("http://ex.org/g").unwrap().len().unwrap(),
            1
        );
    }

    #[test]
    fn malformed_jena_file_is_a_parse_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.trix");
        std::fs::write(&path, "<trix><graph><triple><uri>x</uri></graph>").unwrap();
        let err = Dataset::memory().load_file(&path).unwrap_err();
        assert!(
            matches!(&err, Error::RdfParse(m) if m.contains("bad.trix") && m.contains("TriX")),
            "{err}"
        );
    }

    #[test]
    fn quads_iterator_matches_find_across_batches() {
        let ds = Dataset::memory();
        // more quads than one batch, spread over two graphs and two predicates
        let mut nt = String::new();
        for i in 0..(QUAD_BATCH * 2 + 17) {
            let p = if i % 3 == 0 { "q" } else { "p" };
            let g = if i % 5 == 0 { " <http://ex.org/g>" } else { "" };
            nt.push_str(&format!(
                "<http://ex.org/s{}> <http://ex.org/{p}> \"{i}\"{g} .\n",
                i % 50
            ));
        }
        ds.load_str(&nt, RdfFormat::NQuads).unwrap();
        let g = n("g");
        let check = |ds: &Dataset| {
            let patterns: Vec<(
                Option<GraphNameRef<'_>>,
                Option<NamedOrBlankNode>,
                Option<NamedNode>,
            )> = vec![
                (None, None, None),
                (Some(GraphNameRef::DefaultGraph), None, None),
                (Some(g.as_ref().into()), None, None),
                (None, Some(n("s7").into()), None),
                (None, None, Some(n("q"))),
                (
                    Some(GraphNameRef::DefaultGraph),
                    Some(n("s3").into()),
                    Some(n("p")),
                ),
                (None, Some(n("missing").into()), None),
            ];
            for (graph, s, p) in patterns {
                let want = ds.find(graph, s.as_ref(), p.as_ref(), None).unwrap();
                let got: Vec<Quad> = ds
                    .quads(graph, s.as_ref(), p.as_ref(), None)
                    .collect::<Result<_>>()
                    .unwrap();
                assert_eq!(got, want, "pattern {graph:?} {s:?} {p:?}");
            }
            assert_eq!(ds.quads(None, None, None, None).count() as u64, ds.len());
        };
        check(&ds);
        // the same after the pending changes are merged into a generation
        ds.compact().unwrap();
        check(&ds);
        // a later commit is not seen by an iterator made before it
        let it = ds.quads(None, None, None, None);
        ds.insert(QuadRef::new(
            &n("new"),
            &n("p"),
            &n("o"),
            GraphNameRef::DefaultGraph,
        ))
        .unwrap();
        assert_eq!(it.count() as u64, ds.len() - 1);
    }

    #[test]
    fn quads_by_triple_groups_a_triples_graphs() {
        let ds = Dataset::memory();
        let mut nq = String::new();
        for i in 0..300 {
            for g in ["", " <http://ex.org/g1>", " <http://ex.org/g2>"] {
                if (i + g.len()) % 2 == 0 || g.is_empty() {
                    nq.push_str(&format!(
                        "<http://ex.org/s{}> <http://ex.org/p> \"{i}\"{g} .\n",
                        i % 7
                    ));
                }
            }
        }
        ds.load_str(&nq, RdfFormat::NQuads).unwrap();
        for s in [None, Some(NamedOrBlankNode::from(n("s3")))] {
            let got: Vec<Quad> = ds
                .quads_by_triple(s.as_ref(), None, None)
                .collect::<Result<_>>()
                .unwrap();
            let mut want = ds.find(None, s.as_ref(), None, None).unwrap();
            assert_eq!(got.len(), want.len());
            // each triple's quads form one run
            let mut seen = FxHashSet::default();
            for (i, q) in got.iter().enumerate() {
                let t = (q.subject.clone(), q.predicate.clone(), q.object.clone());
                let same = i > 0 && {
                    let p = &got[i - 1];
                    (p.subject.clone(), p.predicate.clone(), p.object.clone()) == t
                };
                assert!(same || seen.insert(t), "a triple's quads are not adjacent");
            }
            let mut got = got;
            got.sort_by_key(|q| q.to_string());
            want.sort_by_key(|q| q.to_string());
            assert_eq!(got, want);
        }
    }

    /// The labels inside a composite literal name the nodes the transaction's labels
    /// name, a stored node's label included when the insert links stored nodes.
    #[test]
    fn transactions_scope_labels_inside_composite_literals() {
        let ds = Dataset::memory();
        ds.load_str("_:a <http://ex.org/p> \"1\" .", RdfFormat::NTriples)
            .unwrap();
        let NamedOrBlankNode::BlankNode(b) =
            ds.find(None, None, None, None).unwrap()[0].subject.clone()
        else {
            panic!("not a blank node")
        };
        let list = |label: &str| {
            Term::Literal(oxrdf::Literal::new_typed_literal(
                format!("[_:{label}]"),
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            ))
        };
        let x = NamedOrBlankNode::from(oxrdf::BlankNode::new_unchecked("x"));
        ds.transaction(|tx| {
            tx.insert(Quad::new(x.clone(), n("l"), list("x"), GraphName::DefaultGraph).as_ref())?;
            tx.insert_linked(
                Quad::new(n("s"), n("m"), list(b.as_str()), GraphName::DefaultGraph).as_ref(),
            )?;
            Ok(())
        })
        .unwrap();
        let same = |q: &str| {
            let r = ds.query(q).unwrap();
            matches!(r.row(0).unwrap().get(0).unwrap(), Some(oxrdf::TermRef::Literal(l)) if l.value() == "true")
        };
        let cdt = "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> ";
        assert!(same(&format!(
            "{cdt}SELECT (sameTerm(?s, cdt:head(?l)) AS ?x) {{ ?s <http://ex.org/l> ?l }}"
        )));
        assert!(same(&format!(
            "{cdt}SELECT (sameTerm(?s, cdt:head(?l)) AS ?x) {{ ?s <http://ex.org/p> ?o . <http://ex.org/s> <http://ex.org/m> ?l }}"
        )));
    }

    #[test]
    fn transactions_link_stored_blank_nodes_and_run_sparql() {
        let ds = Dataset::memory();
        ds.load_str("_:a <http://ex.org/p> \"1\" .", RdfFormat::NTriples)
            .unwrap();
        let stored = ds.find(None, None, None, None).unwrap()[0].subject.clone();
        let NamedOrBlankNode::BlankNode(b) = &stored else {
            panic!("not a blank node")
        };
        let q =
            |s: &NamedOrBlankNode| Quad::new(s.clone(), n("q"), n("o"), GraphName::DefaultGraph);
        let fresh = NamedOrBlankNode::from(oxrdf::BlankNode::new_unchecked("x"));
        let unallocated = NamedOrBlankNode::from(oxrdf::BlankNode::new_unchecked("bfffff"));
        let made = ds
            .transaction(|tx| {
                // a stored label names the stored node; others name new nodes
                assert!(tx.insert_linked(q(&stored).as_ref())?);
                assert!(tx.insert_linked(q(&fresh).as_ref())?);
                assert!(tx.insert_linked(q(&unallocated).as_ref())?);
                assert_eq!(tx.blank_node(b.as_str()).as_ref(), Some(b));
                let made = tx.blank_node("x").unwrap();
                assert_ne!(&made, b);
                assert_ne!(tx.blank_node("bfffff").unwrap().as_str(), "bfffff");
                // queries and updates in the transaction see its changes
                let r = tx.query_with(
                    "SELECT ?s WHERE { ?s <http://ex.org/q> ?o }",
                    &QueryOptions::default(),
                )?;
                assert_eq!(r.table().len(), 3);
                let st = tx.update_with(
                    "DELETE WHERE { ?s <http://ex.org/p> ?o }",
                    &QueryOptions::default(),
                )?;
                assert_eq!(st.deleted, 1);
                Ok(made)
            })
            .unwrap();
        let s_of = |p: &str| -> Vec<NamedOrBlankNode> {
            ds.find(None, None, Some(&n(p)), None)
                .unwrap()
                .into_iter()
                .map(|q| q.subject)
                .collect()
        };
        assert!(s_of("p").is_empty());
        let qs = s_of("q");
        assert_eq!(qs.len(), 3);
        assert!(qs.contains(&stored));
        assert!(qs.contains(&made.into()));
        // an update that fails leaves the transaction's earlier work to its caller
        let r = ds.transaction(|tx| {
            tx.insert(q(&n("t").into()).as_ref())?;
            tx.update_with("INSERT DATA { <a:x> <a:y> }", &QueryOptions::default())
        });
        assert!(r.is_err());
        assert!(s_of("q").len() == 3);
    }

    const PERSON: &str = "INSERT DATA { <http://ex.org/a> a <http://ex.org/P> }";

    /// A database whose `validation.json` asks for a ShEx guard requiring a name on
    /// every `ex:P`, written as the server writes it.
    fn shex_database(dir: &Path) {
        drop(Store::open(dir, Default::default()).unwrap());
        std::fs::write(
            dir.join(crate::guard::config::CONFIG_FILE),
            r#"{"format":2,"language":"shex","mode":"reject","schema":{"file":"validation-schema.shex","format":"shexc"},"shapeMap":"{FOCUS a <http://ex.org/P>}@<http://ex.org/S>"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(crate::guard::config::SHEX_SCHEMA_SHEXC_FILE),
            "<http://ex.org/S> { <http://ex.org/name> . }",
        )
        .unwrap();
    }

    /// Regression: `Dataset::open` installs the write guard that `validation.json` asks
    /// for, as the server does, so writes are validated rather than refused with
    /// `GuardMissing`.
    #[cfg(feature = "shex")]
    #[test]
    fn open_installs_the_write_guard() {
        let dir = tempfile::tempdir().unwrap();
        shex_database(dir.path());
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(ds.guard_error().is_none());
        assert_eq!(
            ds.write_guard().unwrap().language(),
            crate::guard::GuardLanguage::Shex
        );
        assert!(matches!(ds.update(PERSON), Err(Error::Rejected(_))));
        ds.update(
            "INSERT DATA { <http://ex.org/a> a <http://ex.org/P> ; <http://ex.org/name> \"A\" }",
        )
        .unwrap();
        assert_eq!(ds.len(), 2);
    }

    /// Without the validator's feature the dataset fails closed, and the error names the
    /// feature.
    #[cfg(not(feature = "shex"))]
    #[test]
    fn open_without_the_validator_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        shex_database(dir.path());
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(ds.guard_error().unwrap().contains("`shex` feature"));
        match ds.update(PERSON) {
            Err(Error::GuardMissing(m)) => assert!(m.contains("`shex` feature"), "{m}"),
            r => panic!("not refused: {r:?}"),
        }
        assert!(ds.is_empty());
    }

    /// A SHACL configuration set on the store installs at the next open.
    #[cfg(feature = "shacl")]
    #[test]
    fn open_installs_a_shacl_guard() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path(), Default::default()).unwrap();
            let cfg = serde_json::from_value(serde_json::json!({
                "mode": "reject",
                "shapes": {"inline": "<urn:S> a <http://www.w3.org/ns/shacl#NodeShape> ; \
                    <http://www.w3.org/ns/shacl#targetClass> <http://ex.org/P> ; \
                    <http://www.w3.org/ns/shacl#property> [ \
                    <http://www.w3.org/ns/shacl#path> <http://ex.org/name> ; \
                    <http://www.w3.org/ns/shacl#minCount> 1 ] ."},
            }))
            .unwrap();
            sparkles_shacl::guard::set_config(&store, Some(cfg)).unwrap();
        }
        let ds = Dataset::open(dir.path()).unwrap();
        assert!(matches!(ds.write_guard(), Some(WriteGuard::Shacl(_))));
        assert!(matches!(ds.update(PERSON), Err(Error::Rejected(_))));
        assert!(ds.is_empty());
    }

    /// The reasoning record and RDFS on read are read back at open.
    #[test]
    fn open_reads_the_reasoning_record_and_rdfs() {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.state()
                .set_reasoning(Some(ReasoningRecord {
                    profile: "rdfs".into(),
                    inferred: 3,
                    ..Default::default()
                }))
                .unwrap();
            crate::reasoning::rdfs::set(
                &ds,
                Some(crate::reasoning::rdfs::NewSchema::Graph("default".into())),
            )
            .unwrap();
        }
        let ds = Dataset::open(dir.path()).unwrap();
        assert_eq!(ds.reasoning_record().unwrap().inferred, 3);
        assert!(ds.state().rdfs.read().is_some());
        assert!(ds.origin().is_none());
    }
}

#[cfg(test)]
mod graph_output_ownership_tests {
    use super::*;

    #[test]
    fn graph_handles_keep_the_real_pool_owner_after_dataset_and_first_handle_drop() {
        let pool = crate::sparql::pool::QueryPool::new(16 << 20);
        let dataset = Dataset::from_store_with(
            Store::in_memory(StoreOptions::default()),
            DatasetOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            },
        );
        let text = format!(
            "CONSTRUCT {{ <urn:s> <urn:p> \"{}\" }} WHERE {{}}",
            "x".repeat(64 << 10)
        );
        let graph = dataset.construct(&text).unwrap();
        assert_eq!(graph.len(), 1);
        let last = graph.clone();
        drop(graph);
        drop(dataset);
        assert!(pool.granted() >= 64 << 10);
        assert!(matches!(&last[0].object, Term::Literal(value) if value.value().len() == 64 << 10));
        drop(last);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn quad_views_preserve_default_then_named_order_and_borrow_without_copying() {
        let dataset = Dataset::memory();
        let graph = dataset
            .construct_quads(
                "CONSTRUCT { <urn:s> <urn:p> 1 . GRAPH <urn:g> { <urn:s> <urn:q> 2 } } WHERE {}",
            )
            .unwrap();
        assert_eq!(graph.len(), 2);
        let mut iter = graph.iter();
        assert_eq!(iter.len(), 2);
        assert_eq!(iter.next().unwrap().graph_name, GraphNameRef::DefaultGraph);
        assert!(
            matches!(iter.next_back().unwrap().graph_name, GraphNameRef::NamedNode(n) if n.as_str() == "urn:g")
        );
        assert!(iter.next().is_none());
        assert!(iter.next_back().is_none());
        assert!(graph.get(2).is_none());
        assert!(dataset.construct("ASK {}").is_err());
        assert!(dataset.construct_quads("ASK {}").is_err());
    }
}

#[cfg(all(test, feature = "geo"))]
#[test]
fn retained_pool_precedes_persisted_index_workers() {
    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(r#"<urn:s> <urn:emb> "[1,2]"^^<urn:x-sparkles:vector> .
<urn:s> <http://www.opengis.net/ont/geosparql#asWKT> "POINT(0 0)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ."#, crate::io::RdfFormat::NTriples).unwrap();
        ds.store().compact().unwrap();
        ds.store()
            .create_vector_index("test", crate::vector::VectorIndexConfig::new("urn:emb", 2))
            .unwrap();
        assert_eq!(ds.store().wait_vector_index("test").unwrap().state, "ready");
        assert_eq!(
            ds.store()
                .enable_geo(crate::geo::GeoConfig::default())
                .unwrap()
                .state,
            "ready"
        );
    }
    for existing in [true, false] {
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(64 << 20, 0).unwrap();
        let opts = DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let ds = if existing {
            Dataset::open_existing_with(dir.path(), opts)
        } else {
            Dataset::open_with(dir.path(), opts)
        }
        .unwrap();
        assert_eq!(ds.store().wait_geo().unwrap().state, "over-budget");
        assert_eq!(
            ds.store().wait_vector_index("test").unwrap().state,
            "over-budget"
        );
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }
}
