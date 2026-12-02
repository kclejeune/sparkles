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
use super::{Call, McpServer, Outcome};
use crate::auth::{Endpoint, Principal};
use serde_json::{Map, Value};
use sparkles::history::At;
use sparkles::store::{ChangesOptions, DiffOptions};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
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

/// Cached commit cursor for one watched data-change resource so idle ticks cost O(1).
#[derive(Clone, Copy, Debug)]
struct DataCursor {
    instance: usize,
    commit: u64,
    extra: u64,
    revision: u64,
    state: u64,
}

/// Strip per-call volatile metadata and canonicalize unordered collections before hashing
/// a stored-query result snapshot (P1-4).
fn canonicalize_json(v: &mut Value, sort_unordered: bool) {
    if let Value::Object(map) = v {
        map.remove("elapsedMs");
        map.remove("commit");
        if sort_unordered {
            if let Some(Value::Array(rows)) = map.get_mut("rows") {
                sort_json_array(rows);
            }
            if let Some(Value::Array(triples)) = map.get_mut("triples") {
                sort_json_array(triples);
            }
            if let Some(Value::Object(results)) = map.get_mut("results")
                && let Some(Value::Array(bindings)) = results.get_mut("bindings")
            {
                sort_json_array(bindings);
            }
        }
    }
}

fn sort_json_array(items: &mut [Value]) {
    items.sort_by_cached_key(canonical_json_string);
}

fn canonical_json_string(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json_string(&map[k]));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json_string(item));
            }
            out.push(']');
            out
        }
        other => other.to_string(),
    }
}

fn canonical_query_payload(outcome: Outcome, sort_unordered: bool) -> String {
    let normalize_text = |raw: String| -> String {
        if let Ok(mut v) = serde_json::from_str::<Value>(&raw) {
            canonicalize_json(&mut v, sort_unordered);
            return canonical_json_string(&v);
        }
        let mut lines: Vec<&str> = raw.lines().filter(|l| !l.starts_with('#')).collect();
        if sort_unordered {
            lines.sort_unstable();
        }
        lines.join("\n")
    };
    match outcome {
        Outcome::Structured(mut v) => {
            canonicalize_json(&mut v, sort_unordered);
            canonical_json_string(&v)
        }
        Outcome::Text(t) => normalize_text(t),
        Outcome::Retained(r) => normalize_text(r.as_str().to_string()),
    }
}

