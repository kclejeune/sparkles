//! Change notifications. The tool set is not fixed: stored queries and GraphQL schemas
//! come and go as tools, datasets are created and deleted, and grants decide what a
//! caller sees. A client learns of changes in two ways.
//!
//! * `subscriptions/listen` (revision `2026-07-28`): the client names what it wants,
//!   `toolsListChanged`, `resourcesListChanged` and the resources whose updates it wants,
//!   and the stream carries `notifications/tools/list_changed`,
//!   `notifications/resources/list_changed` and `notifications/resources/updated`.
//! * A session of the `initialize` era gets the two list notifications on its stream
//!   from `notifications/initialized` on.
//!
//! Each subscription looks at what its caller sees every
//! [`McpConfig::watch_interval`](super::McpConfig::watch_interval) under MCP's normal
//! tool-concurrency semaphore, deadline and cancellation flag, and notifies when it
//! changed. At most [`MAX_SUBSCRIPTIONS`] watch at once, each watching at most
//! [`MAX_WATCH_URIS`] deduplicated URIs of at most [`MAX_WATCH_URI_LEN`] bytes.

use super::context::{
    Kind, caller_reads_graph, parse_entity_target, parse_graph_target, parse_uri,
};
use super::{Call, McpServer};
use crate::auth::{Endpoint, Principal};
use sparkles::history::{At, HistoryOptions};
use sparkles::store::{ChangesOptions, DiffOptions};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Subscriptions and session watchers at once, over all callers.
pub const MAX_SUBSCRIPTIONS: usize = 64;

/// Most resource URIs one subscription may watch (P2-3).
pub const MAX_WATCH_URIS: usize = 64;

/// Longest resource URI one subscription may carry, in bytes (P2-3).
pub const MAX_WATCH_URI_LEN: usize = 2048;

/// What a subscription asks for.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    pub tools: bool,
    pub resources: bool,
    /// resources whose updates it wants
    pub uris: Vec<String>,
}

/// Validate and deduplicate subscription URIs while preserving first-seen order.
pub fn validate_watch_uris(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.len() > MAX_WATCH_URIS {
        return Err(format!(
            "at most {MAX_WATCH_URIS} resource subscriptions per stream"
        ));
    }
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for uri in raw {
        if uri.len() > MAX_WATCH_URI_LEN {
            return Err(format!(
                "resource subscription URI exceeds {MAX_WATCH_URI_LEN} bytes"
            ));
        }
        if seen.insert(uri.as_str()) {
            out.push(uri.clone());
        }
    }
    Ok(out)
}

/// Sanitize URIs for internal callers: deduplicate, drop overlong URIs, and cap at
/// [`MAX_WATCH_URIS`].
fn sanitize_watch_uris(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(raw.len().min(MAX_WATCH_URIS));
    let mut out = Vec::with_capacity(raw.len().min(MAX_WATCH_URIS));
    for uri in raw {
        if uri.len() <= MAX_WATCH_URI_LEN && seen.insert(uri.as_str()) {
            out.push(uri.clone());
            if out.len() >= MAX_WATCH_URIS {
                break;
            }
        }
    }
    out
}

/// What changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Tools,
    Resources,
    Updated(String),
}

/// Sets the cancel flag if the awaiting async future is dropped mid-poll.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn hash<T: Hash>(t: &T) -> u64 {
    let mut h = DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// Monotonic configuration revisions and semantic configuration fingerprint cached in a
/// stored-query watch cursor (r4 P2.3, r6 P2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueryConfigCursor {
    store_rev: u64,
    dataset_rev: u64,
    fingerprint: u64,
}

/// Cached commit cursor for one watched data-change resource so idle ticks cost O(1).
#[derive(Clone, Copy, Debug)]
struct DataCursor {
    instance: usize,
    commit: u64,
    /// For Graph/Entity: exact visible multiset fingerprint pinned to `commit` (`None`
    /// only when unavailable, never a fake `0` or stale baseline).
    /// For QueryResults: stored query version.
    extra: Option<u64>,
    /// For QueryResults: monotonic `(store_rev, dataset_rev)` revisions and semantic
    /// configuration fingerprint (query-time reasoning setting, reasoning record, RDFS
    /// on read, prefixes, aggregate error mode, DESCRIBE settings) sampled consistently
    /// with execution.
    config: Option<QueryConfigCursor>,
    revision: u64,
    state: u64,
}

/// Snapshot of a dataset's semantic query configuration sampled consistently with a
/// stored-query watch evaluation (r4 P2.3, r5 P1.1 & P2.1, r6 P2.1).
struct QueryConfigSample {
    prefixes: BTreeMap<String, String>,
    mode: sparkles::reasoning::ReasoningMode,
    has_reasoning_record: bool,
    rdfs: Option<Arc<sparkles::sparql::rdfs::RdfsOnRead>>,
    aggregate_errors: sparkles::sparql::AggregateErrors,
    describe: sparkles::sparql::describe::DescribeOptions,
    store_rev: u64,
    dataset_rev: u64,
    fingerprint: u64,
}

impl QueryConfigSample {
    fn cursor(&self) -> QueryConfigCursor {
        QueryConfigCursor {
            store_rev: self.store_rev,
            dataset_rev: self.dataset_rev,
            fingerprint: self.fingerprint,
        }
    }
}

