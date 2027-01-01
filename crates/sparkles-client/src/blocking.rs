//! The client without async: the same API on a private tokio runtime with one worker
//! thread. Results are `Iterator`s. Like reqwest's blocking client, it must not be used
//! from inside an async runtime, where blocking on a future panics.
//!
//! ```no_run
//! use sparkles_client::blocking::Client;
//!
//! let client = Client::new("http://localhost:3030")?;
//! let ds = client.dataset("ds");
//! ds.update("INSERT DATA { <urn:a> <urn:p> 1 }")?;
//! for s in ds.select("SELECT * { ?s ?p ?o }")? {
//!     println!("{:?}", s?);
//! }
//! # Ok::<(), sparkles_client::Error>(())
//! ```

use crate::admin_types::{
    AutoReasonRequest, BackupFiles, BackupList, Branch, BranchCreate, BranchList, BranchPatch,
    BranchSettings, ChangeFeed, ChangeFeedCommitsItem, CloneRequest, CompactionPolicy,
    CompactionStatus, DatasetQuota, DatasetSettings, DatasetStats, Diff, Explanation, FusekiStats,
    InferenceExplainRequest, LinkEntitiesRequest, LinkEntitiesResult, MergeRequest, MergeResult,
    NamedSnapshot, PickRequest, QueryReasoningSetting, QuotaRequest, RdfsRequest, RdfsStatus,
    ReasonRequest, ReasoningStatus, RecallRequest, RecallResult, SchemaSummary, SettingsKind,
    ShexReport, SnapshotList, SnapshotRequest, StoredQuery, StoredQueryList, TextConfig, TextHits,
    TextStatus, TieringStatus, ValidationConfigRequest, ValidationStatus, VectorIndexConfig,
    VectorIndexCreated, VectorIndexStatus, VectorStatus,
};
use crate::error::{Error, Result};
use crate::graphrag::{
    GraphragCommunities, GraphragCommunity, GraphragMemberships, GraphragMigration,
    GraphragOptions, GraphragStatus, ReportReview, ReportReviewed,
};
use crate::jobs::{
    JobClaim, JobClaimed, JobDeliveriesOptions, JobDelivery, JobFailure, JobPublish, JobPublished,
    JobRecovery, JobRenew, JobRenewed, JobRun, JobRuns, JobSubmission, JobSubmitted, JobsOptions,
    LeaseToken, RecurringJob, RecurringJobDefinition,
};
use crate::proposals::{
    ChangeRequest, ChangeRequestCreate, ChangeRequestList, ChangeRequestMerge, ChangeRequestPatch,
    ChangeRequestReview, ChangeRequestsOptions, MergeProposal, MergeProposalCreate,
    MergeProposalPublish, MergeProposalReview, MergeProposalSummary,
};
use crate::retention::{RetentionRequest, RetentionStatus};
use crate::{
    AdminOptions, At, BranchDeleteOptions, ChangesOptions, CommitList, CommitsOptions, DatasetInfo,
    DatasetType, DiffOptions, Graph, HistoryOptions, MergePreviewOptions, PatchFormat,
    PickPreviewOptions, QueryOptions, QuerySolution, RdfBody, ReadOptions, Receipt, ResponseMeta,
    ServerInfo, SettingsOptions, ShaclReport, ShexRequest, Task, TextSearchOptions, UpdateOptions,
    UploadOptions, UploadPart, ValidationOptions, Whoami, WriteOptions,
};
use crate::{catalog, ontology};
use bytes::Bytes;
use oxrdf::{Quad, Triple, Variable};
use serde_json::Value;
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Runtime;

fn runtime() -> Result<Arc<Runtime>> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("sparkles-client")
        .enable_all()
        .build()
        .map(Arc::new)
        .map_err(|e| Error::config(format!("starting the client's runtime: {e}")))
}

/// The blocking form of [`crate::Client`].
#[derive(Clone, Debug)]
pub struct Client {
    inner: crate::Client,
    rt: Arc<Runtime>,
}

/// Blocking catalog operations on the client's private runtime.
pub struct Catalog<'a>(&'a Runtime, catalog::Catalog<'a>);

impl<'a> Catalog<'a> {
    /// Apply the same transfer deadline and cancellation as the async client.
    pub fn with_wait(self, options: &'a crate::WaitOptions) -> Self {
        Self(self.0, self.1.with_wait(options))
    }
    pub fn get_import_lock(&self, id: &str, version: &str) -> Result<catalog::ImportLock> {
        self.0.block_on(self.1.get_import_lock(id, version))
    }

