//! Versioned server resources and registry previews. Fetches and installations
//! follow the server task to completion. The progress variants report every
//! observed task, including its id for cancellation or later inspection.
//!
//! ```no_run
//! use sparkles_client::{Client, catalog::Search};
//! # async fn example() -> sparkles_client::Result<()> {
//! let client = Client::from_env()?;
//! let catalog = client.catalog();
//! let page = catalog.search_resources(&Search {
//!     q: Some("gene ontology".into()), limit: Some(10), ..Search::default()
//! }).await?;
//! for record in page.resources {
//!     println!("{} {}", record.id, record.title);
//! }
//! # Ok(()) }
//! ```
use crate::client::{Req, read_typed};
use crate::operations::json_body;
use crate::{Client, Commit, Error, Result, Task, WaitOptions, routes};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default)]
pub struct Search {
    pub q: Option<String>,
    pub registry: Option<String>,
    pub license: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceList {
    pub resources: Vec<Resource>,
    pub access: CatalogAccess,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogAccess {
    pub admin: bool,
    pub create: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Source,
    Vocabulary,
    Dataset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resource {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    pub versions: Vec<Version>,
    pub access: Access,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Access {
    pub tier: String,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distributions: Vec<Distribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired: Option<Stamp>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stamp {
    pub at: String,
    pub by: String,
}

impl Resource {
    /// Select an active version, defaulting to the most recently added one.
    pub fn active_version(&self, version: Option<&str>) -> Option<&Version> {
        self.versions
            .iter()
            .rev()
            .find(|v| v.retired.is_none() && version.is_none_or(|s| s == v.version))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum HarvestSource {
    Registry { registry: String },
    Document { kind: String, document: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct HarvestRequest {
    #[serde(flatten)]
    pub source: HarvestSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

impl HarvestRequest {
    pub fn registry(name: impl Into<String>) -> Self {
        Self {
            source: HarvestSource::Registry {
                registry: name.into(),
            },
            query: None,
            limit: None,
            offset: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preview {
    pub candidates: Vec<Candidate>,
    pub inputs: Vec<FileRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub version: Option<String>,
    pub namespace: Option<String>,
    pub distributions: Vec<Distribution>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRule {
    pub files: Vec<String>,
    pub rdf_format: String,
    pub graph: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pin {
    pub resource: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportLock {
    pub format: u32,
    pub kind: String,
    pub root: LockedPin,
    pub imports: Vec<LockedPin>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedPin {
    pub pin: Pin,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub source: Pin,
    pub graph: String,
    pub files: Option<String>,
    pub rdf_format: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    pub kind: String,
    pub format: u32,
    pub inputs: Vec<Input>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prefixes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub recommended_indexes: BTreeMap<String, String>,
}

impl Recipe {
    /// Replace the named graph with every distribution of one pinned source.
    pub fn single(id: &str, version: &str, graph: impl Into<String>) -> Self {
        Self {
            kind: "recipe".into(),
            format: 1,
            inputs: vec![Input {
                source: Pin {
                    resource: id.into(),
                    version: version.into(),
                },
                graph: graph.into(),
                files: None,
                rdf_format: None,
            }],
            prefixes: BTreeMap::new(),
            recommended_indexes: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub kind: String,
    pub format: u32,
    pub files: Vec<PlannedFile>,
    pub prefixes: BTreeMap<String, String>,
    pub recommended_indexes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedFile {
    pub graph: String,
    pub source: Pin,
    pub url: String,
    pub rdf_format: String,
    pub sha256: String,
    pub byte_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchResult {
    pub resource: String,
    pub version: String,
    pub files: Vec<FetchedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedFile {
    pub url: String,
    pub sha256: String,
    pub byte_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadResult {
    pub receipt: LoadReceipt,
    pub manifest: Manifest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadReceipt {
    pub dataset_id: String,
    pub committed: bool,
    pub commit: Commit,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub kind: String,
    pub format: u32,
    pub id: String,
    pub dataset_id: String,
    pub recipe: Recipe,
    pub plan: Plan,
    pub reloaded_from: Option<u64>,
    pub by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub phase: String,
    pub resource: String,
    pub version: String,
    pub source: usize,
    pub sources: usize,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub resumed_from: Option<u64>,
    pub reused: bool,
}

impl Task {
    pub fn catalog_progress(&self) -> Option<Progress> {
        serde_json::from_value(self.detail.as_ref()?.get("progress")?.clone()).ok()
    }
}

/// The catalog on one server.
#[derive(Clone, Copy)]
pub struct Catalog<'a>(&'a Client, Option<&'a WaitOptions>);

impl Client {
    pub fn catalog(&self) -> Catalog<'_> {
        Catalog(self, None)
    }
}

impl<'a> Catalog<'a> {
    /// Bound fetch, load and install calls, including submission and all polls.
    /// Ending the wait does not cancel a task on the server. By default the
    /// client timeout (or six hours) covers each transfer, with 150 ms polls.
    pub fn with_wait(mut self, options: &'a WaitOptions) -> Self {
        self.1 = Some(options);
        self
    }

    pub async fn list_resources(&self) -> Result<ResourceList> {
        self.search_resources(&Search::default()).await
    }

    pub async fn search_resources(&self, filter: &Search) -> Result<ResourceList> {
        let mut req = self.0.op_req(&routes::LIST_RESOURCES, &[])?;
        for (key, value) in [
            ("q", &filter.q),
            ("registry", &filter.registry),
            ("license", &filter.license),
        ] {
            if let Some(value) = value {
                req.param(key, value);
            }
        }
        for (key, value) in [("limit", filter.limit), ("offset", filter.offset)] {
            if let Some(value) = value {
                req.param(key, value.to_string());
            }
        }
        read_typed(self.0.send(req).await?).await
    }

    pub async fn get_resource(&self, id: &str) -> Result<Resource> {
        let req = self.0.op_req(&routes::GET_RESOURCE, &[("id", id)])?;
        read_typed(self.0.send(req).await?).await
    }

    pub async fn list_sources(&self) -> Result<ResourceList> {
        let mut req = self.0.op_req(&routes::LIST_SOURCES, &[])?;
        req.param("registries", "true");
        read_typed(self.0.send(req).await?).await
    }

    pub async fn harvest_sources(&self, request: &HarvestRequest) -> Result<Preview> {
        let mut req = self.0.op_req(&routes::HARVEST_SOURCES, &[])?;
        req.body(json_body(request)?);
        read_typed(self.0.send(req).await?).await
    }

    pub async fn plan_load(&self, recipe: &Recipe) -> Result<Plan> {
        let mut req = self.0.op_req(&routes::PLAN_LOAD, &[])?;
        req.body(json_body(recipe)?);
        read_typed(self.0.send(req).await?).await
    }

    pub async fn get_recipe(&self, id: &str, version: &str) -> Result<Recipe> {
        let req = self
            .0
            .op_req(&routes::GET_RECIPE, &[("id", id), ("version", version)])?;
        read_typed(self.0.send(req).await?).await
    }

    /// Read the pinned transitive imports, refusing any hidden dependency.
    pub async fn get_import_lock(&self, id: &str, version: &str) -> Result<ImportLock> {
        let req = self.0.op_req(
            &routes::GET_IMPORT_LOCK,
            &[("id", id), ("version", version)],
        )?;
        read_typed(self.0.send(req).await?).await
    }

    pub async fn fetch_version(&self, id: &str, version: &str) -> Result<FetchResult> {
        self.fetch_version_with_progress(id, version, |_| {}).await
    }

    pub async fn fetch_version_with_progress(
        &self,
        id: &str,
        version: &str,
        progress: impl FnMut(&Task),
    ) -> Result<FetchResult> {
        let req = self
            .0
            .op_req(&routes::FETCH_VERSION, &[("id", id), ("version", version)])?;
        self.run(async { Ok(req) }, progress).await
    }

    pub async fn load_source(&self, dataset: &str, recipe: &Recipe) -> Result<LoadResult> {
        self.load_source_with_progress(dataset, recipe, |_| {})
            .await
    }

    pub async fn load_source_with_progress(
        &self,
        dataset: &str,
        recipe: &Recipe,
        progress: impl FnMut(&Task),
    ) -> Result<LoadResult> {
        self.run(async { self.load_request(dataset, recipe) }, progress)
            .await
    }

    fn load_request(&self, dataset: &str, recipe: &Recipe) -> Result<Req> {
        let mut req = self.0.op_req(&routes::LOAD_SOURCE, &[("ds", dataset)])?;
        req.body(json_body(recipe)?);
        Ok(req)
    }

    /// Install a vocabulary with imports and prefixes, a dataset recipe, or
    /// a single source in the named graph `urn:sparkles-source:{id}`.
    pub async fn install_resource(
        &self,
        dataset: &str,
        id: &str,
        version: &str,
    ) -> Result<LoadResult> {
        self.install_resource_with_progress(dataset, id, version, |_| {})
            .await
    }

    pub async fn install_resource_with_progress(
        &self,
        dataset: &str,
        id: &str,
        version: &str,
        progress: impl FnMut(&Task),
    ) -> Result<LoadResult> {
        let request = async {
            let recipe = match self.get_resource(id).await?.kind {
                Kind::Vocabulary => {
                    return self.0.op_req(
                        &routes::INSTALL_BUNDLE,
                        &[("ds", dataset), ("id", id), ("version", version)],
                    );
                }
                Kind::Source => Recipe::single(id, version, format!("urn:sparkles-source:{id}")),
                Kind::Dataset => self.get_recipe(id, version).await?,
            };
            self.load_request(dataset, &recipe)
        };
        self.run(request, progress).await
    }

    async fn run<T: DeserializeOwned>(
        &self,
        request: impl Future<Output = Result<Req>>,
        progress: impl FnMut(&Task),
    ) -> Result<T> {
        let now = Instant::now();
        let defaults;
        let opts = match self.1 {
            Some(opts) => opts,
            None => {
                let timeout = self
                    .0
                    .inner
                    .timeout
                    .unwrap_or(Duration::from_secs(6 * 3600));
                defaults = WaitOptions {
                    deadline: now
                        .checked_add(timeout)
                        .ok_or_else(|| Error::config("deadline is too large"))?,
                    interval: Duration::from_millis(150),
                    cancel: Default::default(),
                };
                &defaults
            }
        };
        let limit = opts.deadline.saturating_duration_since(now);
        if limit.is_zero() {
            return Err(Error::Deadline(limit));
        }
        tokio::select! {
            biased;
            _ = opts.cancel.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep_until(opts.deadline.into()) => Err(Error::Deadline(limit)),
            result = async { self.submit(request.await?, opts.interval, progress).await } => result,
        }
    }

    async fn submit<T: DeserializeOwned>(
        &self,
        mut req: Req,
        interval: Duration,
        mut progress: impl FnMut(&Task),
    ) -> Result<T> {
        req.param("async", "true");
        let resp = self.0.send(req).await?;
        if resp.response.status() != reqwest::StatusCode::ACCEPTED {
            return read_typed(resp).await;
        }
        let mut task: Task = read_typed(resp).await?;
        loop {
            progress(&task);
            match task.state.as_str() {
                "done" => {
                    let result = task
                        .detail
                        .as_mut()
                        .and_then(|d| d.get_mut("result"))
                        .ok_or_else(|| Error::parse("catalog task", "missing result"))?
                        .take();
                    return serde_json::from_value(result)
                        .map_err(|e| Error::parse("catalog task result", e));
                }
                "cancelled" => return Err(Error::Cancelled),
                "failed" => return Err(task_failure(task)),
                "queued" | "running" => {}
                other => return Err(Error::parse("catalog task state", other)),
            }
            tokio::time::sleep(interval).await;
            task = self.0.task(&task.id).await?;
        }
    }
}

fn task_failure(mut task: Task) -> Error {
    let body = task
        .detail
        .as_mut()
        .and_then(|d| d.get_mut("error"))
        .map(Value::take)
        .unwrap_or_default();
    let status = body["status"]
        .as_u64()
        .and_then(|s| u16::try_from(s).ok())
        .and_then(|s| reqwest::StatusCode::from_u16(s).ok())
        .unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    Error::Status(crate::client::diagnostic(
        status,
        "GET".into(),
        format!("/api/v1/server/tasks/{}", task.id),
        body,
        || task.message.unwrap_or_else(|| "catalog task failed".into()),
    ))
}

#[test]
fn registry_request_omits_unspecified_filters() {
    assert_eq!(
        serde_json::to_value(HarvestRequest::registry("obo")).unwrap(),
        serde_json::json!({"registry":"obo"})
    );
}

#[test]
fn task_errors_preserve_status_diagnostics_without_authorizing_replay() {
    use crate::StatusCause;
    use serde_json::json;
    for (mut body, cause) in [
        (json!({"code":"timeout"}), StatusCause::Timeout),
        (json!({"status":408}), StatusCause::Timeout),
        (json!({"code":"cancelled"}), StatusCause::Cancelled),
        (json!({"code":"writer-busy"}), StatusCause::Busy),
        (
            json!({"budget":"memory","limit":"42","requested":55}),
            StatusCause::Budget {
                kind: "memory".into(),
                limit: 42,
                requested: 55,
            },
        ),
        (json!({"code":"other"}), StatusCause::Other),
    ] {
        body["writeOutcome"] = json!("unknown");
        body["requestId"] = json!("abc");
        body["line"] = json!("5");
        body["column"] = json!(7);
        body["detail"] = json!("explanation");
        body["error"] = json!("failed");
        body["retryable"] = json!(true);
        let task = serde_json::from_value(json!({
            "id":"1", "kind":"source-load", "dataset":"ds", "state":"failed",
            "startedAt":"now", "cancellable":false, "detail":{"error":body}
        }))
        .unwrap();
        let Error::Status(error) = task_failure(task) else {
            panic!("expected status")
        };
        assert_eq!(error.cause, cause);
        assert_eq!(error.write_outcome.as_deref(), Some("unknown"));
        assert_eq!(error.request_id.as_deref(), Some("abc"));
        assert_eq!((error.line, error.column), (Some(5), Some(7)));
        assert_eq!(error.detail.as_deref(), Some("explanation"));
        assert_eq!(error.message, "failed");
        assert_eq!(error.body, body);
        assert!(!error.retryable);
    }
}