fn sample_query_config(ds: &crate::state::Dataset) -> Option<QueryConfigSample> {
    // Retry briefly if a concurrent settings write lands mid-sample; never hold two
    // setting locks simultaneously (r5 P1.1) and return `None` if settings keep moving.
    for _ in 0..3 {
        let store_rev = ds.store.query_config_revision();
        let dataset_rev = ds.dataset.query_config_revision();

        let prefixes = super::tools::dataset_prefixes(ds);
        let query_reasoning = ds.dataset.query_reasoning();
        let mode = query_reasoning
            .as_ref()
            .and_then(|s| s.default_mode())
            .unwrap_or_default();
        let (has_reasoning_record, record_fp) = {
            let record = ds.read_reasoning();
            let fp = record.as_ref().map(|r| {
                hash(&(
                    (
                        &r.profile,
                        r.inferred,
                        r.commit,
                        &r.position_source,
                        &r.dataset_id,
                        &r.rules,
                    ),
                    (
                        &r.vocabularies,
                        r.geo_default_geometry,
                        r.inherited_stale,
                        r.inputs
                            .as_ref()
                            .and_then(|v| serde_json::to_string(v).ok()),
                        &r.input_graphs,
                        &r.watched_graphs,
                        &r.fetched_imports,
                    ),
                ))
            });
            (record.is_some(), fp)
        };
        #[cfg(any(test, feature = "test-hooks"))]
        {
            let hook = AFTER_REASONING_SAMPLE
                .lock()
                .get(&ds.store.owner_dataset_id())
                .cloned();
            if let Some(hook) = hook {
                hook();
            }
        }
        // Sample RDFS on read directly rather than via `Dataset::query_options()` so
        // `DatasetState::reasoning` is never locked twice or held across another lock.
        // Never key RDFS by `Arc::as_ptr`: two schema replacements between polls can
        // reuse the freed `Arc` address at the same data head. `QueryConfigCursor`
        // tracks `(store_rev, dataset_rev)` directly so any schema replacement
        // invalidates cursor reuse.
        let rdfs = ds.dataset.reasoning().rdfs().get();
        let aggregate_errors = ds.store.aggregate_errors();
        let describe = ds.store.describe_settings();

        if ds.store.query_config_revision() != store_rev
            || ds.dataset.query_config_revision() != dataset_rev
        {
            continue;
        }

        let aggregate_errors_str = format!("{aggregate_errors:?}");
        let describe_json = serde_json::to_string(&describe).unwrap_or_default();
        let query_setting_json = query_reasoning
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());
        let fingerprint = hash(&(
            &prefixes,
            query_setting_json,
            record_fp,
            rdfs.is_some(),
            aggregate_errors_str,
            describe_json,
        ));
        return Some(QueryConfigSample {
            prefixes,
            mode,
            has_reasoning_record,
            rdfs,
            aggregate_errors,
            describe,
            store_rev,
            dataset_rev,
            fingerprint,
        });
    }
    None
}

/// Outcome of comparing caller-visible changes between two commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisibilityDiff {
    /// Confirmed zero caller-visible changes in `(from, to]`.
    Unchanged,
    /// Confirmed at least one caller-visible change in `(from, to]`.
    Changed,
    /// Commit history between `from` and `to` is no longer retained (or entity diff
    /// exceeded its bounded quad cap); callers must fall back to pinned snapshot evaluation.
    HistoryUnavailable,
    /// Transient comparison failure (cancelled, deadline exceeded, writer busy, or I/O).
    Failed,
}

/// Outcome of polling one subscribed resource URI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourcePoll {
    /// Resource is readable with the computed state hash.
    State(u64),
    /// Resource is unreadable, unknown, or ineligible for this caller.
    Unavailable,
    /// Transient failure (cancelled, deadline exceeded, or evaluation failure): preserve
    /// the previous good state and cursor without emitting a notification.
    TransientError,
}

#[cfg(any(test, feature = "test-hooks"))]
pub type WatchHeadCaptureHook = Arc<dyn Fn(&str, u64) + Send + Sync>;

#[cfg(any(test, feature = "test-hooks"))]
static AFTER_WATCH_HEAD_CAPTURE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<(uuid::Uuid, String), WatchHeadCaptureHook>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