/// Check whether ANY caller-visible quad on `ds` changed between commits `from` and `to`.
/// Returns `Some(false)` when guaranteed zero caller-visible changes occurred, `Some(true)`
/// when at least one visible change occurred, or `None` when history could not be compared.
fn caller_visible_dataset_changed(
    ds: &crate::state::Dataset,
    p: &Principal,
    from: u64,
    to: u64,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<bool> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    if let Ok(page) = ds.store.changes(from, &c_opts)
        && page.commits.last().map_or(from, |cc| cc.commit.seq) == to
        && page.commits.iter().all(|cc| cc.complete())
    {
        return Some(page.commits.iter().any(|cc| cc.added > 0 || cc.removed > 0));
    }
    // Exact caller-visible diff fallback (handles evidence visibility and state-dependent
    // triple protections where raw `changes()` is refused).
    let d_opts = DiffOptions {
        graph: None,
        max_quads: 1,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds.store.diff(&At::Commit(from), &At::Commit(to), &d_opts) {
        Ok(d) => Some(d.added > 0 || d.removed > 0),
        Err(sparkles::Error::BudgetExceeded(_)) => Some(true),
        Err(_) => None,
    }
}

/// Check whether `target` graph had any caller-visible change between `from` and `to`.
/// Returns `None` only when history is unretained or cancelled.
fn caller_visible_graph_changed(
    ds: &crate::state::Dataset,
    p: &Principal,
    target: &oxrdf::GraphName,
    from: u64,
    to: u64,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<bool> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    if let Ok(page) = ds.store.changes(from, &c_opts)
        && page.commits.last().map_or(from, |cc| cc.commit.seq) == to
        && page.commits.iter().all(|cc| cc.complete())
    {
        return Some(
            page.commits
                .iter()
                .any(|cc| cc.iter().any(|(_, q)| q.graph_name == *target)),
        );
    }
    // Exact bounded caller-visible diff for `target` (handles evidence visibility and
    // state-dependent triple protections without sample truncation).
    let d_opts = DiffOptions {
        graph: Some(target.clone()),
        max_quads: 1,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds.store.diff(&At::Commit(from), &At::Commit(to), &d_opts) {
        Ok(d) => Some(d.added > 0 || d.removed > 0),
        Err(sparkles::Error::BudgetExceeded(_)) => Some(true),
        Err(_) => None,
    }
}

fn quad_mentions_entity(q: &oxrdf::Quad, entity: &oxrdf::NamedNode) -> bool {
    matches!(&q.subject, oxrdf::NamedOrBlankNode::NamedNode(n) if n == entity)
        || q.predicate == *entity
        || matches!(&q.object, oxrdf::Term::NamedNode(n) if n == entity)
}

/// Check whether `entity` (in subject, predicate, or object position) had any
/// caller-visible change between `from` and `to`.
fn caller_visible_entity_changed(
    ds: &crate::state::Dataset,
    p: &Principal,
    entity: &oxrdf::NamedNode,
    from: u64,
    to: u64,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<bool> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    let graphs = p.view(&ds.name, Endpoint::Query);
    let c_opts = ChangesOptions {
        max_commits: 64,
        max_quads: 100_000,
        graphs: graphs.clone(),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
    };
    if let Ok(page) = ds.store.changes(from, &c_opts)
        && page.commits.last().map_or(from, |cc| cc.commit.seq) == to
        && page.commits.iter().all(|cc| cc.complete())
    {
        return Some(
            page.commits
                .iter()
                .any(|cc| cc.iter().any(|(_, q)| quad_mentions_entity(&q, entity))),
        );
    }
    // Exact bounded caller-visible diff across all graphs (handles evidence visibility
    // and state-dependent triple protections, including predicate matches).
    let d_opts = DiffOptions {
        graph: None,
        max_quads: 100_000,
        cancel: Some(cancel.clone()),
        cancellation: None,
        deadline: Some(deadline),
        graphs,
        terms: None,
    };
    match ds.store.diff(&At::Commit(from), &At::Commit(to), &d_opts) {
        Ok(d) => Some(d.iter().any(|(_, q)| quad_mentions_entity(&q, entity))),
        Err(_) => None,
    }
}

impl McpServer {
    /// The tools `p` may call, with the versions of the stored queries behind them.
    fn tools_state(&self, p: &Principal) -> u64 {
        let fixed: Vec<&str> = self.tools_for(p).iter().map(|t| t.name).collect();
        let stored: Vec<(String, u64)> = self
            .stored_tools(p)
            .into_iter()
            .map(|t| (t.name, t.stored.version.version))
            .collect();
        hash(&(fixed, stored))
    }

    /// The resources `p` may read.
    fn resources_state(&self, p: &Principal) -> u64 {
        let names: Vec<String> = self.visible(p).iter().map(|d| d.name.clone()).collect();
        hash(&names)
    }

    /// Evaluate the state of resource `uri` for `p` (`None`: not readable by `p`),
    /// updating `cursor` for data-change resources so unchanged commits cost O(1).
    fn resource_state_with_cursor(
        &self,
        p: &Principal,
        uri: &str,
        cursor: &mut Option<DataCursor>,
        deadline: Instant,
        cancel: &Arc<AtomicBool>,
    ) -> Option<u64> {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return cursor.map(|c| c.state);
        }
        let (name, kind, key) = parse_uri(uri)?;
        let ds = if kind == Kind::Branches {
            self.main_dataset(&p.clone().on_branch(None), Some(name))
                .ok()?
        } else {
            self.dataset(p, Some(name)).ok()?
        };
        // a dataset deleted and created again under its name is another one
        let instance = Arc::as_ptr(&ds) as usize;
        match kind {
            Kind::Schema => Some(hash(&(instance, ds.store.head_commit().seq))),
            Kind::Review => {
                let state = super::memory::pending::state(&self.state, &ds, p)?;
                Some(hash(&(instance, state)))
            }
            Kind::Branches => {
                // P2-7: any caller with read access to some branch of `ds` may watch its
                // scratch/handed-off branches resource regardless of `create_branch`.
                let default = self.shared.cfg.scratch_ttl;
                let state = super::branches::own_branches_state(&self.state, &ds, p, default);
                Some(hash(&(instance, state)))
            }
            Kind::Prefixes => Some(hash(&(instance, super::tools::dataset_prefixes(&ds)))),
            Kind::Query => {
                let query = key?;
                // the definition the caller may read as this resource, as `read_resource`
                // finds it: a query it cannot see changes nothing it is told
                let version = self
                    .stored_tools(p)
                    .into_iter()
                    .find(|t| t.dataset.name == ds.name && t.query == query)
                    .map(|t| t.stored.version.version);
                Some(hash(&(instance, version)))
            }
            Kind::Graph => {
                let target = parse_graph_target(key?)?;
                if !caller_reads_graph(p, &ds.name, &target) {
                    *cursor = None;
                    return None;
                }
                let head = ds.store.head_commit().seq;
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                {
                    return Some(c.state);
                }
                let (next_fp, next_rev) = match *cursor {
                    Some(c) if c.instance == instance && head > c.commit => {
                        match caller_visible_graph_changed(
                            &ds, p, &target, c.commit, head, deadline, cancel,
                        ) {
                            Some(true) => (
                                visible_graph_fingerprint(&ds, p, &target, deadline, cancel)
                                    .unwrap_or(c.extra),
                                c.revision.wrapping_add(1),
                            ),
                            Some(false) => (c.extra, c.revision),
                            // History unretained: fall back to full streaming multiset hash.
                            None => {
                                match visible_graph_fingerprint(&ds, p, &target, deadline, cancel) {
                                    Some(fp) if fp != c.extra => (fp, c.revision.wrapping_add(1)),
                                    Some(fp) => (fp, c.revision),
                                    None => return Some(c.state),
                                }
                            }
                        }
                    }
                    _ => (
                        visible_graph_fingerprint(&ds, p, &target, deadline, cancel).unwrap_or(0),
                        0,
                    ),
                };
                let state = hash(&(instance, next_rev));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: next_fp,
                    revision: next_rev,
                    state,
                });
                Some(state)
            }
            Kind::Entity => {
                let entity = parse_entity_target(key?)?;
                let head = ds.store.head_commit().seq;
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                {
                    return Some(c.state);
                }
                let (next_fp, next_rev) = match *cursor {
                    Some(c) if c.instance == instance && head > c.commit => {
                        match caller_visible_entity_changed(
                            &ds, p, &entity, c.commit, head, deadline, cancel,
                        ) {
                            Some(true) => (
                                visible_entity_fingerprint(&ds, p, &entity, deadline, cancel)
                                    .unwrap_or(c.extra),
                                c.revision.wrapping_add(1),
                            ),
                            Some(false) => (c.extra, c.revision),
                            // History unretained: fall back to full streaming multiset hash.
                            None => {
                                match visible_entity_fingerprint(&ds, p, &entity, deadline, cancel)
                                {
                                    Some(fp) if fp != c.extra => (fp, c.revision.wrapping_add(1)),
                                    Some(fp) => (fp, c.revision),
                                    None => return Some(c.state),
                                }
                            }
                        }
                    }
                    _ => (
                        visible_entity_fingerprint(&ds, p, &entity, deadline, cancel).unwrap_or(0),
                        0,
                    ),
                };
                let state = hash(&(instance, next_rev));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: next_fp,
                    revision: next_rev,
                    state,
                });
                Some(state)
            }
            Kind::QueryResults => {
                let query = key?;
                let tool = self.stored_tools(p).into_iter().find(|t| {
                    t.dataset.name == ds.name && t.query == query && t.is_result_eligible()
                })?;
                let head = ds.store.head_commit().seq;
                let ver = tool.stored.version.version;
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.commit == head
                    && c.extra == ver
                {
                    return Some(c.state);
                }
                // P1-4: gate re-evaluation on caller-visible changes so a hidden-only
                // commit never triggers re-evaluation or notification.
                if let Some(c) = *cursor
                    && c.instance == instance
                    && c.extra == ver
                    && head > c.commit
                    && caller_visible_dataset_changed(&ds, p, c.commit, head, deadline, cancel)
                        == Some(false)
                {
                    *cursor = Some(DataCursor { commit: head, ..c });
                    return Some(c.state);
                }
                let mut call = Call {
                    arrived: Instant::now(),
                    cancel: cancel.clone(),
                    request_id: "watch-query-results".into(),
                    principal: p.clone(),
                    headers: None,
                    held: None,
                    grant: None,
                    preparation: None,
                    stored_writes: None,
                };
                let mut args = Map::new();
                if !tool.stored.definition.parameters.contains_key("format") {
                    args.insert("format".into(), Value::String("json".into()));
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return cursor.map(|c| c.state);
                }
                if !tool
                    .stored
                    .definition
                    .parameters
                    .contains_key("timeoutSeconds")
                {
                    args.insert(
                        "timeoutSeconds".into(),
                        serde_json::json!(rem.as_secs_f64().max(0.05)),
                    );
                }
                let outcome = self.run_stored_query_def_now(&tool, args, &mut call).ok()?;
                let payload = canonical_query_payload(outcome, !tool.has_top_level_order());
                let state = hash(&(instance, ver, payload));
                *cursor = Some(DataCursor {
                    instance,
                    commit: head,
                    extra: ver,
                    revision: 0,
                    state,
                });
                Some(state)
            }
        }
    }

    /// Blocking watcher constructor (used by in-process tests). Sanitizes and deduplicates
    /// URIs and runs with the configured default timeout.
    #[cfg(test)]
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
                let state = self.resource_state_with_cursor(&p, &u, &mut cursor, deadline, cancel);
                (u, state, cursor)
            })
            .collect();
        Watcher {
            tools: w.tools.then(|| self.tools_state(&p)),
            resources: w.resources.then(|| self.resources_state(&p)),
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
            let tools = self.tools;
            let resources = self.resources;
            let states = self.states.clone();
            let deadline = Instant::now() + self.server.cfg().default_timeout();
            if let Ok((next_tools, next_resources, next_states, found)) =
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    look_blocking(&server, &p, tools, resources, states, deadline, &cancel)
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

fn look_blocking(
    s: &McpServer,
    p: &Principal,
    mut tools: Option<u64>,
    mut resources: Option<u64>,
    mut states: Vec<(String, Option<u64>, Option<DataCursor>)>,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> WatchSnap {
    let mut found = Vec::new();
    if let Some(last) = &mut tools {
        let now = s.tools_state(p);
        if now != *last {
            *last = now;
            found.push(Change::Tools);
        }
    }
    if let Some(last) = &mut resources {
        let now = s.resources_state(p);
        if now != *last {
            *last = now;
            found.push(Change::Resources);
        }
    }
    for (uri, last, cursor) in &mut states {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let now = s.resource_state_with_cursor(p, uri, cursor, deadline, cancel);
        // a resource the caller may not read reports nothing
        if now != *last && now.is_some() {
            found.push(Change::Updated(uri.clone()));
        }
        *last = now;
    }
    (tools, resources, states, found)
}

/// Order-independent multiset fingerprint over visible rows so unretained-history fallback
/// covers all visible triples without sample truncation (P2-4) under deadline/cancel.
fn multiset_rows_hash(
    snap: Arc<sparkles::store::Snapshot>,
    query: &str,
    opts: &sparkles::sparql::QueryOptions,
) -> Option<u64> {
    let rows = sparkles::sparql::query(snap, query, opts)
        .ok()?
        .rows()
        .ok()?;
    let mut count: u64 = 0;
    let mut xor_acc: u64 = 0;
    let mut sum_acc: u64 = 0;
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
    Some(hash(&(count, xor_acc, sum_acc)))
}

/// Caller-visible fallback fingerprint of a graph when commit history is unretained.
fn visible_graph_fingerprint(
    ds: &crate::state::Dataset,
    p: &Principal,
    target: &oxrdf::GraphName,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<u64> {
    let opts = sparkles::sparql::QueryOptions {
        graphs: p.view(&ds.name, Endpoint::Query),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let pattern = match target {
        oxrdf::GraphName::DefaultGraph => "{ ?s ?p ?o }".to_string(),
        oxrdf::GraphName::NamedNode(n) => format!("{{ GRAPH <{}> {{ ?s ?p ?o }} }}", n.as_str()),
        oxrdf::GraphName::BlankNode(_) => return Some(0),
    };
    multiset_rows_hash(
        ds.store.snapshot(),
        &format!("SELECT ?s ?p ?o WHERE {pattern}"),
        &opts,
    )
}

/// Caller-visible fallback fingerprint of an entity (including subject, predicate, and
/// object positions across default and visible named graphs) when history is unretained.
fn visible_entity_fingerprint(
    ds: &crate::state::Dataset,
    p: &Principal,
    entity: &oxrdf::NamedNode,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Option<u64> {
    let opts = sparkles::sparql::QueryOptions {
        graphs: p.view(&ds.name, Endpoint::Query),
        deadline: Some(deadline),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let iri = entity.as_str();
    let q = format!(
        "SELECT ?g ?s ?p ?o WHERE {{ \
            {{ BIND(<{iri}> AS ?s) ?s ?p ?o }} \
            UNION {{ BIND(<{iri}> AS ?p) ?s ?p ?o }} \
            UNION {{ BIND(<{iri}> AS ?o) ?s ?p ?o }} \
            UNION {{ GRAPH ?g {{ BIND(<{iri}> AS ?s) ?s ?p ?o }} }} \
            UNION {{ GRAPH ?g {{ BIND(<{iri}> AS ?p) ?s ?p ?o }} }} \
            UNION {{ GRAPH ?g {{ BIND(<{iri}> AS ?o) ?s ?p ?o }} }} \
        }}"
    );
    multiset_rows_hash(ds.store.snapshot(), &q, &opts)
}
