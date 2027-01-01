//! Read-only ontology operations. Dataset names may include a branch, such as
//! `books@review`. Import selection only reads local graphs and classification
//! has no publication target.
//!
//! ```no_run
//! use sparkles_client::{Client, ontology::SearchRequest};
//! # async fn run() -> sparkles_client::Result<()> {
//! let client = Client::new("http://localhost:3030")?;
//! let page = client.ontology().search("books", &SearchRequest::new("Author")).await?;
//! for hit in page.results {
//!     println!("{}", hit.iri);
//! }
//! # Ok(()) }
//! ```

use crate::admin_types::{AnalysisInputs, DiagnosticFindingEvidenceValue, RdfTerm};
pub use crate::admin_types::{JustificationReport, OntologyClassification};
use crate::client::Req;
use crate::operations::json_body;
use crate::{AdminOptions, At, Client, Result, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Strict,
    Lenient,
}

/// The default graph is used when `graph` is empty. When enabled, imports
/// resolve to graphs already in the dataset.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Source {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub graph: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imports: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
}

impl Source {
    fn apply(&self, request: &mut Req) {
        for graph in &self.graph {
            request.param("graph", graph);
        }
        if let Some(imports) = self.imports {
            request.param("imports", imports.to_string());
        }
        if let Some(mode) = self.mode {
            request.param(
                "mode",
                match mode {
                    Mode::Strict => "strict",
                    Mode::Lenient => "lenient",
                },
            );
        }
    }
}

/// Entity search with optional language and kind preferences.
#[derive(Clone, Debug, Default)]
pub struct SearchRequest {
    pub q: String,
    pub source: Source,
    pub at: Option<At>,
    pub inferences: Option<bool>,
    pub kind: Vec<String>,
    pub lang: Vec<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub fuzzy: Option<bool>,
    pub definitions: Option<bool>,
}