    pub fn list_resources(&self) -> Result<catalog::ResourceList> {
        self.0.block_on(self.1.list_resources())
    }
    pub fn search_resources(&self, filter: &catalog::Search) -> Result<catalog::ResourceList> {
        self.0.block_on(self.1.search_resources(filter))
    }
    pub fn get_resource(&self, id: &str) -> Result<catalog::Resource> {
        self.0.block_on(self.1.get_resource(id))
    }
    pub fn list_sources(&self) -> Result<catalog::ResourceList> {
        self.0.block_on(self.1.list_sources())
    }
    pub fn harvest_sources(&self, request: &catalog::HarvestRequest) -> Result<catalog::Preview> {
        self.0.block_on(self.1.harvest_sources(request))
    }
    pub fn plan_load(&self, recipe: &catalog::Recipe) -> Result<catalog::Plan> {
        self.0.block_on(self.1.plan_load(recipe))
    }
    pub fn get_recipe(&self, id: &str, version: &str) -> Result<catalog::Recipe> {
        self.0.block_on(self.1.get_recipe(id, version))
    }
    pub fn fetch_version(&self, id: &str, version: &str) -> Result<catalog::FetchResult> {
        self.0.block_on(self.1.fetch_version(id, version))
    }
    pub fn fetch_version_with_progress(
        &self,
        id: &str,
        version: &str,
        progress: impl FnMut(&Task),
    ) -> Result<catalog::FetchResult> {
        self.0
            .block_on(self.1.fetch_version_with_progress(id, version, progress))
    }
    pub fn load_source(
        &self,
        dataset: &str,
        recipe: &catalog::Recipe,
    ) -> Result<catalog::LoadResult> {
        self.0.block_on(self.1.load_source(dataset, recipe))
    }
    pub fn load_source_with_progress(
        &self,
        dataset: &str,
        recipe: &catalog::Recipe,
        progress: impl FnMut(&Task),
    ) -> Result<catalog::LoadResult> {
        self.0
            .block_on(self.1.load_source_with_progress(dataset, recipe, progress))
    }
    pub fn install_resource(
        &self,
        dataset: &str,
        id: &str,
        version: &str,
    ) -> Result<catalog::LoadResult> {
        self.0
            .block_on(self.1.install_resource(dataset, id, version))
    }
    pub fn install_resource_with_progress(
        &self,
        dataset: &str,
        id: &str,
        version: &str,
        progress: impl FnMut(&Task),
    ) -> Result<catalog::LoadResult> {
        self.0.block_on(
            self.1
                .install_resource_with_progress(dataset, id, version, progress),
        )
    }
}

impl Client {
    /// A client of the Sparkles server at `base_url`, without credentials.
    pub fn new(base_url: impl Into<String>) -> Result<Client> {
        Client::from_async(crate::Client::new(base_url)?)
    }

    /// The server and token the CLI's `--server` would use.
    pub fn from_env() -> Result<Client> {
        Client::from_async(crate::Client::from_env()?)
    }

    /// A blocking client over an async one, built with [`crate::ClientBuilder`].
    pub fn from_async(inner: crate::Client) -> Result<Client> {
        Ok(Client {
            inner,
            rt: runtime()?,
        })
    }

    /// The async client underneath.
    pub fn as_async(&self) -> &crate::Client {
        &self.inner
    }

    fn wait<T>(&self, f: impl Future<Output = T>) -> T {
        self.rt.block_on(f)
    }

    pub fn catalog(&self) -> Catalog<'_> {
        Catalog(&self.rt, self.inner.catalog())
    }

    /// Read-only ontology operations on the client's private runtime.
    pub fn ontology(&self) -> Ontology<'_> {
        Ontology(self)
    }

    /// A dataset of the server.
    pub fn dataset(&self, name: impl Into<String>) -> Dataset {
        Dataset {
            endpoint: Endpoint {
                inner: self.inner.dataset(name).endpoint_owned(),
                rt: self.rt.clone(),
            },
        }
    }

    /// A plain SPARQL endpoint through this client.
    pub fn endpoint(&self, query_url: impl AsRef<str>) -> Result<Endpoint> {
        Ok(Endpoint {
            inner: self.inner.endpoint(query_url)?,
            rt: self.rt.clone(),
        })
    }

    pub fn ping(&self) -> Result<()> {
        self.wait(self.inner.ping())
    }
    pub fn server(&self) -> Result<ServerInfo> {
        self.wait(self.inner.server())
    }
    pub fn whoami(&self) -> Result<Whoami> {
        self.wait(self.inner.whoami())
    }
    pub fn datasets(&self) -> Result<Vec<DatasetInfo>> {
        self.wait(self.inner.datasets())
    }
    pub fn create_dataset(&self, name: &str, kind: DatasetType) -> Result<Dataset> {
        self.wait(self.inner.create_dataset(name, kind))?;
        Ok(self.dataset(name))
    }
    pub fn delete_dataset(&self, name: &str) -> Result<()> {
        self.wait(self.inner.delete_dataset(name))
    }
    pub fn tasks(&self) -> Result<Vec<Task>> {
        self.wait(self.inner.tasks())
    }
    pub fn task(&self, id: &str) -> Result<Task> {
        self.wait(self.inner.task(id))
    }
    pub fn cancel_task(&self, id: &str) -> Result<Task> {
        self.wait(self.inner.cancel_task(id))
    }
    pub fn wait_for_task(&self, id: &str, interval: Duration) -> Result<Task> {
        self.wait(self.inner.wait_for_task(id, interval))
    }
    pub fn backup_files(&self) -> Result<Value> {
        self.wait(self.inner.backup_files())
    }
    /// Typed form of [`Self::backup_files`].
    pub fn backup_files_typed(&self) -> Result<BackupFiles> {
        self.wait(self.inner.backup_files_typed())
    }
    pub fn stats(&self) -> Result<Value> {
        self.wait(self.inner.stats())
    }
    /// Typed form of [`Self::stats`].
    pub fn stats_typed(&self) -> Result<FusekiStats> {
        self.wait(self.inner.stats_typed())
    }
    pub fn call_json(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        self.wait(self.inner.call_json(method, path, query, body))
    }
}

/// The blocking form of [`crate::Endpoint`].
#[derive(Clone, Debug)]
pub struct Endpoint {
    inner: crate::Endpoint,
    rt: Arc<Runtime>,
}

