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
//! [`McpConfig::watch_interval`](super::McpConfig::watch_interval) and notifies when it
//! changed: the names of the tools it may call with the versions of the stored queries
//! behind them, the URIs of its resources, and per subscribed resource its dataset's head
//! commit, prefixes or stored query version. At most [`MAX_SUBSCRIPTIONS`] watch at once.

use super::context::{
    Kind, caller_reads_graph, parse_entity_target, parse_graph_target, parse_uri,
};
use super::{Call, McpServer, Outcome};
use crate::auth::{Endpoint, Principal};
use serde_json::{Map, Value};
use sparkles::store::ChangesOptions;
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Subscriptions and session watchers at once, over all callers.
pub const MAX_SUBSCRIPTIONS: usize = 64;

/// What a subscription asks for.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    pub tools: bool,
    pub resources: bool,
    /// resources whose updates it wants
    pub uris: Vec<String>,
}

/// What changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Tools,
    Resources,
    Updated(String),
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

/// Strip per-call volatile metadata before hashing a stored-query result snapshot.
fn strip_volatile(v: &mut Value) {
    if let Value::Object(map) = v {
        map.remove("elapsedMs");
        map.remove("commit");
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
    ) -> Option<u64> {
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
                if !self.allows(p, "create_branch") {
                    return None;
                }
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
                        let opts = ChangesOptions {
                            max_commits: 64,
                            max_quads: 100_000,
                            graphs: p.view(&ds.name, Endpoint::Query),
                            ..Default::default()
                        };
                        match ds.store.changes(c.commit, &opts) {
                            Ok(page)
                                if page.commits.last().map_or(c.commit, |cc| cc.commit.seq)
                                    == head
                                    && page.commits.iter().all(|cc| cc.complete()) =>
                            {
                                let touched = page
                                    .commits
                                    .iter()
                                    .any(|cc| cc.iter().any(|(_, q)| q.graph_name == target));
                                if touched {
                                    (
                                        visible_graph_fingerprint(&ds, p, &target),
                                        c.revision.wrapping_add(1),
                                    )
                                } else {
                                    (c.extra, c.revision)
                                }
                            }
                            // Unretained or oversized commit: fall back to a visible
                            // count+sample fingerprint so hidden writes never notify.
                            _ => {
                                let fp = visible_graph_fingerprint(&ds, p, &target);
                                if fp != c.extra {
                                    (fp, c.revision.wrapping_add(1))
                                } else {
                                    (fp, c.revision)
                                }
                            }
                        }
                    }
                    _ => (visible_graph_fingerprint(&ds, p, &target), 0),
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
                        let opts = ChangesOptions {
                            max_commits: 64,
                            max_quads: 100_000,
                            graphs: p.view(&ds.name, Endpoint::Query),
                            ..Default::default()
                        };
                        match ds.store.changes(c.commit, &opts) {
                            Ok(page)
                                if page.commits.last().map_or(c.commit, |cc| cc.commit.seq)
                                    == head
                                    && page.commits.iter().all(|cc| cc.complete()) =>
                            {
                                let touched = page.commits.iter().any(|cc| {
                                    cc.iter().any(|(_, q)| {
                                        matches!(&q.subject, oxrdf::NamedOrBlankNode::NamedNode(n) if n == &entity)
                                            || q.predicate == entity
                                            || matches!(&q.object, oxrdf::Term::NamedNode(n) if n == &entity)
                                    })
                                });
                                if touched {
                                    (
                                        visible_entity_fingerprint(&ds, p, &entity),
                                        c.revision.wrapping_add(1),
                                    )
                                } else {
                                    (c.extra, c.revision)
                                }
                            }
                            // Unretained or oversized commit: fall back to a visible
                            // entity fingerprint so hidden writes never notify.
                            _ => {
                                let fp = visible_entity_fingerprint(&ds, p, &entity);
                                if fp != c.extra {
                                    (fp, c.revision.wrapping_add(1))
                                } else {
                                    (fp, c.revision)
                                }
                            }
                        }
                    }
                    _ => (visible_entity_fingerprint(&ds, p, &entity), 0),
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
                    t.dataset.name == ds.name
                        && t.query == query
                        && t.kind != sparkles::stored::Kind::Update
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
                let mut call = Call {
                    arrived: Instant::now(),
                    cancel: Arc::new(AtomicBool::new(false)),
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
                    args.insert("format".into(), serde_json::Value::String("json".into()));
                }
                let outcome = self.run_now(&tool.name, args, &mut call).ok()?;
                let normalize = |raw: String| -> String {
                    if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) {
                        strip_volatile(&mut v);
                        return v.to_string();
                    }
                    raw.lines()
                        .filter(|l| !l.starts_with('#'))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let payload = match outcome {
                    Outcome::Structured(mut v) => {
                        strip_volatile(&mut v);
                        v.to_string()
                    }
                    Outcome::Text(t) => normalize(t),
                    Outcome::Retained(r) => normalize(r.as_str().to_string()),
                };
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

    /// A watcher of what `p` sees, for the changes `w` asks for.
    pub fn watcher(&self, p: Principal, w: &Watch) -> Watcher {
        let states = w
            .uris
            .iter()
            .map(|u| {
                let mut cursor = None;
                let state = self.resource_state_with_cursor(&p, u, &mut cursor);
                (u.clone(), state, cursor)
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
    /// The next change. It is cancel-safe: a change found is kept until returned.
    pub async fn next(&mut self) -> Change {
        loop {
            if let Some(c) = self.pending.pop_front() {
                return c;
            }
            tokio::time::sleep(self.server.cfg().watch_interval).await;
            let server = self.server.clone();
            let p = self.p.clone();
            let tools = self.tools;
            let resources = self.resources;
            let states = self.states.clone();
            if let Ok((next_tools, next_resources, next_states, found)) =
                tokio::task::spawn_blocking(move || {
                    look_blocking(&server, &p, tools, resources, states)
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
        let now = s.resource_state_with_cursor(p, uri, cursor);
        // a resource the caller may not read reports nothing
        if now != *last && now.is_some() {
            found.push(Change::Updated(uri.clone()));
        }
        *last = now;
    }
    (tools, resources, states, found)
}

/// Caller-visible fallback fingerprint of a graph when commit history is unretained.
fn visible_graph_fingerprint(
    ds: &crate::state::Dataset,
    p: &Principal,
    target: &oxrdf::GraphName,
) -> u64 {
    let opts = sparkles::sparql::QueryOptions {
        graphs: p.view(&ds.name, Endpoint::Query),
        ..Default::default()
    };
    let pattern = match target {
        oxrdf::GraphName::DefaultGraph => "{ ?s ?p ?o }".to_string(),
        oxrdf::GraphName::NamedNode(n) => format!("{{ GRAPH <{}> {{ ?s ?p ?o }} }}", n.as_str()),
        oxrdf::GraphName::BlankNode(_) => return 0,
    };
    let snap = ds.store.snapshot();
    let count = sparkles::sparql::query(
        snap.clone(),
        &format!("SELECT (COUNT(*) AS ?n) WHERE {pattern}"),
        &opts,
    )
    .ok()
    .and_then(|r| r.rows().ok())
    .and_then(|rows| {
        rows.into_iter()
            .next()?
            .values()
            .first()
            .and_then(Option::as_ref)
            .cloned()
    })
    .map(|t| t.to_string())
    .unwrap_or_default();
    let sample: Vec<String> = match sparkles::sparql::query(
        snap,
        &format!("SELECT ?s ?p ?o WHERE {pattern} ORDER BY ?s ?p ?o LIMIT 64"),
        &opts,
    )
    .ok()
    .and_then(|r| r.rows().ok())
    {
        Some(rows) => rows
            .into_iter()
            .map(|r| {
                r.values()
                    .iter()
                    .map(|v| v.as_ref().map_or_else(String::new, ToString::to_string))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect(),
        None => Vec::new(),
    };
    hash(&(count, sample))
}

/// Caller-visible fallback fingerprint of an entity when commit history is unretained.
fn visible_entity_fingerprint(
    ds: &crate::state::Dataset,
    p: &Principal,
    entity: &oxrdf::NamedNode,
) -> u64 {
    let opts = sparkles::sparql::QueryOptions {
        graphs: p.view(&ds.name, Endpoint::Query),
        ..Default::default()
    };
    let iri = entity.as_str();
    let q = format!(
        "SELECT ?g ?s ?p ?o WHERE {{ \
            {{ BIND(<{iri}> AS ?s) ?s ?p ?o }} \
            UNION {{ BIND(<{iri}> AS ?o) ?s ?p ?o }} \
            UNION {{ GRAPH ?g {{ BIND(<{iri}> AS ?s) ?s ?p ?o }} }} \
            UNION {{ GRAPH ?g {{ BIND(<{iri}> AS ?o) ?s ?p ?o }} }} \
        }} ORDER BY ?g ?s ?p ?o LIMIT 128"
    );
    let rows: Vec<String> = match sparkles::sparql::query(ds.store.snapshot(), &q, &opts)
        .ok()
        .and_then(|r| r.rows().ok())
    {
        Some(rows) => rows
            .into_iter()
            .map(|r| {
                r.values()
                    .iter()
                    .map(|v| v.as_ref().map_or_else(String::new, ToString::to_string))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect(),
        None => Vec::new(),
    };
    hash(&rows)
}
