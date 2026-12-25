//! [`sparkles::agent_memory::host::MemoryHost`] implementation for authenticated
//! MCP/server tool calls ([`Tools`]) and review-inbox redirected writes
//! ([`AssertTools`]).

use super::Reader;
use super::policy::QueueBinding;
use crate::auth::Endpoint;
use crate::mcp::Outcome as McpOutcome;
use crate::mcp::errors::{ErrorContext, ToolError};
use crate::mcp::tools::Tools;
use crate::mcp::update::require_write_access;
use crate::state::Dataset;
use serde_json::Value;
use sparkles::access::{GraphAccess, Preparation};
use sparkles::agent_memory::host::{MemoryDataset, MemoryHost, Outcome, SeedCommunities};
use sparkles::error::Error;
use sparkles::schema::{ObjectKinds, PredicateEntry, SchemaReport};
use sparkles::sparql::QueryOptions;
use sparkles::store::{BoundEvidenceView, Snapshot};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Dataset handle carried across [`MemoryHost`] calls in `sparkles-mcp`, holding both
/// the transport-free [`MemoryDataset`] and the server registry's [`Dataset`].
pub struct McpDataset {
    pub mem: MemoryDataset,
    pub state: Arc<Dataset>,
}

impl McpDataset {
    pub fn from_state(state: Arc<Dataset>) -> Self {
        let mem = match state.main() {
            Some(main) => MemoryDataset::from_branch(
                state.name.clone(),
                state.dataset.clone(),
                main.dataset.clone(),
            ),
            None => MemoryDataset {
                name: state.name.clone(),
                dataset: state.dataset.clone(),
                main: None,
            },
        };
        Self { mem, state }
    }
}

pub(crate) fn from_outcome(out: Outcome) -> McpOutcome {
    match out {
        Outcome::Structured(v) => McpOutcome::Structured(v),
        Outcome::Text(t) => McpOutcome::Text(t),
    }
}

/// [`Tools`] adapter that optionally overrides dataset resolution and pre-publish hooks
/// for review-inbox redirected `assert_facts` calls.
pub(crate) struct AssertTools<'a> {
    pub tools: &'a Tools<'a>,
    pub queue_binding: Option<&'a QueueBinding>,
}