impl SearchRequest {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            q: query.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub dataset: String,
    pub commit: u64,
    pub graphs: Vec<String>,
    pub query: String,
    pub results: Vec<SearchHit>,
    pub limit: u32,
    pub offset: u32,
    pub more: bool,
    pub next: Option<u32>,
    pub index: String,
    pub inferences: Option<SearchInferences>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchInferences {
    pub included: bool,
    pub graph: Option<String>,
    pub profile: Option<String>,
    pub reason: Option<String>,
    pub stale: Option<bool>,
    pub commits_since: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub r#type: String,
    pub iri: String,
    pub kinds: Vec<String>,
    pub label: Option<String>,
    pub label_lang: Option<String>,
    pub short_form: Option<String>,
    pub deprecated: bool,
    pub r#match: SearchMatch,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SearchMatch {
    pub field: String,
    pub text: String,
    pub property: Option<String>,
    pub lang: Option<String>,
    pub kind: String,
    pub distance: u32,
    pub tier: u32,
    /// Matched ranges in UTF-16 code units.
    pub highlight: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Expansion {
    Cautious,
    Eager,
}

/// Run the built-in classifier and return the JSON taxonomy.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifyRequest {
    #[serde(flatten)]
    pub source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assertions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub el_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expansion: Option<Expansion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct DiffRequest {
    pub from: At,
    pub to: Option<At>,
    pub source: Source,
    pub from_branch: Option<String>,
    pub to_branch: Option<String>,
    pub assertions: Option<bool>,
    pub semantic: Option<bool>,
    pub entity: Option<String>,
    pub limit: Option<u32>,
}

impl DiffRequest {
    /// Compare a revision with the head by default.
    pub fn new(from: impl Into<At>) -> Self {
        Self {
            from: from.into(),
            to: None,
            source: Source::default(),
            from_branch: None,
            to_branch: None,
            assertions: None,
            semantic: None,
            entity: None,
            limit: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffResponse {
    pub dataset: String,
    pub from: u64,
    pub to: u64,
    pub from_branch: String,
    pub to_branch: String,
    pub graphs: Vec<String>,
    pub mode: Mode,
    pub assertions: bool,
    pub added_count: u64,
    pub removed_count: u64,
    pub added: Vec<RenderedAxiom>,
    pub removed: Vec<RenderedAxiom>,
    pub truncated: bool,
    pub method: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RenderedAxiom {
    pub graph: Option<String>,
    pub r#type: String,
    pub ofn: String,
    pub axiom: Axiom,
}

/// The remaining members depend on the axiom type.
#[derive(Clone, Debug, Deserialize)]
pub struct Axiom {
    pub r#type: String,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub check: String,
    pub focus: RdfTerm,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub evidence: BTreeMap<String, DiagnosticFindingEvidenceValue>,
}

/// Exactly one target for a bounded search for minimal supports.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JustifyTarget {
    Class(String),
    Finding(Box<Finding>),
    Classes(AllClasses),
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AllClasses {
    All,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JustifyRequest {
    #[serde(flatten)]
    pub target: JustifyTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<AnalysisInputs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabularies: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geo_default_geometry: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_checks: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_justifications: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_inferred: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
}

impl JustifyRequest {
    pub fn new(target: JustifyTarget) -> Self {
        Self {
            target,
            at: None,
            profile: None,
            rules: None,
            inputs: None,
            vocabularies: None,
            geo_default_geometry: None,
            max_checks: None,
            max_justifications: None,
            max_inferred: None,
            max_memory: None,
            threads: None,
            timeout: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Locality {
    Star,
    Bot,
    Top,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleRequest {
    pub seed: Vec<String>,
    #[serde(flatten)]
    pub source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Locality>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assertions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_axioms: Option<u32>,
}

impl ModuleRequest {
    pub fn new(seed: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            seed: seed.into_iter().map(Into::into).collect(),
            source: Source::default(),
            kind: None,
            annotations: None,
            assertions: None,
            max_axioms: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleResponse {
    pub kind: Locality,
    pub signature: Vec<String>,
    pub unknown: Vec<String>,
    pub logical_axioms: u64,
    pub ontology_axioms: u64,
    pub unmapped: u64,
    pub axioms: Vec<RenderedAxiom>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The ontology operations of a Sparkles server.
pub struct Ontology<'a>(&'a Client);

impl Client {
    pub fn ontology(&self) -> Ontology<'_> {
        Ontology(self)
    }
}

impl Ontology<'_> {
    /// Find matching entities, ranked by labels, synonyms, IRIs and definitions.
    pub async fn search(&self, dataset: &str, query: &SearchRequest) -> Result<SearchResponse> {
        self.search_with(dataset, query, &AdminOptions::default())
            .await
    }

    /// [`Self::search`] with per-call controls. A typeahead cancels the token of a search
    /// when the next key makes it stale. Cancellation and a deadline end the call in the
    /// client, and the server may still finish the work it has started.
    pub async fn search_with(
        &self,
        dataset: &str,
        query: &SearchRequest,
        options: &AdminOptions,
    ) -> Result<SearchResponse> {
        let ds = self.0.dataset(dataset);
        let mut req = ds.admin(&routes::ONTOLOGY_SEARCH, &[], &options.call)?;
        query.source.apply(&mut req);
        req.param("q", &query.q);
        for (key, values) in [("lang", &query.lang), ("kind", &query.kind)] {
            if !values.is_empty() {
                req.param(key, values.join(","));
            }
        }
        for (key, value) in [
            ("at", query.at.as_ref().map(ToString::to_string)),
            ("limit", query.limit.map(|n| n.to_string())),
            ("offset", query.offset.map(|n| n.to_string())),
            ("inferences", query.inferences.map(|v| v.to_string())),
            ("fuzzy", query.fuzzy.map(|v| v.to_string())),
            ("definitions", query.definitions.map(|v| v.to_string())),
        ] {
            if let Some(value) = value {
                req.param(key, value);
            }
        }
        ds.admin_send(req).await
    }

    /// Compare two revisions, optionally across branches.
    pub async fn diff(&self, dataset: &str, query: &DiffRequest) -> Result<DiffResponse> {
        let ds = self.0.dataset(dataset);
        let mut req = ds.admin(&routes::ONTOLOGY_DIFF, &[], &Default::default())?;
        query.source.apply(&mut req);
        req.param("from", query.from.to_string());
        for (key, value) in [
            ("to", query.to.as_ref().map(ToString::to_string)),
            ("fromBranch", query.from_branch.clone()),
            ("toBranch", query.to_branch.clone()),
            ("entity", query.entity.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
            ("assertions", query.assertions.map(|v| v.to_string())),
            ("semantic", query.semantic.map(|v| v.to_string())),
        ] {
            if let Some(value) = value {
                req.param(key, value);
            }
        }
        ds.admin_send(req).await
    }

    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        dataset: &str,
        op: &'static routes::Op,
        body: &impl Serialize,
    ) -> Result<T> {
        let ds = self.0.dataset(dataset);
        let mut req = ds.admin(op, &[], &Default::default())?;
        req.body(json_body(body)?);
        req.safe = true;
        ds.admin_send(req).await
    }

    /// Classify without writing a taxonomy graph.
    pub async fn classify(
        &self,
        dataset: &str,
        query: &ClassifyRequest,
    ) -> Result<OntologyClassification> {
        self.post(dataset, &routes::ONTOLOGY_CLASSIFY, query).await
    }

    /// Explain a finding or unsatisfiable class using the reasoning service.
    pub async fn justify(
        &self,
        dataset: &str,
        query: &JustifyRequest,
    ) -> Result<JustificationReport> {
        self.post(dataset, &routes::JUSTIFY, query).await
    }

    /// Extract the syntactic locality module for a set of entity IRIs.
    pub async fn module(&self, dataset: &str, query: &ModuleRequest) -> Result<ModuleResponse> {
        self.post(dataset, &routes::ONTOLOGY_MODULE, query).await
    }
}
