//! Typed text search, entity search and the administration of text and vector indexes.

use crate::admin_types::{
    LinkEntitiesRequest, LinkEntitiesResult, RecallRequest, RecallResult, TextConfig, TextHits,
    TextStatus, VectorIndexConfig, VectorIndexCreated, VectorIndexStatus, VectorStatus,
};
use crate::client::{CallOptions, call_options};
use crate::error::Result;
use crate::operations::json_body;
use crate::{AdminOptions, Dataset, Task, routes};
use oxrdf::NamedNode;

/// Selectors and controls of a full-text search.
#[derive(Clone, Debug, Default)]
pub struct TextSearchOptions {
    predicates: Vec<NamedNode>,
    lang: Option<String>,
    graph: Option<NamedNode>,
    limit: Option<u32>,
    highlight: Option<bool>,
    call: CallOptions,
}

impl TextSearchOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Add a predicate whose literals are searched. Every indexed predicate is searched
    /// when none is given.
    pub fn predicate(mut self, predicate: impl Into<NamedNode>) -> Self {
        self.predicates.push(predicate.into());
        self
    }
    /// Search only literals with this language tag.
    pub fn lang(mut self, tag: impl Into<String>) -> Self {
        self.lang = Some(tag.into());
        self
    }
    /// Search a named graph instead of the default graph.
    pub fn graph(mut self, graph: impl Into<NamedNode>) -> Self {
        self.graph = Some(graph.into());
        self
    }
    /// The most hits.
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
    /// Mark the matches in the text of each hit.
    pub fn highlight(mut self, on: bool) -> Self {
        self.highlight = Some(on);
        self
    }
}
call_options!(TextSearchOptions);

impl Dataset {
    /// Full-text search over the indexed literals (`GET /api/v1/datasets/{ds}/search/text`).
    pub async fn text_search(&self, query: &str, options: &TextSearchOptions) -> Result<TextHits> {
        let mut request = self.admin(&routes::TEXT_SEARCH, &[], &options.call)?;
        request.param("q", query);
        for predicate in &options.predicates {
            request.param("predicate", predicate.as_str());
        }
        if let Some(lang) = &options.lang {
            request.param("lang", lang.clone());
        }
        if let Some(graph) = &options.graph {
            request.param("graph", graph.as_str());
        }
        if let Some(limit) = options.limit {
            request.param("limit", limit.to_string());
        }
        if let Some(highlight) = options.highlight {
            request.param("highlight", highlight.to_string());
        }
        self.admin_send(request).await
    }

    /// Rank the entities each mention may name (`POST /api/v1/datasets/{ds}/memory/link`). The search is a
    /// read, so the client retries it as one.
    pub async fn link_entities(
        &self,
        body: &LinkEntitiesRequest,
        options: &AdminOptions,
    ) -> Result<LinkEntitiesResult> {
        let mut request = self.admin(&routes::LINK_ENTITIES, &[], &options.call)?;
        request.safe = true;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Recall the facts around a question or seed entities (`POST /api/v1/datasets/{ds}/memory/recall`), found by
    /// text and vector search. It is a read.
    pub async fn recall(
        &self,
        body: &RecallRequest,
        options: &AdminOptions,
    ) -> Result<RecallResult> {
        let mut request = self.admin(&routes::RECALL, &[], &options.call)?;
        request.safe = true;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// The state of the full-text index (`GET /api/v1/datasets/{ds}/indexes/text`).
    pub async fn text_index(&self, options: &AdminOptions) -> Result<TextStatus> {
        self.admin_call(&routes::TEXT_STATUS, &[], &options.call)
            .await
    }

    /// Enable or reconfigure the full-text index and start building it.
    pub async fn configure_text_index(
        &self,
        body: &TextConfig,
        options: &AdminOptions,
    ) -> Result<Task> {
        let mut request = self.admin(&routes::PUT_TEXT, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Disable the full-text index and remove its files.
    pub async fn delete_text_index(&self, options: &AdminOptions) -> Result<()> {
        self.admin_empty(&routes::DELETE_TEXT, &[], &options.call)
            .await
    }

    /// Start rebuilding the full-text index with its configuration.
    pub async fn rebuild_text_index(&self, options: &AdminOptions) -> Result<Task> {
        self.admin_call(&routes::REBUILD_TEXT, &[], &options.call)
            .await
    }

    /// The dataset's vector indexes and the memory they use (`GET /api/v1/datasets/{ds}/indexes/vector`).
    pub async fn vector_indexes(&self, options: &AdminOptions) -> Result<VectorStatus> {
        self.admin_call(&routes::LIST_VECTORS, &[], &options.call)
            .await
    }

    /// One vector index.
    pub async fn vector_index(
        &self,
        name: &str,
        options: &AdminOptions,
    ) -> Result<VectorIndexStatus> {
        self.admin_call(&routes::VECTOR_STATUS, &[("name", name)], &options.call)
            .await
    }

    /// Create or replace a vector index and start building it. The reply holds the index
    /// and the build's task.
    pub async fn put_vector_index(
        &self,
        name: &str,
        body: &VectorIndexConfig,
        options: &AdminOptions,
    ) -> Result<VectorIndexCreated> {
        let mut request = self.admin(&routes::PUT_VECTOR, &[("name", name)], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    pub async fn delete_vector_index(&self, name: &str, options: &AdminOptions) -> Result<()> {
        self.admin_empty(&routes::DELETE_VECTOR, &[("name", name)], &options.call)
            .await
    }

    /// Start rebuilding a vector index with its configuration.
    pub async fn rebuild_vector_index(&self, name: &str, options: &AdminOptions) -> Result<Task> {
        self.admin_call(&routes::REBUILD_VECTOR, &[("name", name)], &options.call)
            .await
    }
}