impl Endpoint {
    /// A plain SPARQL endpoint with its own client.
    pub fn new(query_url: impl AsRef<str>) -> Result<Endpoint> {
        Ok(Endpoint {
            inner: crate::Endpoint::new(query_url)?,
            rt: runtime()?,
        })
    }

    /// A Fuseki dataset: `{base}/{name}/sparql`, `/update` and `/data`.
    pub fn fuseki(base: impl AsRef<str>, name: &str) -> Result<Endpoint> {
        Ok(Endpoint {
            inner: crate::Endpoint::fuseki(base, name)?,
            rt: runtime()?,
        })
    }

    pub fn with_update_url(self, url: impl AsRef<str>) -> Result<Endpoint> {
        Ok(Endpoint {
            inner: self.inner.with_update_url(url)?,
            rt: self.rt,
        })
    }

    pub fn with_graph_store_url(self, url: impl AsRef<str>) -> Result<Endpoint> {
        Ok(Endpoint {
            inner: self.inner.with_graph_store_url(url)?,
            rt: self.rt,
        })
    }

    /// The async endpoint underneath.
    pub fn as_async(&self) -> &crate::Endpoint {
        &self.inner
    }

    fn wait<T>(&self, f: impl Future<Output = T>) -> T {
        self.rt.block_on(f)
    }

    pub fn query(&self, query: &str) -> Result<QueryResults> {
        self.query_with(query, &QueryOptions::default())
    }
    pub fn query_with(&self, query: &str, opts: &QueryOptions) -> Result<QueryResults> {
        let r = self.wait(self.inner.query_with(query, opts))?;
        Ok(QueryResults::wrap(r, &self.rt))
    }
    pub fn explain(&self, query: &str, opts: &QueryOptions) -> Result<crate::Explanation> {
        self.wait(self.inner.explain(query, opts))
    }
    pub fn select(&self, query: &str) -> Result<Solutions> {
        self.query(query)?.into_solutions()
    }
    pub fn ask(&self, query: &str) -> Result<bool> {
        self.query(query)?.into_boolean()
    }
    pub fn construct(&self, query: &str) -> Result<Triples> {
        self.query(query)?.into_graph()
    }
    pub fn construct_quads(&self, query: &str, opts: &QueryOptions) -> Result<Quads> {
        let q = self.wait(self.inner.construct_quads(query, opts))?;
        Ok(Quads {
            inner: q,
            rt: self.rt.clone(),
        })
    }
    pub fn update(&self, update: &str) -> Result<Receipt> {
        self.wait(self.inner.update(update))
    }
    pub fn update_with(&self, update: &str, opts: &UpdateOptions) -> Result<Receipt> {
        self.wait(self.inner.update_with(update, opts))
    }
    pub fn get_graph(&self, graph: impl Into<Graph>) -> Result<Triples> {
        self.get_graph_with(graph, &ReadOptions::default())
    }
    pub fn get_graph_with(&self, graph: impl Into<Graph>, opts: &ReadOptions) -> Result<Triples> {
        let t = self.wait(self.inner.get_graph_with(graph, opts))?;
        Ok(Triples {
            inner: t,
            rt: self.rt.clone(),
        })
    }
    pub fn get_dataset(&self) -> Result<Quads> {
        self.get_dataset_with(&ReadOptions::default())
    }
    pub fn get_dataset_with(&self, opts: &ReadOptions) -> Result<Quads> {
        let q = self.wait(self.inner.get_dataset_with(opts))?;
        Ok(Quads {
            inner: q,
            rt: self.rt.clone(),
        })
    }
    pub fn put_graph(&self, graph: impl Into<Graph>, body: RdfBody) -> Result<Receipt> {
        self.wait(self.inner.put_graph(graph, body))
    }
    pub fn put_graph_with(
        &self,
        graph: impl Into<Graph>,
        body: RdfBody,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.wait(self.inner.put_graph_with(graph, body, opts))
    }
    pub fn post_graph(&self, graph: impl Into<Graph>, body: RdfBody) -> Result<Receipt> {
        self.wait(self.inner.post_graph(graph, body))
    }
    pub fn post_graph_with(
        &self,
        graph: impl Into<Graph>,
        body: RdfBody,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.wait(self.inner.post_graph_with(graph, body, opts))
    }
    pub fn delete_graph(&self, graph: impl Into<Graph>) -> Result<Receipt> {
        self.wait(self.inner.delete_graph(graph))
    }
    pub fn delete_graph_with(
        &self,
        graph: impl Into<Graph>,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.wait(self.inner.delete_graph_with(graph, opts))
    }
    pub fn put_dataset(&self, body: RdfBody, opts: &WriteOptions) -> Result<Receipt> {
        self.wait(self.inner.put_dataset(body, opts))
    }
    pub fn post_dataset(&self, body: RdfBody, opts: &WriteOptions) -> Result<Receipt> {
        self.wait(self.inner.post_dataset(body, opts))
    }
    pub fn load(&self, path: impl AsRef<Path>) -> Result<Receipt> {
        self.wait(self.inner.load(path))
    }
    pub fn load_into(&self, graph: impl Into<Graph>, path: impl AsRef<Path>) -> Result<Receipt> {
        self.wait(self.inner.load_into(graph, path))
    }
}

/// The blocking form of [`crate::Dataset`].
#[derive(Clone, Debug)]
pub struct Dataset {
    endpoint: Endpoint,
}