impl MemoryHost for Tools<'_> {
    type Dataset = McpDataset;

    fn memory_dataset<'a>(&self, ds: &'a McpDataset) -> &'a MemoryDataset {
        &ds.mem
    }

    fn max_bytes(&self) -> usize {
        self.cfg().max_bytes
    }

    fn max_timeout_secs(&self) -> f64 {
        self.cfg().max_timeout.as_secs_f64()
    }

    fn request_id(&self) -> &str {
        &self.call.request_id
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        self.call.cancel.clone()
    }

    fn arrived(&self) -> Instant {
        self.call.arrived
    }

    fn branch(&self) -> Option<&str> {
        self.call.principal.branch.as_deref()
    }

    fn timeout(&self, secs: Option<f64>) -> Result<Duration, ToolError> {
        Tools::timeout(self, secs)
    }

    fn deadline(&self, timeout: Duration) -> Instant {
        Tools::deadline(self, timeout)
    }

    fn dataset(&self, name: Option<&str>) -> Result<McpDataset, ToolError> {
        Tools::dataset(self, name).map(McpDataset::from_state)
    }

    fn check_info_endpoint(&self, ds: &McpDataset) -> Result<(), ToolError> {
        self.info_endpoint(&ds.state.name)
    }

    fn info_view(&self, ds: &McpDataset) -> Option<Arc<GraphAccess>> {
        self.call.principal.view(&ds.state.name, Endpoint::Info)
    }

    fn check_write_access(&self, ds: &McpDataset) -> Result<(), ToolError> {
        require_write_access(&self.call.principal, &ds.state.name, Endpoint::Update)
    }

    fn commit_message(&self, arg: Option<&str>) -> Result<Option<Arc<str>>, ToolError> {
        Tools::commit_message(self, arg)
    }

    fn principal_name(&self) -> String {
        let p = &self.call.principal;
        match crate::http::author(p).or_else(|| p.caller().user.map(Into::into)) {
            Some(a) => a.to_string(),
            None => std::env::var("USER").unwrap_or_else(|_| "local".into()),
        }
    }

    fn author(&self) -> Option<Arc<str>> {
        crate::http::author(&self.call.principal)
    }

    fn before_publish(&self) -> Option<sparkles::guard::PublishHook> {
        None
    }

    fn update_options(
        &self,
        ds: &McpDataset,
        deadline: Instant,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<QueryOptions, Error> {
        self.query_options(&ds.state.name, Endpoint::Update, false, deadline, prefixes)
    }

    fn reader(
        &self,
        ds: &McpDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        Tools::reader(self, &ds.state, at_commit, at, reasoning, deadline, ctx)
    }

    fn evidence_view(
        &self,
        ds: &McpDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<BoundEvidenceView, ToolError> {
        Tools::evidence_view(self, &ds.state, at_commit, at, deadline, ctx)
    }

    fn reader_on_evidence(
        &self,
        ds: &McpDataset,
        view: BoundEvidenceView,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        Tools::reader_on_evidence(self, &ds.state, view, reasoning, deadline, ctx)
    }

    fn view_report(
        &self,
        ds: &McpDataset,
        r: &Reader,
        ctx: &ErrorContext,
    ) -> Result<Option<Arc<SchemaReport>>, ToolError> {
        Tools::view_report(self, &ds.state, r, ctx)
    }

    fn entry_objects<'r>(
        &self,
        ds: &McpDataset,
        snap: &Arc<Snapshot>,
        report: &SchemaReport,
        entry: &'r PredicateEntry,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<(Cow<'r, ObjectKinds>, Option<u64>), ToolError> {
        Tools::entry_objects(self, &ds.state, snap, report, entry, deadline, ctx)
    }

    fn preparation_for_query(
        &self,
        opts: &QueryOptions,
        ctx: &ErrorContext,
    ) -> Result<Preparation, ToolError> {
        self.call
            .preparation
            .as_ref()
            .ok_or_else(|| ToolError::internal(&self.call.request_id))?
            .checked_for_query(opts)
            .map_err(|e| ctx.engine(e))
    }

    fn has_agent_graphs(&self, ds: &McpDataset) -> bool {
        !crate::assist::memory_settings(&self.server.state, &ds.state)
            .agent_graphs
            .is_empty()
    }

    fn is_agent_graph(&self, ds: &McpDataset, graph: &str) -> bool {
        crate::assist::memory_settings(&self.server.state, &ds.state).is_agent_graph(graph)
    }

    fn main_reader_for_proposed(
        &self,
        ds: &McpDataset,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Option<Reader>, ToolError> {
        let on_branch = self
            .call
            .principal
            .branch
            .as_deref()
            .is_some_and(|b| b != sparkles::branch::MAIN);
        let Some(main) = ds.state.main().filter(|_| on_branch) else {
            return Ok(None);
        };
        let call = crate::mcp::Call {
            arrived: self.call.arrived,
            cancel: self.call.cancel.clone(),
            request_id: self.call.request_id.clone(),
            principal: self.call.principal.clone().on_branch(None),
            headers: None,
            held: None,
            grant: self.call.grant.clone(),
            preparation: self.call.preparation.clone(),
            stored_writes: self.call.stored_writes,
        };
        // a grant limited to the branch says nothing about main, so nothing is compared
        if !call
            .principal
            .can_at(&main.name, Endpoint::Query, crate::auth::Level::Read)
        {
            return Ok(None);
        }
        let t = Tools {
            server: self.server,
            call: &call,
        };
        // The head of main itself: an ask pins its own branch, and [`Tools::snapshot`]
        // answers with that pin alone. Stored asks keep no review state, so this second
        // state is not part of what their access record has to prove.
        let options = sparkles::history::HistoryOptions {
            cancel: Some(call.cancel.clone()),
            deadline: Some(deadline),
        };
        let snap = self
            .server
            .shared
            .pins
            .resolve(&main, None, &options, &|e| ctx.engine(e))?;
        t.reader_on(&main, snap, Some(false), deadline, ctx)
            .map(Some)
    }

    fn seed_communities(
        &self,
        ds: &McpDataset,
        r: &Reader,
        seeds: &[(usize, String)],
        level: Option<u32>,
        review_policy_iri: Option<&str>,
    ) -> Result<SeedCommunities, Error> {
        let Some(hook) = crate::assist_hooks(&self.server.state).seed_communities else {
            return Ok(SeedCommunities {
                unavailable: Some("off"),
                ..Default::default()
            });
        };
        hook(self.server, &ds.state, r, seeds, level, review_policy_iri)
    }

    fn outside_ingest_profile(&self, ds: &McpDataset, profile: &str, predicate: &str) -> bool {
        let st = super::ingest::ingest_settings(&self.server.state, &ds.state);
        super::ingest::outside_profile(&st, profile, predicate)
    }

    fn profile_vector_search<T, E>(
        &self,
        commit: u64,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        crate::mcp::profile::nested(crate::mcp::profile::Stage::LinkerVectorSearch, commit, 1, f)
    }
}

impl MemoryHost for AssertTools<'_> {
    type Dataset = McpDataset;

    fn memory_dataset<'a>(&self, ds: &'a McpDataset) -> &'a MemoryDataset {
        self.tools.memory_dataset(ds)
    }

    fn max_bytes(&self) -> usize {
        self.tools.max_bytes()
    }

    fn max_timeout_secs(&self) -> f64 {
        self.tools.max_timeout_secs()
    }

    fn request_id(&self) -> &str {
        self.tools.request_id()
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        self.tools.cancel()
    }

    fn arrived(&self) -> Instant {
        self.tools.arrived()
    }

    fn branch(&self) -> Option<&str> {
        self.tools.branch()
    }

    fn timeout(&self, secs: Option<f64>) -> Result<Duration, ToolError> {
        self.tools.timeout(secs)
    }

    fn deadline(&self, timeout: Duration) -> Instant {
        self.tools.deadline(timeout)
    }

    fn dataset(&self, name: Option<&str>) -> Result<McpDataset, ToolError> {
        if let Some(qb) = self.queue_binding {
            self.tools
                .server
                .state
                .branch_dataset_by_id(&qb.main, &qb.branch, qb.id)
                .map(McpDataset::from_state)
                .map_err(|e| self.tools.ctx(&[], self.max_timeout_secs()).engine(e))
        } else {
            self.tools.dataset(name).map(McpDataset::from_state)
        }
    }

    fn check_info_endpoint(&self, ds: &McpDataset) -> Result<(), ToolError> {
        self.tools.check_info_endpoint(ds)
    }

    fn info_view(&self, ds: &McpDataset) -> Option<Arc<GraphAccess>> {
        self.tools.info_view(ds)
    }

    fn check_write_access(&self, ds: &McpDataset) -> Result<(), ToolError> {
        self.tools.check_write_access(ds)
    }

    fn commit_message(&self, arg: Option<&str>) -> Result<Option<Arc<str>>, ToolError> {
        self.tools.commit_message(arg)
    }

    fn principal_name(&self) -> String {
        self.tools.principal_name()
    }

    fn author(&self) -> Option<Arc<str>> {
        self.tools.author()
    }

    fn before_publish(&self) -> Option<sparkles::guard::PublishHook> {
        self.queue_binding.map(QueueBinding::publish_hook)
    }

    fn update_options(
        &self,
        ds: &McpDataset,
        deadline: Instant,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<QueryOptions, Error> {
        self.tools.update_options(ds, deadline, prefixes)
    }

    fn reader(
        &self,
        ds: &McpDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        self.tools
            .reader(&ds.state, at_commit, at, reasoning, deadline, ctx)
    }

    fn evidence_view(
        &self,
        ds: &McpDataset,
        at_commit: Option<u64>,
        at: Option<&Value>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<BoundEvidenceView, ToolError> {
        self.tools
            .evidence_view(&ds.state, at_commit, at, deadline, ctx)
    }

    fn reader_on_evidence(
        &self,
        ds: &McpDataset,
        view: BoundEvidenceView,
        reasoning: Option<bool>,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Reader, ToolError> {
        self.tools
            .reader_on_evidence(&ds.state, view, reasoning, deadline, ctx)
    }

    fn view_report(
        &self,
        ds: &McpDataset,
        r: &Reader,
        ctx: &ErrorContext,
    ) -> Result<Option<Arc<SchemaReport>>, ToolError> {
        self.tools.view_report(&ds.state, r, ctx)
    }

    fn entry_objects<'r>(
        &self,
        ds: &McpDataset,
        snap: &Arc<Snapshot>,
        report: &SchemaReport,
        entry: &'r PredicateEntry,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<(Cow<'r, ObjectKinds>, Option<u64>), ToolError> {
        self.tools
            .entry_objects(&ds.state, snap, report, entry, deadline, ctx)
    }

    fn preparation_for_query(
        &self,
        opts: &QueryOptions,
        ctx: &ErrorContext,
    ) -> Result<Preparation, ToolError> {
        self.tools.preparation_for_query(opts, ctx)
    }

    fn has_agent_graphs(&self, ds: &McpDataset) -> bool {
        self.tools.has_agent_graphs(ds)
    }

    fn is_agent_graph(&self, ds: &McpDataset, graph: &str) -> bool {
        self.tools.is_agent_graph(ds, graph)
    }

    fn main_reader_for_proposed(
        &self,
        ds: &McpDataset,
        deadline: Instant,
        ctx: &ErrorContext,
    ) -> Result<Option<Reader>, ToolError> {
        self.tools.main_reader_for_proposed(ds, deadline, ctx)
    }

    fn seed_communities(
        &self,
        ds: &McpDataset,
        r: &Reader,
        seeds: &[(usize, String)],
        level: Option<u32>,
        review_policy_iri: Option<&str>,
    ) -> Result<SeedCommunities, Error> {
        self.tools
            .seed_communities(ds, r, seeds, level, review_policy_iri)
    }

    fn outside_ingest_profile(&self, ds: &McpDataset, profile: &str, predicate: &str) -> bool {
        self.tools.outside_ingest_profile(ds, profile, predicate)
    }

    fn profile_vector_search<T, E>(
        &self,
        commit: u64,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        self.tools.profile_vector_search(commit, f)
    }
}