#[cfg(any(test, feature = "test-hooks"))]
pub struct WatchHeadCaptureGuard {
    key: (uuid::Uuid, String),
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for WatchHeadCaptureGuard {
    fn drop(&mut self) {
        AFTER_WATCH_HEAD_CAPTURE.lock().remove(&self.key);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn install_after_watch_head_capture(
    dataset_id: uuid::Uuid,
    uri: impl Into<String>,
    hook: impl Fn(&str, u64) + Send + Sync + 'static,
) -> WatchHeadCaptureGuard {
    let key = (dataset_id, uri.into());
    AFTER_WATCH_HEAD_CAPTURE
        .lock()
        .insert(key.clone(), Arc::new(hook));
    WatchHeadCaptureGuard { key }
}

#[cfg(any(test, feature = "test-hooks"))]
static FAIL_NEXT_WATCH_QUERY: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<(uuid::Uuid, String)>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

#[cfg(any(test, feature = "test-hooks"))]
pub struct FailNextWatchQueryGuard {
    key: (uuid::Uuid, String),
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for FailNextWatchQueryGuard {
    fn drop(&mut self) {
        FAIL_NEXT_WATCH_QUERY.lock().remove(&self.key);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn install_fail_next_watch_query(
    dataset_id: uuid::Uuid,
    query: impl Into<String>,
) -> FailNextWatchQueryGuard {
    let key = (dataset_id, query.into());
    FAIL_NEXT_WATCH_QUERY.lock().insert(key.clone());
    FailNextWatchQueryGuard { key }
}

#[cfg(any(test, feature = "test-hooks"))]
pub type AfterReasoningSampleHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(any(test, feature = "test-hooks"))]
static AFTER_REASONING_SAMPLE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<uuid::Uuid, AfterReasoningSampleHook>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

#[cfg(any(test, feature = "test-hooks"))]
pub struct AfterReasoningSampleGuard {
    dataset_id: uuid::Uuid,
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for AfterReasoningSampleGuard {
    fn drop(&mut self) {
        AFTER_REASONING_SAMPLE.lock().remove(&self.dataset_id);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn install_after_reasoning_sample(
    dataset_id: uuid::Uuid,
    hook: impl Fn() + Send + Sync + 'static,
) -> AfterReasoningSampleGuard {
    AFTER_REASONING_SAMPLE
        .lock()
        .insert(dataset_id, Arc::new(hook));
    AfterReasoningSampleGuard { dataset_id }
}

#[cfg(any(test, feature = "test-hooks"))]
type WatchQueryConfigHookPair = (
    Option<Arc<dyn Fn() + Send + Sync>>,
    Option<Arc<dyn Fn() + Send + Sync>>,
);

#[cfg(any(test, feature = "test-hooks"))]
static WATCH_QUERY_CONFIG_HOOKS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<(uuid::Uuid, String), WatchQueryConfigHookPair>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

#[cfg(any(test, feature = "test-hooks"))]
pub struct WatchQueryConfigHooksGuard {
    key: (uuid::Uuid, String),
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for WatchQueryConfigHooksGuard {
    fn drop(&mut self) {
        WATCH_QUERY_CONFIG_HOOKS.lock().remove(&self.key);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn install_watch_query_config_hooks(
    dataset_id: uuid::Uuid,
    query: impl Into<String>,
    before_options: Option<Arc<dyn Fn() + Send + Sync>>,
    before_verify: Option<Arc<dyn Fn() + Send + Sync>>,
) -> WatchQueryConfigHooksGuard {
    let key = (dataset_id, query.into());
    WATCH_QUERY_CONFIG_HOOKS
        .lock()
        .insert(key.clone(), (before_options, before_verify));
    WatchQueryConfigHooksGuard { key }
}

fn cancelled_or_expired(deadline: Instant, cancel: &Arc<AtomicBool>) -> bool {
    cancel.load(Ordering::Relaxed) || Instant::now() >= deadline
}

fn head_commit_bounded(
    store: &sparkles::store::Store,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<u64> {
    if cancelled_or_expired(deadline, cancel) {
        return None;
    }
    let wo = sparkles::guard::WriteOptions {
        cancel: Some(cancel.clone()),
        deadline: Some(deadline),
        ..Default::default()
    };
    store.head_commit_until(&wo).ok().map(|c| c.seq)
}

/// Check whether ANY caller-visible quad on `ds` changed between commits `from` and `to`.
fn caller_visible_dataset_changed(
    server: &McpServer,
    ds: &crate::state::Dataset,
    p: &Principal,
    from: u64,
    to: u64,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> VisibilityDiff {
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    match ds.store.changes(from, &c_opts) {
        Ok(page)
            if page.commits.last().map_or(from, |cc| cc.commit.seq) == to
                && page.commits.iter().all(|cc| cc.complete()) =>
        {
            return if page.commits.iter().any(|cc| cc.added > 0 || cc.removed > 0) {
                VisibilityDiff::Changed
            } else {
                VisibilityDiff::Unchanged
            };
        }
        Err(sparkles::Error::Cancelled | sparkles::Error::Timeout) => {
            return VisibilityDiff::Failed;
        }
        _ => {}
    }
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let Some(prep) = server.prepare_watch_control(p, deadline, cancel) else {
        return VisibilityDiff::Failed;
    };
    // Exact caller-visible diff fallback under controlled mask preparation (handles
    // evidence visibility and state-dependent triple protections where `changes()` is refused).
    let d_opts = DiffOptions {
        graph: None,
        max_quads: 1,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds
        .store
        .diff_controlled(&At::Commit(from), &At::Commit(to), &d_opts, &prep)
    {
        Ok(d) if d.added > 0 || d.removed > 0 => VisibilityDiff::Changed,
        Ok(_) => VisibilityDiff::Unchanged,
        Err(sparkles::Error::HistoryGone(_) | sparkles::Error::BudgetExceeded(_)) => {
            VisibilityDiff::HistoryUnavailable
        }
        Err(_) => VisibilityDiff::Failed,
    }
}

/// Check whether `target` graph had any caller-visible change between commits `range.0` and `range.1`.
fn caller_visible_graph_changed(
    server: &McpServer,
    ds: &crate::state::Dataset,
    p: &Principal,
    target: &oxrdf::GraphName,
    range: (u64, u64),
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> VisibilityDiff {
    let (from, to) = range;
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    match ds.store.changes(from, &c_opts) {
        Ok(page)
            if page.commits.last().map_or(from, |cc| cc.commit.seq) == to
                && page.commits.iter().all(|cc| cc.complete()) =>
        {
            return if page
                .commits
                .iter()
                .any(|cc| cc.iter().any(|(_, q)| q.graph_name == *target))
            {
                VisibilityDiff::Changed
            } else {
                VisibilityDiff::Unchanged
            };
        }
        Err(sparkles::Error::Cancelled | sparkles::Error::Timeout) => {
            return VisibilityDiff::Failed;
        }
        _ => {}
    }
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let Some(prep) = server.prepare_watch_control(p, deadline, cancel) else {
        return VisibilityDiff::Failed;
    };
    // Exact bounded caller-visible diff for `target` under controlled mask preparation.
    // A sort-buffer `BudgetExceeded` on cross-generation state comparison is inconclusive
    // (two unchanged visible quads can hit `max_quads: 1`), so fall through to pinned
    // streaming fingerprint comparison before notifying (r3 P2.6).
    let d_opts = DiffOptions {
        graph: Some(target.clone()),
        max_quads: 1,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds
        .store
        .diff_controlled(&At::Commit(from), &At::Commit(to), &d_opts, &prep)
    {
        Ok(d) if d.added > 0 || d.removed > 0 => VisibilityDiff::Changed,
        Ok(_) => VisibilityDiff::Unchanged,
        Err(sparkles::Error::HistoryGone(_) | sparkles::Error::BudgetExceeded(_)) => {
            VisibilityDiff::HistoryUnavailable
        }
        Err(_) => VisibilityDiff::Failed,
    }
}

fn quad_mentions_entity(q: &oxrdf::Quad, entity: &oxrdf::NamedNode) -> bool {
    matches!(&q.subject, oxrdf::NamedOrBlankNode::NamedNode(n) if n == entity)
        || q.predicate == *entity
        || matches!(&q.object, oxrdf::Term::NamedNode(n) if n == entity)
}

/// Check whether `entity` (in subject, predicate, or object position) had any
/// caller-visible change between commits `range.0` and `range.1`.
fn caller_visible_entity_changed(
    server: &McpServer,
    ds: &crate::state::Dataset,
    p: &Principal,
    entity: &oxrdf::NamedNode,
    range: (u64, u64),
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> VisibilityDiff {
    let (from, to) = range;
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    match ds.store.changes(from, &c_opts) {
        Ok(page)
            if page.commits.last().map_or(from, |cc| cc.commit.seq) == to
                && page.commits.iter().all(|cc| cc.complete()) =>
        {
            return if page
                .commits
                .iter()
                .any(|cc| cc.iter().any(|(_, q)| quad_mentions_entity(&q, entity)))
            {
                VisibilityDiff::Changed
            } else {
                VisibilityDiff::Unchanged
            };
        }
        Err(sparkles::Error::Cancelled | sparkles::Error::Timeout) => {
            return VisibilityDiff::Failed;
        }
        _ => {}
    }
    if cancelled_or_expired(deadline, cancel) {
        return VisibilityDiff::Failed;
    }
    let Some(prep) = server.prepare_watch_control(p, deadline, cancel) else {
        return VisibilityDiff::Failed;
    };
    // Exact bounded caller-visible diff across all graphs under controlled mask
    // preparation (handles evidence visibility and state-dependent triple protections,
    // including predicate matches).
    let d_opts = DiffOptions {
        graph: None,
        max_quads: 100_000,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds
        .store
        .diff_controlled(&At::Commit(from), &At::Commit(to), &d_opts, &prep)
    {
        Ok(d) if d.iter().any(|(_, q)| quad_mentions_entity(&q, entity)) => VisibilityDiff::Changed,
        Ok(_) => VisibilityDiff::Unchanged,
        Err(sparkles::Error::HistoryGone(_) | sparkles::Error::BudgetExceeded(_)) => {
            VisibilityDiff::HistoryUnavailable
        }
        Err(_) => VisibilityDiff::Failed,
    }
}

impl McpServer {
    /// The tools `p` may call, with the versions of the stored queries behind them,
    /// honoring cancellation and deadline controls.
    fn tools_state(
        &self,
        p: &Principal,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<u64> {
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let fixed: Vec<&str> = self.tools_for(p).iter().map(|t| t.name).collect();
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let mut stored = Vec::new();
        for t in self.stored_tools(p) {
            if cancelled_or_expired(deadline, cancel) {
                return None;
            }
            stored.push((t.name, t.stored.version.version));
        }
        Some(hash(&(fixed, stored)))
    }

    /// The resources `p` may read, honoring cancellation and deadline controls.
    fn resources_state(
        &self,
        p: &Principal,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<u64> {
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let mut names = Vec::new();
        for d in self.visible(p) {
            if cancelled_or_expired(deadline, cancel) {
                return None;
            }
            names.push(d.name.clone());
        }
        Some(hash(&names))
    }

    /// Prepare a controlled [`sparkles::access::Preparation`] under the watcher's memory,
    /// pool, deadline, and cancellation controls.
    fn prepare_watch_control(
        &self,
        p: &Principal,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<sparkles::access::Preparation> {
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let mut call = Call {
            arrived: Instant::now(),
            cancel: cancel.clone(),
            request_id: "watch-view".into(),
            principal: p.clone(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        self.prepare_call(&mut call).ok()?;
        let prep = call.preparation.as_ref()?;
        let opts = sparkles::sparql::QueryOptions {
            max_memory_bytes: self.cfg().query_memory_bytes,
            pool: self.state.catalog.pool().cloned(),
            cancel: Some(cancel.clone()),
            deadline: Some(deadline),
            ..Default::default()
        };
        prep.checked_for_query(&opts).ok()
    }

    /// Prepare a caller-scoped read-only view pinned to exact `commit` under the
    /// watcher's deadline, cancellation, and memory controls.
    fn prepare_watch_view_at(
        &self,
        ds: &crate::state::Dataset,
        p: &Principal,
        commit: u64,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<sparkles::access::PreparedView> {
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let hopts = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: Some(deadline),
        };
        let (snap, _) = ds.store.snapshot_at(&At::Commit(commit), &hopts).ok()?;
        let controlled = self.prepare_watch_control(p, deadline, cancel)?;
        let all = sparkles::access::GraphAccess::all();
        let policy = p.view(&ds.name, Endpoint::Query);
        let access = policy.as_deref().unwrap_or(&all);
        access.masked_controlled_read_only(&snap, &controlled).ok()
    }

    /// Controlled, streaming hash of an eligible stored query pinned to `commit`, using
    /// the same dataset query defaults, reasoning mode (materialized inference overlay or
    /// demand derivation), bindings, and caller access policy as `resources/read` (r3 P2.1).
    /// Hashes only cache-independent result state (r4 P2.4), never truncates unordered
    /// results at MCP page limits, never calls `rows()`, checks cancellation and deadline on
    /// every decoded chunk, and verifies that the dataset's semantic query configuration
    /// stayed consistent with `config` across option construction and execution (r4 P2.3).
    #[allow(clippy::too_many_arguments)]
    fn stored_query_fingerprint_at(
        &self,
        ds: &crate::state::Dataset,
        p: &Principal,
        tool: &super::stored::StoredTool,
        commit: u64,
        config: &QueryConfigSample,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<u64> {
        #[cfg(any(test, feature = "test-hooks"))]
        if FAIL_NEXT_WATCH_QUERY
            .lock()
            .remove(&(ds.store.owner_dataset_id(), tool.query.clone()))
        {
            return None;
        }
        if cancelled_or_expired(deadline, cancel) {
            return None;
        }
        let hopts = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: Some(deadline),
        };
        let (snap, _) = ds.store.snapshot_at(&At::Commit(commit), &hopts).ok()?;
        let mut call = Call {
            arrived: Instant::now(),
            cancel: cancel.clone(),
            request_id: "watch-stored-query".into(),
            principal: p.clone(),
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        self.prepare_call(&mut call).ok()?;
        let tools = super::tools::Tools {
            server: self,
            call: &call,
        };
        let prefix_map = &config.prefixes;
        let bindings = tool
            .stored
            .definition
            .bind(&BTreeMap::new(), prefix_map)
            .ok()?;
        let mode = config.mode.clone();
        let reasoning = mode.reads_inferences() && config.has_reasoning_record;
        let pv: Vec<(String, String)> = prefix_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let parsed = sparkles::sparql::parse_query_listed(
            &tool.stored.definition.query,
            None,
            &pv,
            &bindings.lists,
        )
        .ok()?;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            let hook = WATCH_QUERY_CONFIG_HOOKS
                .lock()
                .get(&(ds.store.owner_dataset_id(), tool.query.clone()))
                .and_then(|(before_options, _)| before_options.clone());
            if let Some(hook) = hook {
                hook();
            }
        }
        let default_graph_extra = if reasoning {
            vec![sparkles::reasoning::INFERRED_GRAPH.to_string()]
        } else {
            Vec::new()
        };
        let rdfs = if reasoning { config.rdfs.clone() } else { None };
        let defaults = ds.dataset.query_options_from_sampled(
            rdfs,
            default_graph_extra,
            config.describe.clone(),
            config.aggregate_errors,
        );
        let mut opts = tools
            .query_options_with_defaults(&ds.name, Endpoint::Query, defaults, deadline, prefix_map)
            .ok()?;
        tools.apply_demand(ds, mode, None, None, &mut opts).ok()?;
        opts.initial_bindings = bindings.initial;
        if opts.pool.is_none() {
            opts.pool = self.state.catalog.pool().cloned();
        }
        let prep = call.preparation.as_ref()?;
        let controlled = prep.checked_for_query(&opts).ok()?;
        let all = sparkles::access::GraphAccess::all();
        let policy = opts.graphs.take();
        let access = policy.as_deref().unwrap_or(&all);
        let view = access
            .masked_controlled_read_only(&snap, &controlled)
            .ok()?;
        let mut res =
            sparkles::sparql::execute_source(view.read_source(), &ds.store, &parsed, &opts, 0.0)
                .ok()?;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            let hook = WATCH_QUERY_CONFIG_HOOKS
                .lock()
                .get(&(ds.store.owner_dataset_id(), tool.query.clone()))
                .and_then(|(_, before_verify)| before_verify.clone());
            if let Some(hook) = hook {
                hook();
            }
        }
        // Confirm no semantic query configuration changed mid-evaluation (including an
        // A -> B -> A replacement that restores the prior value) so the caller never
        // caches a cursor keyed by a mismatched configuration (r4 P2.3, r5 P2.1).
        if ds.store.query_config_revision() != config.store_rev
            || ds.dataset.query_config_revision() != config.dataset_rev
        {
            return None;
        }
        let ordered = tool.has_top_level_order();
        match res.kind {
            sparkles::sparql::QueryKind::Ask => Some(hash(&("ask", res.boolean))),
            sparkles::sparql::QueryKind::Select => {
                sparkles::sparql::select_star_order(&tool.stored.definition.query, &mut res)
                    .ok()?;
                let vars: Vec<String> = res.variables().to_vec();
                let len = res.len();
                const CHUNK: usize = 256;
                if ordered {
                    let mut h = DefaultHasher::new();
                    "select-ordered".hash(&mut h);
                    vars.hash(&mut h);
                    len.hash(&mut h);
                    let mut start = 0usize;
                    while start < len {
                        if cancelled_or_expired(deadline, cancel) {
                            return None;
                        }
                        let end = (start + CHUNK).min(len);
                        let rows = res.rows_range(start..end).ok()?;
                        for r in rows {
                            for val in r.values() {
                                match val {
                                    Some(t) => {
                                        1u8.hash(&mut h);
                                        t.to_string().hash(&mut h);
                                    }
                                    None => 0u8.hash(&mut h),
                                }
                            }
                        }
                        start = end;
                    }
                    Some(h.finish())
                } else {
                    let mut count: u64 = 0;
                    let mut xor_acc: u64 = 0;
                    let mut sum_acc: u64 = 0;
                    let mut start = 0usize;
                    while start < len {
                        if cancelled_or_expired(deadline, cancel) {
                            return None;
                        }
                        let end = (start + CHUNK).min(len);
                        let rows = res.rows_range(start..end).ok()?;
                        for r in rows {
                            let mut h = DefaultHasher::new();
                            for val in r.values() {
                                match val {
                                    Some(t) => {
                                        1u8.hash(&mut h);
                                        t.to_string().hash(&mut h);
                                    }
                                    None => 0u8.hash(&mut h),
                                }
                            }
                            let rh = h.finish();
                            count = count.wrapping_add(1);
                            xor_acc ^= rh;
                            sum_acc = sum_acc.wrapping_add(rh.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                        }
                        start = end;
                    }
                    Some(hash(&("select-unordered", vars, count, xor_acc, sum_acc)))
                }
            }
            sparkles::sparql::QueryKind::Construct | sparkles::sparql::QueryKind::Describe => {
                let mut count: u64 = 0;
                let mut xor_acc: u64 = 0;
                let mut sum_acc: u64 = 0;
                for (i, triple) in res.triples().iter().enumerate() {
                    if i.is_multiple_of(256) && cancelled_or_expired(deadline, cancel) {
                        return None;
                    }
                    let mut h = DefaultHasher::new();
                    triple.subject.to_string().hash(&mut h);
                    triple.predicate.as_str().hash(&mut h);
                    triple.object.to_string().hash(&mut h);
                    let rh = h.finish();
                    count = count.wrapping_add(1);
                    xor_acc ^= rh;
                    sum_acc = sum_acc.wrapping_add(rh.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                }
                Some(hash(&("graph", count, xor_acc, sum_acc)))
            }
        }
    }

    /// Evaluate the state of resource `uri` for `p`, updating `cursor` for data-change
    /// resources so unchanged commits cost O(1). Transient errors (cancellation, deadline,
    /// writer contention, or failed comparison/evaluation) return
    /// [`ResourcePoll::TransientError`] so callers preserve the last good state.
    fn resource_state_with_cursor(
        &self,
        p: &Principal,
        uri: &str,
        cursor: &mut Option<DataCursor>,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> ResourcePoll {
        if cancelled_or_expired(deadline, cancel) {
            return ResourcePoll::TransientError;
        }
        let Some((name, kind, key)) = parse_uri(uri) else {
            *cursor = None;
            return ResourcePoll::Unavailable;
        };
        let ds = if kind == Kind::Branches {
            match self.main_dataset(&p.clone().on_branch(None), Some(name)) {
                Ok(ds) => ds,
                Err(_) => {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                }
            }
        } else {
            match self.dataset(p, Some(name)) {
                Ok(ds) => ds,
                Err(_) => {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                }
            }
        };
        // a dataset deleted and created again under its name is another one
        let instance = Arc::as_ptr(&ds) as usize;
        match kind {
            Kind::Schema => {
                let Some(head) = head_commit_bounded(&ds.store, deadline, cancel) else {
                    return ResourcePoll::TransientError;
                };
                ResourcePoll::State(hash(&(instance, head)))
            }
            Kind::Review => match super::memory::pending::state(&self.state, &ds, p) {
                Some(state) => ResourcePoll::State(hash(&(instance, state))),
                None => ResourcePoll::Unavailable,
            },
            Kind::Branches => {
                // P2-7 & r2 P2.3: any caller with read access to some branch of `ds` may
                // watch its scratch/handed-off branches resource under bounded controls.
                let default = self.shared.cfg.scratch_ttl;
                match super::branches::own_branches_state_bounded(
                    &self.state,
                    &ds,
                    p,
                    default,
                    deadline,
                    cancel,
                ) {
                    Some(state) => ResourcePoll::State(hash(&(instance, state))),
                    None => ResourcePoll::TransientError,
                }
            }
            Kind::Prefixes => {
                ResourcePoll::State(hash(&(instance, super::tools::dataset_prefixes(&ds))))
            }
            Kind::Query => {
                let Some(query) = key else {
                    return ResourcePoll::Unavailable;
                };
                if cancelled_or_expired(deadline, cancel) {
                    return ResourcePoll::TransientError;
                }
                // the definition the caller may read as this resource, as `read_resource`
                // finds it: a query it cannot see changes nothing it is told
                let version = self
                    .stored_tools(p)
                    .into_iter()
                    .find(|t| t.dataset.name == ds.name && t.query == query)
                    .map(|t| t.stored.version.version);
                ResourcePoll::State(hash(&(instance, version)))
            }
            Kind::Graph => {
                let Some(target) = key.and_then(parse_graph_target) else {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                };
                if !caller_reads_graph(p, &ds.name, &target) {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                }
                let Some(head) = head_commit_bounded(&ds.store, deadline, cancel) else {
                    return ResourcePoll::TransientError;
                };
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    let hook = AFTER_WATCH_HEAD_CAPTURE
                        .lock()
                        .get(&(ds.store.owner_dataset_id(), uri.to_string()))
                        .cloned();
                    if let Some(hook) = hook {
                        hook(uri, head);
                    }
                }
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                {
                    return ResourcePoll::State(c.state);
                }
                let (next_fp, next_rev) = match *cursor {
                    Some(c) if c.instance == instance && head > c.commit => {
                        match caller_visible_graph_changed(
                            self,
                            &ds,
                            p,
                            &target,
                            (c.commit, head),
                            deadline,
                            cancel,
                        ) {
                            VisibilityDiff::Changed => {
                                // Pin fingerprint strictly to `head` (r2 P2.4); on transient
                                // failure, keep old cursor/state and retry next poll rather
                                // than advancing commit with a stale or zero baseline.
                                let Some(fp) = self
                                    .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                                    .and_then(|v| v.fingerprint_graph(&target).ok())
                                else {
                                    return ResourcePoll::TransientError;
                                };
                                (Some(fp), c.revision.wrapping_add(1))
                            }
                            VisibilityDiff::Unchanged => (c.extra, c.revision),
                            VisibilityDiff::Failed => return ResourcePoll::TransientError,
                            // History unretained: compare pinned streaming multiset hash at
                            // `head` against the cursor's pinned baseline at `c.commit`.
                            VisibilityDiff::HistoryUnavailable => {
                                let Some(fp) = self
                                    .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                                    .and_then(|v| v.fingerprint_graph(&target).ok())
                                else {
                                    return ResourcePoll::TransientError;
                                };
                                if c.extra == Some(fp) {
                                    (Some(fp), c.revision)
                                } else {
                                    (Some(fp), c.revision.wrapping_add(1))
                                }
                            }
                        }
                    }
                    _ => {
                        let Some(fp) = self
                            .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                            .and_then(|v| v.fingerprint_graph(&target).ok())
                        else {
                            return ResourcePoll::TransientError;
                        };
                        (Some(fp), 0)
                    }
                };
                let state = hash(&(instance, next_rev));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: next_fp,
                    config: None,
                    revision: next_rev,
                    state,
                });
                ResourcePoll::State(state)
            }
            Kind::Entity => {
                let Some(entity) = key.and_then(parse_entity_target) else {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                };
                let Some(head) = head_commit_bounded(&ds.store, deadline, cancel) else {
                    return ResourcePoll::TransientError;
                };
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    let hook = AFTER_WATCH_HEAD_CAPTURE
                        .lock()
                        .get(&(ds.store.owner_dataset_id(), uri.to_string()))
                        .cloned();
                    if let Some(hook) = hook {
                        hook(uri, head);
                    }
                }
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                {
                    return ResourcePoll::State(c.state);
                }
                let (next_fp, next_rev) = match *cursor {
                    Some(c) if c.instance == instance && head > c.commit => {
                        match caller_visible_entity_changed(
                            self,
                            &ds,
                            p,
                            &entity,
                            (c.commit, head),
                            deadline,
                            cancel,
                        ) {
                            VisibilityDiff::Changed => {
                                let Some(fp) = self
                                    .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                                    .and_then(|v| v.fingerprint_entity(&entity).ok())
                                else {
                                    return ResourcePoll::TransientError;
                                };
                                (Some(fp), c.revision.wrapping_add(1))
                            }
                            VisibilityDiff::Unchanged => (c.extra, c.revision),
                            VisibilityDiff::Failed => return ResourcePoll::TransientError,
                            VisibilityDiff::HistoryUnavailable => {
                                let Some(fp) = self
                                    .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                                    .and_then(|v| v.fingerprint_entity(&entity).ok())
                                else {
                                    return ResourcePoll::TransientError;
                                };
                                if c.extra == Some(fp) {
                                    (Some(fp), c.revision)
                                } else {
                                    (Some(fp), c.revision.wrapping_add(1))
                                }
                            }
                        }
                    }
                    _ => {
                        let Some(fp) = self
                            .prepare_watch_view_at(&ds, p, head, deadline, cancel)
                            .and_then(|v| v.fingerprint_entity(&entity).ok())
                        else {
                            return ResourcePoll::TransientError;
                        };
                        (Some(fp), 0)
                    }
                };
                let state = hash(&(instance, next_rev));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: next_fp,
                    config: None,
                    revision: next_rev,
                    state,
                });
                ResourcePoll::State(state)
            }
            Kind::QueryResults => {
                let Some(query) = key else {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                };
                if cancelled_or_expired(deadline, cancel) {
                    return ResourcePoll::TransientError;
                }
                let Some(tool) = self.stored_tools(p).into_iter().find(|t| {
                    t.dataset.name == ds.name && t.query == query && t.is_result_eligible()
                }) else {
                    *cursor = None;
                    return ResourcePoll::Unavailable;
                };
                let Some(head) = head_commit_bounded(&ds.store, deadline, cancel) else {
                    return ResourcePoll::TransientError;
                };
                let ver = tool.stored.version.version;
                let Some(config) = sample_query_config(&ds) else {
                    return ResourcePoll::TransientError;
                };
                let config_cursor = config.cursor();
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                    && c.extra == Some(ver)
                    && c.config == Some(config_cursor)
                {
                    return ResourcePoll::State(c.state);
                }
                // P1-4, r2 P2.2, r4 P2.3: gate re-evaluation on caller-visible changes
                // only when the semantic query configuration is unchanged and no
                // reasoning overlay / demand derivation / RDFS-on-read applies.
                // - `Unchanged`: advance cursor commit without re-evaluating.
                // - `Failed`: preserve previous state and cursor without evaluating.
                // - `Changed` or `HistoryUnavailable`: re-evaluate the deterministic,
                //   untruncated query pinned to `head` over the caller's masked view; if
                //   the full canonical fingerprint matches `c.state` (e.g. a hidden-only
                //   commit before history loss or under demand reasoning), no notification
                //   is emitted.
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.extra == Some(ver)
                    && c.config == Some(config_cursor)
                    && head > c.commit
                    && !config.has_reasoning_record
                    && config.rdfs.is_none()
                    && config.mode.demand().is_none()
                {
                    match caller_visible_dataset_changed(
                        self, &ds, p, c.commit, head, deadline, cancel,
                    ) {
                        VisibilityDiff::Unchanged => {
                            *cursor = Some(DataCursor { commit: head, ..c });
                            return ResourcePoll::State(c.state);
                        }
                        VisibilityDiff::Failed => return ResourcePoll::TransientError,
                        VisibilityDiff::Changed | VisibilityDiff::HistoryUnavailable => {}
                    }
                }
                let Some(fp) = self
                    .stored_query_fingerprint_at(&ds, p, &tool, head, &config, deadline, cancel)
                else {
                    return ResourcePoll::TransientError;
                };
                let state = hash(&(instance, ver, fp));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: Some(ver),
                    config: Some(config_cursor),
                    revision: 0,
                    state,
                });
                ResourcePoll::State(state)
            }
        }
    }

    /// Blocking watcher constructor (used by in-process tests). Sanitizes and deduplicates
    /// URIs and runs with the configured default timeout.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn watcher(&self, p: Principal, w: &Watch) -> Watcher {
        let cancel = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + self.cfg().default_timeout();
        self.watcher_blocking(p, w, deadline, &cancel)
    }

    fn watcher_blocking(
        &self,
        p: Principal,
        w: &Watch,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Watcher {
        let uris = sanitize_watch_uris(&w.uris);
        let states = uris
            .into_iter()
            .map(|u| {
                let mut cursor = None;
                let state =
                    match self.resource_state_with_cursor(&p, &u, &mut cursor, deadline, cancel) {
                        ResourcePoll::State(s) => Some(s),
                        ResourcePoll::Unavailable | ResourcePoll::TransientError => None,
                    };
                (u, state, cursor)
            })
            .collect();
        Watcher {
            watch_tools: w.tools,
            watch_resources: w.resources,
            tools: if w.tools {
                self.tools_state(&p, deadline, cancel)
            } else {
                None
            },
            resources: if w.resources {
                self.resources_state(&p, deadline, cancel)
            } else {
                None
            },
            states,
            pending: VecDeque::new(),
            server: self.clone(),
            p,
        }
    }

    /// Async admitted watcher constructor for `subscriptions/listen` (P2-3): acquires an
    /// MCP concurrency slot, initializes off Tokio worker threads on `spawn_blocking`, and
    /// cancels cleanly if dropped.
    pub async fn watcher_async(&self, p: Principal, w: Watch) -> Option<Watcher> {
        let permit = self.shared.slots.clone().acquire_owned().await.ok()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let _drop_cancel = CancelOnDrop(cancel.clone());
        let server = self.clone();
        let deadline = Instant::now() + self.cfg().default_timeout();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            server.watcher_blocking(p, &w, deadline, &cancel)
        })
        .await
        .ok()
    }
}

/// Looks at what one caller sees, and reports what changed since it last looked.
pub struct Watcher {
    server: McpServer,
    p: Principal,
    watch_tools: bool,
    watch_resources: bool,
    tools: Option<u64>,
    resources: Option<u64>,
    /// subscribed resources, their last states (`None`: not readable), and data cursors
    states: Vec<(String, Option<u64>, Option<DataCursor>)>,
    /// changes found and not yet returned
    pending: VecDeque<Change>,
}

impl Watcher {
    /// The next change. It is cancel-safe: a change found is kept until returned, and
    /// dropping this future cancels any in-flight poll work and releases its slot.
    pub async fn next(&mut self) -> Change {
        loop {
            if let Some(c) = self.pending.pop_front() {
                return c;
            }
            tokio::time::sleep(self.server.cfg().watch_interval).await;
            let Ok(permit) = self.server.shared.slots.clone().acquire_owned().await else {
                std::future::pending::<()>().await;
                unreachable!()
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let _drop_cancel = CancelOnDrop(cancel.clone());
            let server = self.server.clone();
            let p = self.p.clone();
            let watch_tools = self.watch_tools;
            let watch_resources = self.watch_resources;
            let tools = self.tools;
            let resources = self.resources;
            let states = self.states.clone();
            let deadline = Instant::now() + self.server.cfg().default_timeout();
            if let Ok((next_tools, next_resources, next_states, found)) =
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    look_blocking(
                        &server,
                        &p,
                        watch_tools,
                        watch_resources,
                        tools,
                        resources,
                        states,
                        deadline,
                        &cancel,
                    )
                })
                .await
            {
                self.tools = next_tools;
                self.resources = next_resources;
                self.states = next_states;
                self.pending.extend(found);
            }
        }
    }
}

type WatchSnap = (
    Option<u64>,
    Option<u64>,
    Vec<(String, Option<u64>, Option<DataCursor>)>,
    Vec<Change>,
);

#[allow(clippy::too_many_arguments)]
fn look_blocking(
    s: &McpServer,
    p: &Principal,
    watch_tools: bool,
    watch_resources: bool,
    mut tools: Option<u64>,
    mut resources: Option<u64>,
    mut states: Vec<(String, Option<u64>, Option<DataCursor>)>,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> WatchSnap {
    let mut found = Vec::new();
    if watch_tools
        && !cancelled_or_expired(deadline, cancel)
        && let Some(now) = s.tools_state(p, deadline, cancel)
    {
        if tools.is_some_and(|last| now != last) {
            found.push(Change::Tools);
        }
        tools = Some(now);
    }
    if watch_resources
        && !cancelled_or_expired(deadline, cancel)
        && let Some(now) = s.resources_state(p, deadline, cancel)
    {
        if resources.is_some_and(|last| now != last) {
            found.push(Change::Resources);
        }
        resources = Some(now);
    }
    for (uri, last, cursor) in &mut states {
        if cancelled_or_expired(deadline, cancel) {
            break;
        }
        match s.resource_state_with_cursor(p, uri, cursor, deadline, cancel) {
            ResourcePoll::State(now) => {
                if Some(now) != *last {
                    found.push(Change::Updated(uri.clone()));
                }
                *last = Some(now);
            }
            ResourcePoll::Unavailable => {
                *last = None;
                *cursor = None;
            }
            ResourcePoll::TransientError => {
                // Preserve `*last` and `*cursor` so a transient failure never clobbers
                // the last good state or causes a duplicate notification on retry.
            }
        }
    }
    (tools, resources, states, found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, DbType};
    use sparkles::reasoning::{ReasoningRecord, rdfs::NewSchema};
    use sparkles::store::StoreOptions;
    use std::time::Duration;

    #[test]
    fn sample_query_config_cursor_tracks_revisions_across_rdfs_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        let ds = st.attach("notify_cfg", DbType::Memory, None).unwrap();
        ds.set_reasoning(Some(ReasoningRecord {
            profile: "rdfs".into(),
            ..Default::default()
        }))
        .unwrap();
        let rdfs = ds.dataset.reasoning().rdfs();
        rdfs.set(NewSchema::Graph("urn:one".into())).unwrap();

        let s1 = sample_query_config(&ds).expect("initial sample");
        let s1_repeat = sample_query_config(&ds).expect("unchanged repeat sample");
        assert_eq!(
            s1.cursor(),
            s1_repeat.cursor(),
            "unchanged config must produce an identical cursor key"
        );
        // Drop both samples so subsequent schema replacements may reuse the freed Arc address.
        let c1 = s1.cursor();
        drop(s1);
        drop(s1_repeat);

        rdfs.set(NewSchema::Graph("urn:two".into())).unwrap();
        rdfs.set(NewSchema::Graph("urn:tri".into())).unwrap();

        let s2 = sample_query_config(&ds).expect("post-replacement sample");
        let c2 = s2.cursor();
        assert_eq!(c2.store_rev, c1.store_rev);
        assert_eq!(c2.dataset_rev, c1.dataset_rev + 2);
        assert_ne!(
            c2, c1,
            "double RDFS replacement must invalidate the query config cursor"
        );
    }
}