impl Deref for Dataset {
    type Target = Endpoint;
    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Dataset {
    fn ds(&self) -> crate::Dataset {
        self.endpoint.inner.client().dataset(self.name())
    }

    pub fn name(&self) -> &str {
        self.endpoint.inner.dataset.as_deref().unwrap_or_default()
    }

    /// Start a batch of updates that commit together.
    pub fn batch(&self) -> UpdateBatch {
        UpdateBatch {
            inner: self.ds().batch(),
            rt: self.rt.clone(),
        }
    }

    pub fn load_with(&self, input: crate::Load, opts: &UploadOptions) -> Result<Receipt> {
        self.wait(self.ds().load_with(input, opts))
    }
    pub fn supports_upload(&self) -> Result<bool> {
        self.wait(self.ds().supports_upload())
    }
    pub fn supports_dry_run(&self, input: &crate::Load) -> Result<bool> {
        self.wait(self.ds().supports_dry_run(input))
    }
    pub fn upload(&self, parts: Vec<UploadPart>, opts: &UploadOptions) -> Result<Receipt> {
        self.wait(self.ds().upload(parts, opts))
    }
    pub fn run_stored(&self, name: &str, params: &Value) -> Result<QueryResults> {
        self.run_stored_with(name, params, &QueryOptions::default(), None)
    }
    pub fn run_stored_with(
        &self,
        name: &str,
        params: &Value,
        opts: &QueryOptions,
        version: Option<u64>,
    ) -> Result<QueryResults> {
        let r = self.wait(self.ds().run_stored_with(name, params, opts, version))?;
        Ok(QueryResults::wrap(r, &self.rt))
    }
    pub fn stored_queries(&self) -> Result<Value> {
        self.wait(self.ds().stored_queries())
    }
    /// Typed form of [`Self::stored_queries`].
    pub fn stored_queries_typed(&self) -> Result<StoredQueryList> {
        self.wait(self.ds().stored_queries_typed())
    }
    pub fn stored_query(&self, name: &str) -> Result<Value> {
        self.wait(self.ds().stored_query(name))
    }
    /// Typed form of [`Self::stored_query`].
    pub fn stored_query_typed(&self, name: &str) -> Result<StoredQuery> {
        self.wait(self.ds().stored_query_typed(name))
    }
    pub fn put_stored_query(&self, name: &str, definition: &Value) -> Result<Value> {
        self.wait(self.ds().put_stored_query(name, definition))
    }
    /// Typed form of [`Self::put_stored_query`].
    pub fn put_stored_query_typed(
        &self,
        name: &str,
        definition: &StoredQuery,
    ) -> Result<StoredQuery> {
        self.wait(self.ds().put_stored_query_typed(name, definition))
    }
    pub fn delete_stored_query(&self, name: &str) -> Result<()> {
        self.wait(self.ds().delete_stored_query(name))
    }
    pub fn create_snapshot(&self, body: &SnapshotRequest) -> Result<NamedSnapshot> {
        self.wait(self.ds().create_snapshot(body))
    }
    pub fn create_snapshot_with(
        &self,
        body: &SnapshotRequest,
        options: &HistoryOptions,
    ) -> Result<NamedSnapshot> {
        self.wait(self.ds().create_snapshot_with(body, options))
    }
    pub fn delete_snapshot(&self, name: &str) -> Result<()> {
        self.wait(self.ds().delete_snapshot(name))
    }
    pub fn delete_snapshot_with(&self, name: &str, options: &HistoryOptions) -> Result<()> {
        self.wait(self.ds().delete_snapshot_with(name, options))
    }
    pub fn create_branch(&self, body: &BranchCreate) -> Result<Branch> {
        self.wait(self.ds().create_branch(body))
    }
    pub fn create_branch_with(
        &self,
        body: &BranchCreate,
        options: &HistoryOptions,
    ) -> Result<Branch> {
        self.wait(self.ds().create_branch_with(body, options))
    }
    pub fn delete_branch(&self, name: &str) -> Result<()> {
        self.wait(self.ds().delete_branch(name))
    }
    pub fn delete_branch_with(&self, name: &str, options: &BranchDeleteOptions) -> Result<()> {
        self.wait(self.ds().delete_branch_with(name, options))
    }
    pub fn snapshots(&self) -> Result<SnapshotList> {
        self.wait(self.ds().snapshots())
    }
    pub fn snapshots_with(&self, options: &HistoryOptions) -> Result<SnapshotList> {
        self.wait(self.ds().snapshots_with(options))
    }
    pub fn snapshot(&self, name: &str) -> Result<NamedSnapshot> {
        self.wait(self.ds().snapshot(name))
    }
    pub fn snapshot_with(&self, name: &str, options: &HistoryOptions) -> Result<NamedSnapshot> {
        self.wait(self.ds().snapshot_with(name, options))
    }
    pub fn branches(&self) -> Result<BranchList> {
        self.wait(self.ds().branches())
    }
    pub fn branches_with(&self, options: &HistoryOptions) -> Result<BranchList> {
        self.wait(self.ds().branches_with(options))
    }
    pub fn branch(&self, name: &str) -> Result<Branch> {
        self.wait(self.ds().branch(name))
    }
    pub fn branch_with(&self, name: &str, options: &HistoryOptions) -> Result<Branch> {
        self.wait(self.ds().branch_with(name, options))
    }
    pub fn diff(&self, options: &DiffOptions) -> Result<Diff> {
        self.wait(self.ds().diff(options))
    }
    pub fn commits(&self, opts: &CommitsOptions) -> Result<CommitList> {
        self.wait(self.ds().commits(opts))
    }
    pub fn commit(&self, reference: &str) -> Result<crate::Commit> {
        self.wait(self.ds().commit(reference))
    }
    pub fn info(&self) -> Result<DatasetInfo> {
        self.wait(self.ds().info())
    }
    pub fn stats(&self, at: Option<At>) -> Result<Value> {
        self.wait(self.ds().stats(at))
    }
    /// Typed form of [`Self::stats`].
    pub fn stats_typed(&self, at: Option<At>) -> Result<DatasetStats> {
        self.wait(self.ds().stats_typed(at))
    }
    pub fn schema(&self, at: Option<At>) -> Result<Value> {
        self.wait(self.ds().schema(at))
    }
    /// Typed form of [`Self::schema`].
    pub fn schema_typed(&self, at: Option<At>) -> Result<SchemaSummary> {
        self.wait(self.ds().schema_typed(at))
    }
    pub fn backups(&self) -> Result<Value> {
        self.wait(self.ds().backups())
    }
    /// Typed form of [`Self::backups`].
    pub fn backups_typed(&self) -> Result<BackupList> {
        self.wait(self.ds().backups_typed())
    }
    pub fn backup_nquads(&self) -> Result<Task> {
        self.wait(self.ds().backup_nquads())
    }
}

/// The blocking form of [`crate::UpdateBatch`].
#[derive(Clone, Debug)]
pub struct UpdateBatch {
    inner: crate::UpdateBatch,
    rt: Arc<Runtime>,
}

impl UpdateBatch {
    /// Limit the assembled UTF-8 body, including declarations and separators.
    pub fn max_request_bytes(self, limit: usize) -> Self {
        Self {
            inner: self.inner.max_request_bytes(limit),
            rt: self.rt,
        }
    }

    pub fn update(self, update: &str) -> Self {
        UpdateBatch {
            inner: self.inner.update(update),
            rt: self.rt,
        }
    }
    pub fn insert<'a>(self, quads: impl IntoIterator<Item = &'a Quad>) -> Self {
        UpdateBatch {
            inner: self.inner.insert(quads),
            rt: self.rt,
        }
    }
    pub fn delete<'a>(self, quads: impl IntoIterator<Item = &'a Quad>) -> Self {
        UpdateBatch {
            inner: self.inner.delete(quads),
            rt: self.rt,
        }
    }
    pub fn options(self, options: UpdateOptions) -> Self {
        UpdateBatch {
            inner: self.inner.options(options),
            rt: self.rt,
        }
    }
    pub fn to_sparql(&self) -> &str {
        self.inner.to_sparql()
    }
    pub fn commit(self) -> Result<Receipt> {
        self.rt.block_on(self.inner.commit())
    }
}

/// The blocking form of [`crate::QueryResults`].
#[derive(Debug)]
pub enum QueryResults {
    Solutions(Solutions),
    Boolean(bool, ResponseMeta),
    Graph(Triples),
}

impl QueryResults {
    fn wrap(r: crate::QueryResults, rt: &Arc<Runtime>) -> QueryResults {
        match r {
            crate::QueryResults::Solutions(s) => QueryResults::Solutions(Solutions {
                inner: s,
                rt: rt.clone(),
            }),
            crate::QueryResults::Boolean(b, m) => QueryResults::Boolean(b, m),
            crate::QueryResults::Graph(t) => QueryResults::Graph(Triples {
                inner: t,
                rt: rt.clone(),
            }),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            QueryResults::Solutions(_) => "solutions",
            QueryResults::Boolean(..) => "a boolean",
            QueryResults::Graph(_) => "a graph",
        }
    }

    pub fn meta(&self) -> &ResponseMeta {
        match self {
            QueryResults::Solutions(s) => s.meta(),
            QueryResults::Boolean(_, m) => m,
            QueryResults::Graph(t) => t.meta(),
        }
    }

    pub fn into_solutions(self) -> Result<Solutions> {
        match self {
            QueryResults::Solutions(s) => Ok(s),
            o => Err(Error::UnexpectedResults {
                expected: "solutions",
                got: o.kind(),
            }),
        }
    }

    pub fn into_boolean(self) -> Result<bool> {
        match self {
            QueryResults::Boolean(b, _) => Ok(b),
            o => Err(Error::UnexpectedResults {
                expected: "a boolean",
                got: o.kind(),
            }),
        }
    }

    pub fn into_graph(self) -> Result<Triples> {
        match self {
            QueryResults::Graph(t) => Ok(t),
            o => Err(Error::UnexpectedResults {
                expected: "a graph",
                got: o.kind(),
            }),
        }
    }
}

/// Solutions as an `Iterator`.
#[derive(Debug)]
pub struct Solutions {
    inner: crate::Solutions,
    rt: Arc<Runtime>,
}

impl Solutions {
    pub fn variables(&self) -> &[Variable] {
        self.inner.variables()
    }
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}

impl Iterator for Solutions {
    type Item = Result<QuerySolution>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rt.block_on(self.inner.next())
    }
}

/// Triples as an `Iterator`.
#[derive(Debug)]
pub struct Triples {
    inner: crate::Triples,
    rt: Arc<Runtime>,
}

impl Triples {
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}

impl Iterator for Triples {
    type Item = Result<Triple>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rt.block_on(self.inner.next())
    }
}

/// Quads as an `Iterator`.
#[derive(Debug)]
pub struct Quads {
    inner: crate::Quads,
    rt: Arc<Runtime>,
}

impl Quads {
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}

impl Iterator for Quads {
    type Item = Result<Quad>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rt.block_on(self.inner.next())
    }
}

/// The same live output window as the asynchronous cursor.
pub struct BoundedCursor<T> {
    inner: crate::BoundedCursor<T>,
    rt: Arc<Runtime>,
}

impl<T> BoundedCursor<T> {
    pub fn detach_term(
        &mut self,
        term: &oxrdf::Term,
    ) -> std::result::Result<crate::CursorStep<oxrdf::Term>, crate::CursorError> {
        self.inner.detach_term(term)
    }
    pub fn detach_bytes(
        &mut self,
        bytes: &[u8],
    ) -> std::result::Result<crate::CursorStep<Vec<u8>>, crate::CursorError> {
        self.inner.detach_bytes(bytes)
    }
    pub fn pull(&mut self) -> std::result::Result<crate::CursorStep<T>, crate::CursorError> {
        self.rt.block_on(self.inner.pull())
    }
    pub fn collect_page(
        &mut self,
    ) -> std::result::Result<Vec<crate::Detached<T>>, crate::CursorError> {
        self.rt.block_on(self.inner.collect_page())
    }
    pub fn close(&mut self) {
        self.inner.close();
    }
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
    pub fn retained(&self) -> (usize, usize) {
        self.inner.retained()
    }
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}
impl BoundedCursor<QuerySolution> {
    pub fn variables(&self) -> &[Variable] {
        self.inner.variables()
    }
}

macro_rules! bounded {
    ($source:ty, $item:ty) => {
        impl $source {
            pub fn close(self) {
                drop(self);
            }
            pub fn bounded(self, limits: crate::CursorLimits) -> Result<BoundedCursor<$item>> {
                Ok(BoundedCursor {
                    inner: self.inner.bounded(limits)?,
                    rt: self.rt,
                })
            }
        }
    };
}
bounded!(Solutions, QuerySolution);
bounded!(Triples, Triple);
bounded!(Quads, Quad);

impl Client {
    pub fn wait_for_task_with(
        &self,
        id: &str,
        opts: &crate::WaitOptions,
        progress: impl FnMut(&Task),
    ) -> Result<crate::Observation<Task>> {
        self.wait(self.inner.wait_for_task_with(id, opts, progress))
    }
}

impl Dataset {
    pub fn compact(&self) -> Result<Task> {
        self.wait(self.ds().compact())
    }
    pub fn index_status(&self, index: &crate::Index) -> Result<crate::IndexStatus> {
        self.wait(self.ds().index_status(index))
    }
    pub fn wait_for_index(
        &self,
        index: &crate::Index,
        opts: &crate::WaitOptions,
        progress: impl FnMut(&crate::IndexStatus),
    ) -> Result<crate::Observation<crate::IndexStatus>> {
        self.wait(self.ds().wait_for_index(index, opts, progress))
    }
}

/// Defines blocking forms that wait for the async methods of the same name.
macro_rules! mirror {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $ok:ty;)*) => {
        impl Dataset {
            $(
                #[doc = concat!("Waits for [`crate::Dataset::", stringify!($name), "`].")]
                pub fn $name(&self, $($arg: $ty),*) -> Result<$ok> {
                    self.wait(self.ds().$name($($arg),*))
                }
            )*
        }
    };
}

mirror! {
    fn changes(options: &ChangesOptions) -> ChangeFeed;
    fn clone_dataset(body: &CloneRequest, options: &AdminOptions) -> Task;
    fn update_branch(name: &str, body: &BranchPatch, options: &AdminOptions) -> Branch;
    fn update_branch_settings(body: &BranchSettings, options: &AdminOptions) -> BranchSettings;
    fn preview_merge(source: &str, options: &MergePreviewOptions) -> MergeResult;
    fn merge(body: &MergeRequest, options: &AdminOptions) -> MergeResult;
    fn merge_async(body: &MergeRequest, options: &AdminOptions) -> Task;
    fn preview_cherry_pick(source: &str, commit: &str, branch: Option<&str>, options: &PickPreviewOptions) -> MergeResult;
    fn cherry_pick(source: &str, commit: &str, branch: Option<&str>, body: &PickRequest, options: &AdminOptions) -> MergeResult;
    fn cherry_pick_async(source: &str, commit: &str, branch: Option<&str>, body: &PickRequest, options: &AdminOptions) -> Task;
    fn preview_revert(commit: &str, branch: Option<&str>, options: &PickPreviewOptions) -> MergeResult;
    fn revert(commit: &str, branch: Option<&str>, body: &PickRequest, options: &AdminOptions) -> MergeResult;
    fn revert_async(commit: &str, branch: Option<&str>, body: &PickRequest, options: &AdminOptions) -> Task;
    fn text_search(query: &str, options: &TextSearchOptions) -> TextHits;
    fn link_entities(body: &LinkEntitiesRequest, options: &AdminOptions) -> LinkEntitiesResult;
    fn recall(body: &RecallRequest, options: &AdminOptions) -> RecallResult;
    fn text_index(options: &AdminOptions) -> TextStatus;
    fn configure_text_index(body: &TextConfig, options: &AdminOptions) -> Task;
    fn delete_text_index(options: &AdminOptions) -> ();
    fn rebuild_text_index(options: &AdminOptions) -> Task;
    fn vector_indexes(options: &AdminOptions) -> VectorStatus;
    fn vector_index(name: &str, options: &AdminOptions) -> VectorIndexStatus;
    fn put_vector_index(name: &str, body: &VectorIndexConfig, options: &AdminOptions) -> VectorIndexCreated;
    fn delete_vector_index(name: &str, options: &AdminOptions) -> ();
    fn rebuild_vector_index(name: &str, options: &AdminOptions) -> Task;
    fn reasoning_status(options: &AdminOptions) -> Option<ReasoningStatus>;
    fn reason(body: &ReasonRequest, options: &AdminOptions) -> Task;
    fn clear_inferences(options: &AdminOptions) -> u64;
    fn set_auto_reasoning(body: &AutoReasonRequest, options: &AdminOptions) -> Option<ReasoningStatus>;
    fn clear_auto_reasoning(options: &AdminOptions) -> Option<ReasoningStatus>;
    fn query_reasoning(options: &AdminOptions) -> QueryReasoningSetting;
    fn set_query_reasoning(body: &QueryReasoningSetting, options: &AdminOptions) -> QueryReasoningSetting;
    fn clear_query_reasoning(options: &AdminOptions) -> QueryReasoningSetting;
    fn explain_inference(body: &InferenceExplainRequest, options: &AdminOptions) -> Explanation;
    fn rdfs(options: &AdminOptions) -> RdfsStatus;
    fn set_rdfs(body: &RdfsRequest, options: &AdminOptions) -> RdfsStatus;
    fn clear_rdfs(options: &AdminOptions) -> RdfsStatus;
    fn shacl(shapes: RdfBody, options: &ValidationOptions) -> ShaclReport;
    fn shacl_stored(shapes: &str, options: &ValidationOptions) -> ShaclReport;
    fn shex(body: &ShexRequest, options: &ValidationOptions) -> ShexReport;
    fn shex_guard(map: &str, options: &ValidationOptions) -> ShexReport;
    fn write_validation(options: &AdminOptions) -> ValidationStatus;
    fn set_write_validation(body: &ValidationConfigRequest, options: &AdminOptions) -> ValidationStatus;
    fn clear_write_validation(options: &AdminOptions) -> ();
    fn settings(options: &AdminOptions) -> DatasetSettings;
    fn settings_kind(kind: &str, options: &SettingsOptions) -> SettingsKind;
    fn put_settings(kind: &str, document: &Value, options: &SettingsOptions) -> SettingsKind;
    fn patch_settings(kind: &str, document: &Value, options: &SettingsOptions) -> SettingsKind;
    fn reset_settings(kind: &str, field: Option<&str>, options: &SettingsOptions) -> SettingsKind;
    fn quota(options: &AdminOptions) -> DatasetQuota;
    fn set_quota(body: &QuotaRequest, options: &AdminOptions) -> DatasetQuota;
    fn clear_quota(options: &AdminOptions) -> DatasetQuota;
    fn compaction(options: &AdminOptions) -> CompactionStatus;
    fn set_compaction(body: &CompactionPolicy, options: &AdminOptions) -> CompactionStatus;
    fn clear_compaction(options: &AdminOptions) -> CompactionStatus;
    fn tiering(options: &AdminOptions) -> TieringStatus;
    fn submit_job(body: &JobSubmission, options: &AdminOptions) -> JobSubmitted;
    fn jobs(options: &JobsOptions) -> JobRuns;
    fn job(run: &str, options: &AdminOptions) -> JobRun;
    fn claim_job(body: &JobClaim, options: &AdminOptions) -> Option<JobClaimed>;
    fn renew_job(run: &str, token: &LeaseToken, body: &JobRenew, options: &AdminOptions) -> JobRenewed;
    fn publish_job(run: &str, token: &LeaseToken, body: &JobPublish, options: &AdminOptions) -> JobPublished;
    fn fail_job(run: &str, token: &LeaseToken, body: &JobFailure, options: &AdminOptions) -> JobRun;
    fn cancel_job(run: &str, options: &AdminOptions) -> JobRun;
    fn retry_job(run: &str, idempotency_key: &str, options: &AdminOptions) -> JobSubmitted;
    fn recover_jobs(resume: &[String], options: &AdminOptions) -> JobRecovery;
    fn job_deliveries(options: &JobDeliveriesOptions) -> Vec<JobDelivery>;
    fn resolve_job_delivery(id: &str, discard: bool, options: &AdminOptions) -> JobDelivery;
    fn recurring_jobs(options: &AdminOptions) -> Vec<RecurringJob>;
    fn put_recurring_job(name: &str, definition: &RecurringJobDefinition, options: &AdminOptions) -> RecurringJob;
    fn pause_recurring_job(name: &str, paused: bool, options: &AdminOptions) -> RecurringJob;
    fn delete_recurring_job(name: &str, options: &AdminOptions) -> ();
    fn graphrag(options: &GraphragOptions) -> GraphragStatus;
    fn build_graphrag(confirm: bool, options: &GraphragOptions) -> Task;
    fn refresh_graphrag(confirm: bool, options: &GraphragOptions) -> Task;
    fn confirm_graphrag(task: &str, confirm: bool, options: &GraphragOptions) -> ();
    fn migrate_graphrag(options: &AdminOptions) -> GraphragMigration;
    fn graphrag_communities(options: &GraphragOptions) -> GraphragCommunities;
    fn graphrag_community(iri: &str, options: &GraphragOptions) -> GraphragCommunity;
    fn graphrag_memberships(nodes: &[String], level: Option<u32>, options: &GraphragOptions) -> GraphragMemberships;
    fn review_graphrag_report(body: &ReportReview, options: &GraphragOptions) -> ReportReviewed;
    fn change_requests(options: &ChangeRequestsOptions) -> ChangeRequestList;
    fn change_request(id: &str, options: &AdminOptions) -> ChangeRequest;
    fn create_change_request(body: &ChangeRequestCreate, options: &AdminOptions) -> ChangeRequest;
    fn update_change_request(id: &str, body: &ChangeRequestPatch, options: &AdminOptions) -> ChangeRequest;
    fn review_change_request(id: &str, body: &ChangeRequestReview, options: &AdminOptions) -> ChangeRequest;
    fn preview_change_request_merge(id: &str, body: &ChangeRequestMerge, changes: Option<u32>, options: &AdminOptions) -> MergeResult;
    fn merge_change_request(id: &str, body: &ChangeRequestMerge, options: &AdminOptions) -> MergeResult;
    fn merge_requests(options: &AdminOptions) -> Vec<MergeProposalSummary>;
    fn merge_request(id: &str, options: &AdminOptions) -> MergeProposal;
    fn create_merge_request(body: &MergeProposalCreate, options: &AdminOptions) -> MergeProposal;
    fn update_merge_request(id: &str, revision: u64, status: &str, options: &AdminOptions) -> MergeProposal;
    fn review_merge_request(id: &str, body: &MergeProposalReview, options: &AdminOptions) -> MergeProposal;
    fn publish_merge_request(id: &str, body: &MergeProposalPublish, options: &AdminOptions) -> MergeResult;
    fn retention(options: &AdminOptions) -> RetentionStatus;
    fn set_retention(body: &RetentionRequest, options: &AdminOptions) -> RetentionStatus;
}

impl Dataset {
    /// Waits for [`crate::Dataset::changes_stream`].
    pub fn changes_stream(&self, options: &ChangesOptions) -> Result<ChangeStream> {
        Ok(ChangeStream {
            inner: self.wait(self.ds().changes_stream(options))?,
            rt: self.rt.clone(),
        })
    }

    /// Waits for [`crate::Dataset::changes_patch`].
    pub fn changes_patch(
        &self,
        options: &ChangesOptions,
        format: PatchFormat,
    ) -> Result<ChangePatches> {
        Ok(ChangePatches {
            inner: self.wait(self.ds().changes_patch(options, format))?,
            rt: self.rt.clone(),
        })
    }
}

/// The commits of a change feed as an `Iterator`, which blocks until the next one.
#[derive(Debug)]
pub struct ChangeStream {
    inner: crate::ChangeStream,
    rt: Arc<Runtime>,
}

impl ChangeStream {
    /// The commit to continue after, as [`crate::ChangeStream::position`] has it.
    pub fn position(&self) -> Option<u64> {
        self.inner.position()
    }
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}

impl Iterator for ChangeStream {
    type Item = Result<ChangeFeedCommitsItem>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rt.block_on(self.inner.next())
    }
}

/// The bytes of a page of RDF Patches as an `Iterator` of chunks.
#[derive(Debug)]
pub struct ChangePatches {
    inner: crate::ChangePatches,
    rt: Arc<Runtime>,
}

impl ChangePatches {
    /// The commit to continue after, as [`crate::ChangePatches::position`] has it.
    pub fn position(&self) -> Option<u64> {
        self.inner.position()
    }
    pub fn format(&self) -> PatchFormat {
        self.inner.format()
    }
    pub fn meta(&self) -> &ResponseMeta {
        self.inner.meta()
    }
}

impl Iterator for ChangePatches {
    type Item = Result<Bytes>;
    fn next(&mut self) -> Option<Self::Item> {
        self.rt.block_on(self.inner.next())
    }
}

/// The blocking form of [`ontology::Ontology`].
pub struct Ontology<'a>(&'a Client);

impl Ontology<'_> {
    pub fn search(
        &self,
        dataset: &str,
        query: &ontology::SearchRequest,
    ) -> Result<ontology::SearchResponse> {
        self.0.wait(self.0.inner.ontology().search(dataset, query))
    }
    pub fn search_with(
        &self,
        dataset: &str,
        query: &ontology::SearchRequest,
        options: &AdminOptions,
    ) -> Result<ontology::SearchResponse> {
        let ontology = self.0.inner.ontology();
        self.0.wait(ontology.search_with(dataset, query, options))
    }
    pub fn diff(
        &self,
        dataset: &str,
        query: &ontology::DiffRequest,
    ) -> Result<ontology::DiffResponse> {
        self.0.wait(self.0.inner.ontology().diff(dataset, query))
    }
    pub fn classify(
        &self,
        dataset: &str,
        query: &ontology::ClassifyRequest,
    ) -> Result<ontology::OntologyClassification> {
        self.0
            .wait(self.0.inner.ontology().classify(dataset, query))
    }
    pub fn justify(
        &self,
        dataset: &str,
        query: &ontology::JustifyRequest,
    ) -> Result<ontology::JustificationReport> {
        self.0.wait(self.0.inner.ontology().justify(dataset, query))
    }
    pub fn module(
        &self,
        dataset: &str,
        query: &ontology::ModuleRequest,
    ) -> Result<ontology::ModuleResponse> {
        self.0.wait(self.0.inner.ontology().module(dataset, query))
    }
}
