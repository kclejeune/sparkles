//! Real-time co-editing in the Ontology Workbench (spec U12, roadmap item 629):
//! editor presence per `(dataset, branch, graph, entity)`, live SSE broadcast of presence
//! changes and committed entity-axiom deltas, and concurrent axiom-level merge on
//! `POST /$/ontology/{ds}/axioms`.

use super::*;
use crate::auth::{Endpoint, Kind, Level};
use axum::response::sse::{Event, KeepAlive, Sse};
use parking_lot::{Mutex, RwLock};
use sparkles::handles::ontology::{EditOutcome, EditRequest, OntologyRequest};
use sparkles::history::At;
use sparkles::owl::{Axiom, AxiomKind, ofn::Renderer};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

/// Default time before an editor session without a heartbeat expires.
pub const DEFAULT_PRESENCE_TTL: Duration = Duration::from_secs(45);
/// Maximum concurrent `(dataset, branch, graph, entity)` rooms tracked in memory.
pub const DEFAULT_MAX_ROOMS: usize = 256;
/// Maximum active editor sessions in one room.
pub const DEFAULT_MAX_EDITORS_PER_ROOM: usize = 32;
/// Maximum active editor sessions across the server.
pub const DEFAULT_MAX_TOTAL_SESSIONS: usize = 1_024;
/// Maximum concurrent co-editing SSE streams across the server.
pub const DEFAULT_MAX_STREAMS: usize = 256;
/// Maximum concurrent co-editing SSE streams in one room.
pub const DEFAULT_MAX_STREAMS_PER_ROOM: usize = 32;
/// Ring-buffer capacity per room broadcast channel.
pub const DEFAULT_BROADCAST_CAPACITY: usize = 64;
/// Maximum lifetime of one co-editing SSE stream before clean rotation.
pub const DEFAULT_MAX_STREAM_DURATION: Duration = Duration::from_secs(300);
/// Maximum axioms included in one broadcast delta event per side.
pub const DEFAULT_MAX_DELTA_AXIOMS: usize = 200;

const MAX_ENTITY_IRI_BYTES: usize = 2_048;
const MAX_SESSION_ID_BYTES: usize = 128;
const MAX_DISPLAY_NAME_BYTES: usize = 128;
const MAX_EDITING_AXIOM_BYTES: usize = 4_096;

/// Runtime bounds of [`CoeditHub`].
#[derive(Clone, Debug)]
pub struct CoeditLimits {
    pub presence_ttl: Duration,
    pub max_rooms: usize,
    pub max_editors_per_room: usize,
    pub max_total_sessions: usize,
    pub max_streams: usize,
    pub max_streams_per_room: usize,
    pub broadcast_capacity: usize,
    pub max_stream_duration: Duration,
    pub max_delta_axioms: usize,
}

impl Default for CoeditLimits {
    fn default() -> Self {
        Self {
            presence_ttl: DEFAULT_PRESENCE_TTL,
            max_rooms: DEFAULT_MAX_ROOMS,
            max_editors_per_room: DEFAULT_MAX_EDITORS_PER_ROOM,
            max_total_sessions: DEFAULT_MAX_TOTAL_SESSIONS,
            max_streams: DEFAULT_MAX_STREAMS,
            max_streams_per_room: DEFAULT_MAX_STREAMS_PER_ROOM,
            broadcast_capacity: DEFAULT_BROADCAST_CAPACITY,
            max_stream_duration: DEFAULT_MAX_STREAM_DURATION,
            max_delta_axioms: DEFAULT_MAX_DELTA_AXIOMS,
        }
    }
}

/// Identifies one co-editing room: dataset, branch, graph (empty for default), and entity IRI.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RoomKey {
    pub dataset: String,
    pub branch: String,
    pub graph: String,
    pub entity: String,
}

impl RoomKey {
    pub(crate) fn new(ds_name: &str, graph: &GraphRef, entity: &str) -> Self {
        let (dataset, branch) = crate::auth::split_branch(ds_name);
        let graph = match graph {
            GraphRef::Default => String::new(),
            GraphRef::Named(g) => g.clone(),
        };
        Self {
            dataset: dataset.to_string(),
            branch: branch.to_string(),
            graph,
            entity: entity.to_string(),
        }
    }

    fn graph_json(&self) -> Option<&str> {
        (!self.graph.is_empty()).then_some(self.graph.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PresenceMode {
    Viewing,
    Editing,
}

impl PresenceMode {
    fn parse(s: &str) -> ApiResult<Self> {
        match s {
            "viewing" => Ok(Self::Viewing),
            "editing" => Ok(Self::Editing),
            other => Err(bad(format!(
                "mode must be viewing or editing, not '{other}'"
            ))),
        }
    }
}

#[derive(Clone, Debug)]
struct EditorPresence {
    session_id: String,
    principal_id: String,
    user: String,
    display_name: String,
    mode: PresenceMode,
    editing_axiom: Option<String>,
    joined_at_ms: u64,
    last_seen: Instant,
    last_seen_ms: u64,
}

impl EditorPresence {
    fn view(&self) -> EditorView {
        EditorView {
            session_id: self.session_id.clone(),
            user: self.user.clone(),
            display_name: self.display_name.clone(),
            mode: self.mode,
            editing_axiom: self.editing_axiom.clone(),
            joined_at: self.joined_at_ms,
            last_seen: self.last_seen_ms,
        }
    }
}

/// Wire representation of an active editor in a room.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorView {
    pub session_id: String,
    pub user: String,
    pub display_name: String,
    pub mode: PresenceMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_axiom: Option<String>,
    pub joined_at: u64,
    pub last_seen: u64,
}

/// Wire representation of one axiom in a delta event.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct AxiomSummary {
    pub axiom: J,
    pub ofn: String,
}

#[derive(Clone, Debug)]
enum RoomEvent {
    Presence {
        action: &'static str,
        session_id: String,
        editors: Vec<EditorView>,
    },
    Delta {
        commit: u64,
        parent_commit: u64,
        author: Option<String>,
        message: Option<String>,
        graph: Option<String>,
        entity: String,
        added: Vec<AxiomSummary>,
        removed: Vec<AxiomSummary>,
        truncated: bool,
    },
}

struct RoomState {
    editors: BTreeMap<String, EditorPresence>,
    tx: broadcast::Sender<RoomEvent>,
    active_streams: usize,
}

#[derive(Default)]
struct HubInner {
    rooms: BTreeMap<RoomKey, RoomState>,
    total_sessions: usize,
    total_streams: usize,
}

/// Server-wide bounded registry of active Ontology Workbench co-editing rooms and streams.
pub struct CoeditHub {
    limits: RwLock<CoeditLimits>,
    inner: Mutex<HubInner>,
}

impl Default for CoeditHub {
    fn default() -> Self {
        Self::new(CoeditLimits::default())
    }
}

impl CoeditHub {
    pub fn new(limits: CoeditLimits) -> Self {
        Self {
            limits: RwLock::new(limits),
            inner: Mutex::new(HubInner::default()),
        }
    }

    pub fn limits(&self) -> CoeditLimits {
        self.limits.read().clone()
    }

    #[cfg(test)]
    pub(crate) fn set_limits(&self, limits: CoeditLimits) {
        *self.limits.write() = limits;
    }

    /// Prune expired sessions across all rooms and drop empty rooms with no active streams.
    fn prune_all(inner: &mut HubInner, ttl: Duration, now: Instant) {
        let mut empty_keys = Vec::new();
        for (key, room) in &mut inner.rooms {
            let expired: Vec<String> = room
                .editors
                .iter()
                .filter(|(_, e)| now.saturating_duration_since(e.last_seen) >= ttl)
                .map(|(id, _)| id.clone())
                .collect();
            if !expired.is_empty() {
                for id in &expired {
                    if room.editors.remove(id).is_some() {
                        inner.total_sessions = inner.total_sessions.saturating_sub(1);
                    }
                }
                let editors = sorted_views(&room.editors);
                for id in expired {
                    let _ = room.tx.send(RoomEvent::Presence {
                        action: "expired",
                        session_id: id,
                        editors: editors.clone(),
                    });
                }
            }
            if room.editors.is_empty() && room.active_streams == 0 {
                empty_keys.push(key.clone());
            }
        }
        for key in empty_keys {
            inner.rooms.remove(&key);
        }
    }

    /// Prune expired sessions in one room; returns whether the room still exists.
    fn prune_room(inner: &mut HubInner, key: &RoomKey, ttl: Duration, now: Instant) -> bool {
        let Some(room) = inner.rooms.get_mut(key) else {
            return false;
        };
        let expired: Vec<String> = room
            .editors
            .iter()
            .filter(|(_, e)| now.saturating_duration_since(e.last_seen) >= ttl)
            .map(|(id, _)| id.clone())
            .collect();
        if !expired.is_empty() {
            for id in &expired {
                if room.editors.remove(id).is_some() {
                    inner.total_sessions = inner.total_sessions.saturating_sub(1);
                }
            }
            let editors = sorted_views(&room.editors);
            for id in expired {
                let _ = room.tx.send(RoomEvent::Presence {
                    action: "expired",
                    session_id: id,
                    editors: editors.clone(),
                });
            }
        }
        if room.editors.is_empty() && room.active_streams == 0 {
            inner.rooms.remove(key);
            false
        } else {
            true
        }
    }

    fn list(&self, key: &RoomKey) -> (Vec<EditorView>, u64) {
        let limits = self.limits();
        let now = Instant::now();
        let mut inner = self.inner.lock();
        if !Self::prune_room(&mut inner, key, limits.presence_ttl, now) {
            return (Vec::new(), limits.presence_ttl.as_secs().max(1));
        }
        let editors = inner
            .rooms
            .get(key)
            .map(|r| sorted_views(&r.editors))
            .unwrap_or_default();
        (editors, limits.presence_ttl.as_secs().max(1))
    }

    #[allow(clippy::too_many_arguments)]
    fn join_or_heartbeat(
        &self,
        key: RoomKey,
        session_id: String,
        principal_id: String,
        user: String,
        display_name: String,
        mode: PresenceMode,
        editing_axiom: Option<String>,
    ) -> ApiResult<(Vec<EditorView>, u64)> {
        let limits = self.limits();
        let now = Instant::now();
        let now_ms = epoch_ms();
        let inner = &mut *self.inner.lock();
        Self::prune_room(inner, &key, limits.presence_ttl, now);

        let room_exists = inner.rooms.contains_key(&key);
        let session_exists = inner
            .rooms
            .get(&key)
            .is_some_and(|r| r.editors.contains_key(&session_id));

        // If an existing session is being updated, verify ownership.
        if let Some(existing) = inner
            .rooms
            .get(&key)
            .and_then(|r| r.editors.get(&session_id))
            && existing.principal_id != principal_id
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "session-owned-by-other",
                "that presence session belongs to another caller",
            ));
        }

        // Before rejecting on capacity, run a full sweep to reclaim expired sessions.
        if (!room_exists && inner.rooms.len() >= limits.max_rooms)
            || (!session_exists && inner.total_sessions >= limits.max_total_sessions)
        {
            Self::prune_all(inner, limits.presence_ttl, now);
        }

        if !room_exists && inner.rooms.len() >= limits.max_rooms {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-rooms",
                format!(
                    "co-editing room limit ({}) reached; try again later",
                    limits.max_rooms
                ),
            ));
        }
        if !session_exists && inner.total_sessions >= limits.max_total_sessions {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-sessions",
                format!(
                    "co-editing session limit ({}) reached; try again later",
                    limits.max_total_sessions
                ),
            ));
        }

        let room = inner.rooms.entry(key).or_insert_with(|| {
            let (tx, _) = broadcast::channel(limits.broadcast_capacity.max(8));
            RoomState {
                editors: BTreeMap::new(),
                tx,
                active_streams: 0,
            }
        });

        if !session_exists && room.editors.len() >= limits.max_editors_per_room {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-sessions",
                format!(
                    "too many active editors ({}) on this entity",
                    limits.max_editors_per_room
                ),
            ));
        }

        let action = if let Some(entry) = room.editors.get_mut(&session_id) {
            entry.display_name = display_name;
            entry.mode = mode;
            entry.editing_axiom = editing_axiom;
            entry.last_seen = now;
            entry.last_seen_ms = now_ms;
            "heartbeat"
        } else {
            room.editors.insert(
                session_id.clone(),
                EditorPresence {
                    session_id: session_id.clone(),
                    principal_id,
                    user,
                    display_name,
                    mode,
                    editing_axiom,
                    joined_at_ms: now_ms,
                    last_seen: now,
                    last_seen_ms: now_ms,
                },
            );
            inner.total_sessions = inner.total_sessions.saturating_add(1);
            "join"
        };

        let editors = sorted_views(&room.editors);
        let _ = room.tx.send(RoomEvent::Presence {
            action,
            session_id,
            editors: editors.clone(),
        });
        Ok((editors, limits.presence_ttl.as_secs().max(1)))
    }

    fn leave(
        &self,
        key: &RoomKey,
        session_id: &str,
        principal_id: &str,
        is_admin: bool,
    ) -> ApiResult<(bool, Vec<EditorView>)> {
        let limits = self.limits();
        let now = Instant::now();
        let inner = &mut *self.inner.lock();
        if !Self::prune_room(inner, key, limits.presence_ttl, now) {
            return Ok((false, Vec::new()));
        }
        let Some(room) = inner.rooms.get_mut(key) else {
            return Ok((false, Vec::new()));
        };
        if let Some(existing) = room.editors.get(session_id)
            && !is_admin
            && existing.principal_id != principal_id
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "session-owned-by-other",
                "that presence session belongs to another caller",
            ));
        }
        let removed = room.editors.remove(session_id).is_some();
        if removed {
            inner.total_sessions = inner.total_sessions.saturating_sub(1);
        }
        let editors = sorted_views(&room.editors);
        if removed {
            let _ = room.tx.send(RoomEvent::Presence {
                action: "leave",
                session_id: session_id.to_string(),
                editors: editors.clone(),
            });
        }
        if room.editors.is_empty() && room.active_streams == 0 {
            inner.rooms.remove(key);
        }
        Ok((removed, editors))
    }

    fn subscribe(
        self: &Arc<Self>,
        key: RoomKey,
        bound_session: Option<(String, String)>,
    ) -> ApiResult<(
        StreamGuard,
        broadcast::Receiver<RoomEvent>,
        Vec<EditorView>,
        u64,
    )> {
        let limits = self.limits();
        let now = Instant::now();
        let inner = &mut *self.inner.lock();
        Self::prune_room(inner, &key, limits.presence_ttl, now);

        let room_exists = inner.rooms.contains_key(&key);
        if !room_exists && inner.rooms.len() >= limits.max_rooms {
            Self::prune_all(inner, limits.presence_ttl, now);
        }
        if !room_exists && inner.rooms.len() >= limits.max_rooms {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-rooms",
                format!(
                    "co-editing room limit ({}) reached; try again later",
                    limits.max_rooms
                ),
            ));
        }
        if inner.total_streams >= limits.max_streams {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-streams",
                format!(
                    "co-editing stream limit ({}) reached; try again later",
                    limits.max_streams
                ),
            ));
        }

        let room = inner.rooms.entry(key.clone()).or_insert_with(|| {
            let (tx, _) = broadcast::channel(limits.broadcast_capacity.max(8));
            RoomState {
                editors: BTreeMap::new(),
                tx,
                active_streams: 0,
            }
        });
        if room.active_streams >= limits.max_streams_per_room {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-streams",
                format!(
                    "too many active co-editing streams ({}) on this entity",
                    limits.max_streams_per_room
                ),
            ));
        }

        room.active_streams = room.active_streams.saturating_add(1);
        inner.total_streams = inner.total_streams.saturating_add(1);
        let rx = room.tx.subscribe();
        let editors = sorted_views(&room.editors);
        let guard = StreamGuard {
            hub: Arc::clone(self),
            key,
            bound_session,
        };
        Ok((guard, rx, editors, limits.presence_ttl.as_secs().max(1)))
    }

    /// Broadcast a committed ontology edit to any subscribed co-editing rooms for
    /// `(dataset, branch, graph)` whose entity is touched by `outcome`.
    pub(super) fn broadcast_commit(
        &self,
        ds: &Dataset,
        graph: &GraphRef,
        principal: &Principal,
        outcome: &EditOutcome,
        entity_hint: Option<&str>,
        message: Option<&str>,
    ) {
        let (dataset, branch) = crate::auth::split_branch(&ds.name);
        let graph_str = match graph {
            GraphRef::Default => String::new(),
            GraphRef::Named(g) => g.clone(),
        };

        // Fast path: collect only subscribed entities in this `(dataset, branch, graph)`.
        let subscribed_entities: Vec<String> = {
            let inner = self.inner.lock();
            inner
                .rooms
                .iter()
                .filter(|(k, r)| {
                    r.active_streams > 0
                        && k.dataset == dataset
                        && k.branch == branch
                        && k.graph == graph_str
                })
                .map(|(k, _)| k.entity.clone())
                .collect()
        };
        if subscribed_entities.is_empty() {
            return;
        }

        let limits = self.limits();
        let r = Renderer::new(ds.store.prefixes());
        let author = Some(principal_display(principal, None).1);
        let commit = outcome.receipt.commit.seq;
        let parent_commit = commit.saturating_sub(1);
        let msg = message.map(str::to_string);
        let graph_json = (!graph_str.is_empty()).then(|| graph_str.clone());

        let mut events: Vec<(RoomKey, RoomEvent)> = Vec::new();
        for entity in subscribed_entities {
            let mut added = Vec::new();
            let mut removed = Vec::new();
            let mut truncated = false;
            for ax in &outcome.added_axioms {
                if ax.mentions(&entity) {
                    if added.len() < limits.max_delta_axioms {
                        added.push(axiom_summary(ax, &r));
                    } else {
                        truncated = true;
                    }
                }
            }
            for ax in &outcome.removed_axioms {
                if ax.mentions(&entity) {
                    if removed.len() < limits.max_delta_axioms {
                        removed.push(axiom_summary(ax, &r));
                    } else {
                        truncated = true;
                    }
                }
            }
            if added.is_empty() && removed.is_empty() && entity_hint != Some(entity.as_str()) {
                continue;
            }
            let key = RoomKey {
                dataset: dataset.to_string(),
                branch: branch.to_string(),
                graph: graph_str.clone(),
                entity: entity.clone(),
            };
            events.push((
                key,
                RoomEvent::Delta {
                    commit,
                    parent_commit,
                    author: author.clone(),
                    message: msg.clone(),
                    graph: graph_json.clone(),
                    entity,
                    added,
                    removed,
                    truncated,
                },
            ));
        }

        if events.is_empty() {
            return;
        }
        let inner = self.inner.lock();
        for (key, event) in events {
            if let Some(room) = inner.rooms.get(&key) {
                let _ = room.tx.send(event);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (usize, usize, usize) {
        let inner = self.inner.lock();
        (inner.rooms.len(), inner.total_sessions, inner.total_streams)
    }
}

struct StreamGuard {
    hub: Arc<CoeditHub>,
    key: RoomKey,
    bound_session: Option<(String, String)>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let inner = &mut *self.hub.inner.lock();
        inner.total_streams = inner.total_streams.saturating_sub(1);
        let Some(room) = inner.rooms.get_mut(&self.key) else {
            return;
        };
        room.active_streams = room.active_streams.saturating_sub(1);
        if let Some((sid, pid)) = &self.bound_session
            && room
                .editors
                .get(sid)
                .is_some_and(|e| e.principal_id == *pid)
            && room.editors.remove(sid).is_some()
        {
            inner.total_sessions = inner.total_sessions.saturating_sub(1);
            let editors = sorted_views(&room.editors);
            let _ = room.tx.send(RoomEvent::Presence {
                action: "leave",
                session_id: sid.clone(),
                editors,
            });
        }
        if room.editors.is_empty() && room.active_streams == 0 {
            inner.rooms.remove(&self.key);
        }
    }
}

fn sorted_views(editors: &BTreeMap<String, EditorPresence>) -> Vec<EditorView> {
    let mut list: Vec<EditorView> = editors.values().map(EditorPresence::view).collect();
    list.sort_by(|a, b| {
        a.joined_at
            .cmp(&b.joined_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    list
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u64::MAX as u128) as u64)
}

fn axiom_summary(ax: &Axiom, r: &Renderer) -> AxiomSummary {
    AxiomSummary {
        axiom: onto::wire::axiom_json(ax, None, r),
        ofn: r.axiom(ax),
    }
}

fn validate_entity_iri(raw: &str) -> ApiResult<String> {
    let iri = raw.trim().trim_start_matches('<').trim_end_matches('>');
    if iri.is_empty() {
        return Err(bad("entity must be an absolute IRI"));
    }
    if iri.len() > MAX_ENTITY_IRI_BYTES {
        return Err(bad(format!(
            "entity IRI exceeds {MAX_ENTITY_IRI_BYTES} bytes"
        )));
    }
    oxrdf::NamedNode::new(iri).map_err(|e| bad(format!("entity: invalid IRI {raw:?}: {e}")))?;
    Ok(iri.to_string())
}

fn validate_session_id(raw: &str) -> ApiResult<String> {
    let id = raw.trim();
    if id.is_empty() || id.len() > MAX_SESSION_ID_BYTES {
        return Err(bad(format!(
            "sessionId must be 1 to {MAX_SESSION_ID_BYTES} bytes"
        )));
    }
    if id.bytes().any(|b| b.is_ascii_control()) {
        return Err(bad("sessionId must not contain control characters"));
    }
    Ok(id.to_string())
}

fn principal_identity(p: &Principal) -> String {
    match p.kind {
        Kind::Local => "local".to_string(),
        _ => format!("{}:{}", p.kind.as_str(), p.name),
    }
}

fn principal_display(p: &Principal, requested: Option<&str>) -> (String, String) {
    let user = if p.kind == Kind::Local {
        "local".to_string()
    } else {
        p.name.to_string()
    };
    let display = if p.kind == Kind::Local {
        requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_DISPLAY_NAME_BYTES).collect())
            .unwrap_or_else(|| "local".to_string())
    } else {
        p.info
            .owner
            .as_ref()
            .and_then(|o| o.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| p.name.to_string())
    };
    (user, display)
}

fn graph_term(graph: &GraphRef) -> ApiResult<Option<oxrdf::Term>> {
    match graph {
        GraphRef::Default => Ok(None),
        GraphRef::Named(g) => {
            let node = oxrdf::NamedNode::new(g.as_str())
                .map_err(|e| bad(format!("graph: invalid IRI {g:?}: {e}")))?;
            Ok(Some(oxrdf::Term::NamedNode(node)))
        }
    }
}

/// Verify that `p` can read `graph` on `ds` through `Endpoint::Query`.
fn check_graph_read(
    p: &Principal,
    ds: &Dataset,
    graph: &GraphRef,
) -> ApiResult<Option<Arc<sparkles::access::GraphAccess>>> {
    let view = p.view(&ds.name, Endpoint::Query);
    let term = graph_term(graph)?;
    if let Some(access) = &view
        && !access.readable(term.as_ref())
    {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "graph-forbidden",
            "caller does not have read access to the requested graph",
        ));
    }
    Ok(view)
}

/// Verify that `p` can write to `graph` on `ds` through `Endpoint::Update`.
fn check_graph_write(
    st: &AppState,
    p: &Principal,
    ds: &Dataset,
    graph: &GraphRef,
) -> ApiResult<()> {
    if st.read_only {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "read-only",
            "server is read-only",
        ));
    }
    if ds.store.branch_protected() {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "protected-branch",
            "branch is protected against direct edits",
        ));
    }
    if p.kind != Kind::Local && !p.can_at(&ds.name, Endpoint::Update, Level::Write) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            "caller does not have write access on this dataset or branch",
        ));
    }
    let term = graph_term(graph)?;
    if let Some(access) = p.view(&ds.name, Endpoint::Update)
        && !access.writable(term.as_ref())
    {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "graph-forbidden",
            "caller does not have write access to the requested graph",
        ));
    }
    Ok(())
}

/// `GET /$/ontology/{ds}/coedit/presence?entity=IRI[&graph=GRAPH]`:
/// list active co-editors on one entity in a dataset/branch/graph.
pub(in crate::http) async fn presence_get(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let entity = validate_entity_iri(
        params
            .get("entity")
            .ok_or_else(|| bad("entity names the entity IRI"))?,
    )?;
    let graph = match params.get("graph") {
        None | Some("") => GraphRef::Default,
        Some(g) => graph_ref(g)?,
    };
    let _ = check_graph_read(&p, &ds, &graph)?;
    let key = RoomKey::new(&ds.name, &graph, &entity);
    let (editors, ttl_seconds) = st.coedit.list(&key);
    Ok(Json(json!({
        "dataset": key.dataset,
        "branch": key.branch,
        "graph": key.graph_json(),
        "entity": key.entity,
        "ttlSeconds": ttl_seconds,
        "editors": editors,
    }))
    .into_response())
}

/// `POST /$/ontology/{ds}/coedit/presence`:
/// join or refresh presence on one entity in a dataset/branch/graph.
pub(in crate::http) async fn presence_post(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    bytes: Bytes,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let o = body_object(
        &bytes,
        &[
            "entity",
            "graph",
            "sessionId",
            "displayName",
            "mode",
            "editingAxiom",
        ],
    )?;
    let entity = match o.get("entity") {
        Some(J::String(s)) => validate_entity_iri(s)?,
        _ => return Err(bad("entity must be an absolute IRI")),
    };
    let graph = match o.get("graph") {
        None | Some(J::Null) => GraphRef::Default,
        Some(J::String(s)) if s.is_empty() => GraphRef::Default,
        Some(J::String(s)) => graph_ref(s)?,
        Some(_) => return Err(bad("graph must be a string or null")),
    };
    let session_id = match o.get("sessionId") {
        Some(J::String(s)) => validate_session_id(s)?,
        _ => return Err(bad("sessionId must be a non-empty string")),
    };
    let requested_display = match o.get("displayName") {
        None | Some(J::Null) => None,
        Some(J::String(s)) => {
            if s.len() > MAX_DISPLAY_NAME_BYTES {
                return Err(bad(format!(
                    "displayName exceeds {MAX_DISPLAY_NAME_BYTES} bytes"
                )));
            }
            Some(s.as_str())
        }
        Some(_) => return Err(bad("displayName must be a string")),
    };
    let mode = match o.get("mode") {
        None | Some(J::Null) => PresenceMode::Viewing,
        Some(J::String(s)) => PresenceMode::parse(s)?,
        Some(_) => return Err(bad("mode must be viewing or editing")),
    };
    let editing_axiom = match o.get("editingAxiom") {
        None | Some(J::Null) => None,
        Some(J::String(s)) => {
            if s.len() > MAX_EDITING_AXIOM_BYTES {
                return Err(bad(format!(
                    "editingAxiom exceeds {MAX_EDITING_AXIOM_BYTES} bytes"
                )));
            }
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => return Err(bad("editingAxiom must be a string or null")),
    };

    let _ = check_graph_read(&p, &ds, &graph)?;
    if mode == PresenceMode::Editing || editing_axiom.is_some() {
        check_graph_write(&st, &p, &ds, &graph)?;
    }

    let principal_id = principal_identity(&p);
    let (user, display_name) = principal_display(&p, requested_display);
    let key = RoomKey::new(&ds.name, &graph, &entity);
    let (editors, ttl_seconds) = st.coedit.join_or_heartbeat(
        key.clone(),
        session_id.clone(),
        principal_id,
        user,
        display_name,
        mode,
        editing_axiom,
    )?;

    Ok(Json(json!({
        "dataset": key.dataset,
        "branch": key.branch,
        "graph": key.graph_json(),
        "entity": key.entity,
        "sessionId": session_id,
        "ttlSeconds": ttl_seconds,
        "editors": editors,
    }))
    .into_response())
}

/// `DELETE /$/ontology/{ds}/coedit/presence?entity=IRI&sessionId=ID[&graph=GRAPH]`:
/// remove an active presence session.
pub(in crate::http) async fn presence_delete(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let entity = validate_entity_iri(
        params
            .get("entity")
            .ok_or_else(|| bad("entity names the entity IRI"))?,
    )?;
    let session_id = validate_session_id(
        params
            .get("sessionId")
            .ok_or_else(|| bad("sessionId names the session to remove"))?,
    )?;
    let graph = match params.get("graph") {
        None | Some("") => GraphRef::Default,
        Some(g) => graph_ref(g)?,
    };
    let _ = check_graph_read(&p, &ds, &graph)?;
    let key = RoomKey::new(&ds.name, &graph, &entity);
    let principal_id = principal_identity(&p);
    let is_admin = p.kind == Kind::Local || p.level(&ds.name) == Some(Level::Admin);
    let (removed, editors) = st
        .coedit
        .leave(&key, &session_id, &principal_id, is_admin)?;
    Ok(Json(json!({
        "removed": removed,
        "editors": editors,
    }))
    .into_response())
}

struct CoeditStream {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    graph: GraphRef,
    key: RoomKey,
    principal: Principal,
    hides_triples: bool,
    _guard: StreamGuard,
    rx: broadcast::Receiver<RoomEvent>,
    initial: Option<Event>,
    until: Instant,
    done: bool,
}

impl CoeditStream {
    async fn next(mut self) -> Option<(Result<Event, std::convert::Infallible>, Self)> {
        loop {
            if !self.st.access_current(&self.principal) {
                if self.done {
                    return None;
                }
                self.done = true;
                let e = Event::default().event("error").data(
                    json!({
                        "error": "the access policy, a disclosure registry or the caller's credential changed or expired; reconnect to read under the new rules",
                        "code": "access-changed",
                    })
                    .to_string(),
                );
                return Some((Ok(e), self));
            }
            if let Some(ev) = self.initial.take() {
                return Some((Ok(ev), self));
            }
            if self.done
                || Instant::now() >= self.until
                || self.st.phase() == crate::obs::Phase::Draining
            {
                return None;
            }
            let tick = (self.until - Instant::now()).min(Duration::from_secs(1));
            let recv = tokio::time::timeout(tick, self.rx.recv()).await;
            match recv {
                Err(_) => {
                    // Periodic wakeup to check draining, TTL, and access revocation.
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return None;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    let (editors, ttl_seconds) = self.st.coedit.list(&self.key);
                    let head = self.ds.store.snapshot().commit;
                    let ev = Event::default().event("resync").data(
                        json!({
                            "dataset": self.key.dataset,
                            "branch": self.key.branch,
                            "graph": self.key.graph_json(),
                            "entity": self.key.entity,
                            "headCommit": head,
                            "ttlSeconds": ttl_seconds,
                            "editors": editors,
                        })
                        .to_string(),
                    );
                    return Some((Ok(ev), self));
                }
                Ok(Ok(RoomEvent::Presence {
                    action,
                    session_id,
                    editors,
                })) => {
                    let ev = Event::default().event("presence").data(
                        json!({
                            "action": action,
                            "sessionId": session_id,
                            "dataset": self.key.dataset,
                            "branch": self.key.branch,
                            "graph": self.key.graph_json(),
                            "entity": self.key.entity,
                            "editors": editors,
                        })
                        .to_string(),
                    );
                    return Some((Ok(ev), self));
                }
                Ok(Ok(RoomEvent::Delta {
                    commit,
                    parent_commit,
                    author,
                    message,
                    graph,
                    entity,
                    added,
                    removed,
                    truncated,
                })) => {
                    // Never leak hidden triples: when triple protections are active for
                    // this subscriber, recompute the entity diff through the subscriber's
                    // own masked view and suppress the event if nothing visible changed.
                    let (added, removed, truncated) = if self.hides_triples {
                        match self
                            .masked_entity_delta(parent_commit, commit, &entity)
                            .await
                        {
                            Some((a, r, t)) if !a.is_empty() || !r.is_empty() => (a, r, t),
                            _ => continue,
                        }
                    } else {
                        (added, removed, truncated)
                    };
                    let ev = Event::default().event("delta").id(commit.to_string()).data(
                        json!({
                            "commit": commit,
                            "parentCommit": parent_commit,
                            "author": author,
                            "message": message,
                            "dataset": self.key.dataset,
                            "branch": self.key.branch,
                            "graph": graph,
                            "entity": entity,
                            "added": added,
                            "removed": removed,
                            "truncated": truncated,
                        })
                        .to_string(),
                    );
                    return Some((Ok(ev), self));
                }
            }
        }
    }

    async fn masked_entity_delta(
        &self,
        from: u64,
        to: u64,
        entity: &str,
    ) -> Option<(Vec<AxiomSummary>, Vec<AxiomSummary>, bool)> {
        let ds = Arc::clone(&self.ds);
        let st = Arc::clone(&self.st);
        let p = self.principal.clone();
        let graph = self.graph.clone();
        let entity = entity.to_string();
        let max_axioms = self.st.coedit.limits().max_delta_axioms;
        tokio::task::spawn_blocking(move || {
            let req = OntologyRequest {
                graphs: vec![graph],
                imports: ImportMode::None,
                mode: owl::Mode::Lenient,
                at: None,
                inferences: false,
                import_targets: Default::default(),
            };
            let opts = CallerContext::for_caller(&st, &ds, &p)
                .options(&Params(Vec::new()), Endpoint::Query);
            let d = ds
                .dataset
                .ontology()
                .diff(&req, &At::Commit(from), &At::Commit(to), true, &opts)
                .ok()?;
            let r = Renderer::new(ds.store.prefixes());
            let mut added = Vec::new();
            let mut removed = Vec::new();
            let mut truncated = false;
            for c in &d.added {
                if c.axiom.mentions(&entity) {
                    if added.len() < max_axioms {
                        added.push(axiom_summary(&c.axiom, &r));
                    } else {
                        truncated = true;
                    }
                }
            }
            for c in &d.removed {
                if c.axiom.mentions(&entity) {
                    if removed.len() < max_axioms {
                        removed.push(axiom_summary(&c.axiom, &r));
                    } else {
                        truncated = true;
                    }
                }
            }
            Some((added, removed, truncated))
        })
        .await
        .ok()
        .flatten()
    }
}

/// `GET /$/ontology/{ds}/coedit/stream?entity=IRI[&graph=GRAPH][&sessionId=ID]`:
/// SSE stream of presence changes and committed entity-axiom deltas.
pub(in crate::http) async fn stream(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let entity = validate_entity_iri(
        params
            .get("entity")
            .ok_or_else(|| bad("entity names the entity IRI"))?,
    )?;
    let graph = match params.get("graph") {
        None | Some("") => GraphRef::Default,
        Some(g) => graph_ref(g)?,
    };
    let bound_session = match params.get("sessionId") {
        None | Some("") => None,
        Some(s) => Some((validate_session_id(s)?, principal_identity(&p))),
    };
    let view = check_graph_read(&p, &ds, &graph)?;
    let hides_triples = view.as_ref().is_some_and(|v| v.hides_triples());

    let key = RoomKey::new(&ds.name, &graph, &entity);
    let (guard, rx, editors, ttl_seconds) = st.coedit.subscribe(key.clone(), bound_session)?;
    let head = ds.store.snapshot().commit;
    let initial = Event::default().event("presence").data(
        json!({
            "action": "snapshot",
            "dataset": key.dataset,
            "branch": key.branch,
            "graph": key.graph_json(),
            "entity": key.entity,
            "headCommit": head,
            "ttlSeconds": ttl_seconds,
            "editors": editors,
        })
        .to_string(),
    );
    let max_duration = st.coedit.limits().max_stream_duration;
    let state = CoeditStream {
        st,
        ds,
        graph,
        key,
        principal: p,
        hides_triples,
        _guard: guard,
        rx,
        initial: Some(initial),
        until: Instant::now() + max_duration,
        done: false,
    };
    let events = futures_util::stream::unfold(state, CoeditStream::next);
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

// ---------------------------------------------------------------------------
// Concurrent axiom-level merge on `POST /$/ontology/{ds}/axioms`
// ---------------------------------------------------------------------------

/// One deterministic conflict reported when a concurrent edit touches the same axiom or
/// removes an entity being edited.
#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct MergeConflict {
    pub kind: &'static str,
    pub axiom: J,
    pub ofn: String,
    pub message: String,
}

/// Metadata attached to a merged edit response.
#[derive(Clone, Debug)]
pub(super) struct MergeOutcome {
    pub merged: bool,
    pub base_commit: u64,
    pub remote_added: Vec<Axiom>,
    pub remote_removed: Vec<Axiom>,
}

/// Failure modes while planning a concurrent axiom-level merge under the writer lock.
pub(super) enum MergePlanError {
    HeadMoved {
        base: u64,
        head: u64,
    },
    BaseUnavailable {
        base: u64,
        reason: String,
    },
    Conflict {
        base_commit: u64,
        head_commit: u64,
        conflicts: Vec<MergeConflict>,
        remote_added: Vec<Axiom>,
        remote_removed: Vec<Axiom>,
    },
    Store(Error),
}

impl MergePlanError {
    pub(super) fn into_api_error(self, ds: &Dataset) -> ApiError {
        let r = Renderer::new(ds.store.prefixes());
        match self {
            MergePlanError::HeadMoved { base, head } => ApiError(
                StatusCode::CONFLICT,
                json!({
                    "error": format!("base commit {base} is ahead of current head commit {head}"),
                    "code": "head-moved",
                    "baseCommit": base,
                    "headCommit": head,
                }),
            ),
            MergePlanError::BaseUnavailable { base, reason } => ApiError(
                StatusCode::CONFLICT,
                json!({
                    "error": format!("base commit {base} is not available for merge: {reason}"),
                    "code": "merge-base-unavailable",
                    "baseCommit": base,
                }),
            ),
            MergePlanError::Conflict {
                base_commit,
                head_commit,
                conflicts,
                remote_added,
                remote_removed,
            } => ApiError(
                StatusCode::CONFLICT,
                json!({
                    "error": format!(
                        "concurrent edit conflict between commit {base_commit} and commit {head_commit}"
                    ),
                    "code": "coedit-conflict",
                    "baseCommit": base_commit,
                    "headCommit": head_commit,
                    "conflicts": conflicts,
                    "remoteAdded": remote_added.iter().map(|a| axiom_summary(a, &r)).collect::<Vec<_>>(),
                    "remoteRemoved": remote_removed.iter().map(|a| axiom_summary(a, &r)).collect::<Vec<_>>(),
                }),
            ),
            MergePlanError::Store(e) => ontology_error(e),
        }
    }
}

/// Plan a concurrent axiom-level merge BEFORE acquiring the writer lock.
///
/// Reads the current head snapshot lock-free (`checked_head`), diffs `target_graph`
/// between `base_commit` and `checked_head` without holding the writer lock, and checks
/// for axiom-level conflicts. The caller then commits under the writer lock while
/// verifying that `opened.snapshot.commit == checked_head` (retrying if another commit
/// raced in between).
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_concurrent_merge(
    ds: &Dataset,
    req: &OntologyRequest,
    target_graph: &GraphRef,
    edit: &EditRequest,
    base_commit: u64,
    entity_hint: Option<&str>,
    opts: &QueryOptions,
) -> std::result::Result<(u64, MergeOutcome), MergePlanError> {
    let head_snap = ds.store.snapshot();
    let head_commit = head_snap.commit;
    if base_commit > head_commit {
        return Err(MergePlanError::HeadMoved {
            base: base_commit,
            head: head_commit,
        });
    }
    if base_commit == head_commit {
        return Ok((
            head_commit,
            MergeOutcome {
                merged: false,
                base_commit,
                remote_added: Vec::new(),
                remote_removed: Vec::new(),
            },
        ));
    }

    let diff_req = OntologyRequest {
        graphs: vec![target_graph.clone()],
        imports: ImportMode::None,
        mode: req.mode,
        at: None,
        inferences: false,
        import_targets: Default::default(),
    };
    let diff = ds
        .dataset
        .ontology()
        .diff(
            &diff_req,
            &At::Commit(base_commit),
            &At::Commit(head_commit),
            true,
            opts,
        )
        .map_err(|e| match e {
            Error::NotFound(m) | Error::Invalid(m) => MergePlanError::BaseUnavailable {
                base: base_commit,
                reason: m,
            },
            other => MergePlanError::Store(other),
        })?;

    let mut head_req = diff_req.clone();
    head_req.at = Some(At::Commit(head_commit));
    let opened = ds
        .dataset
        .ontology()
        .open(&head_req, opts)
        .map_err(MergePlanError::Store)?;

    let remote_added: Vec<Axiom> = diff.added.into_iter().map(|c| c.axiom).collect();
    let remote_removed: Vec<Axiom> = diff.removed.into_iter().map(|c| c.axiom).collect();

    let remote_removed_set: HashSet<&Axiom> = remote_removed.iter().collect();
    let r = Renderer::new(ds.store.prefixes());
    let mut conflicts: Vec<MergeConflict> = Vec::new();

    // 1. Local remove of an axiom that a concurrent commit already removed or modified.
    for ax in &edit.remove {
        let present_at_head = opened.contains_axiom(ax).map_err(MergePlanError::Store)?;
        if remote_removed_set.contains(ax) || !present_at_head {
            let ofn = r.axiom(ax);
            conflicts.push(MergeConflict {
                kind: "axiom-removed-remotely",
                axiom: onto::wire::axiom_json(ax, None, &r),
                ofn: ofn.clone(),
                message: format!("axiom was removed or modified by a concurrent commit: {ofn}"),
            });
        }
    }

    // 2. Local add whose unannotated axiom core matches a remotely added axiom with
    //    different axiom annotations.
    for ax in &edit.add {
        for rem in &remote_added {
            if rem.kind == ax.kind && rem.annotations != ax.annotations {
                let ofn = r.axiom(rem);
                conflicts.push(MergeConflict {
                    kind: "axiom-modified-remotely",
                    axiom: onto::wire::axiom_json(rem, None, &r),
                    ofn: ofn.clone(),
                    message: format!(
                        "axiom was concurrently added with different annotations: {ofn}"
                    ),
                });
            }
        }
    }

    // 3. Remote removal of an entity declaration while local edit adds axioms about it
    //    (unless the local edit explicitly re-declares it).
    let local_redeclared: HashSet<&str> = edit
        .add
        .iter()
        .filter_map(|ax| match &ax.kind {
            AxiomKind::Declaration(e) => Some(e.iri().as_str()),
            _ => None,
        })
        .collect();
    for rem in &remote_removed {
        if let AxiomKind::Declaration(e) = &rem.kind {
            let iri = e.iri().as_str();
            let touched = entity_hint == Some(iri) || edit.add.iter().any(|ax| ax.mentions(iri));
            if touched && !local_redeclared.contains(iri) {
                let ofn = r.axiom(rem);
                conflicts.push(MergeConflict {
                    kind: "entity-removed-remotely",
                    axiom: onto::wire::axiom_json(rem, None, &r),
                    ofn,
                    message: format!("entity <{iri}> was removed by a concurrent commit"),
                });
            }
        }
    }

    // Deterministic ordering for conflict reports.
    conflicts.sort_by(|a, b| a.kind.cmp(b.kind).then_with(|| a.ofn.cmp(&b.ofn)));

    let filter_entity = |axioms: Vec<Axiom>| -> Vec<Axiom> {
        match entity_hint {
            Some(iri) => axioms.into_iter().filter(|a| a.mentions(iri)).collect(),
            None => axioms,
        }
    };

    if !conflicts.is_empty() {
        return Err(MergePlanError::Conflict {
            base_commit,
            head_commit,
            conflicts,
            remote_added: filter_entity(remote_added),
            remote_removed: filter_entity(remote_removed),
        });
    }

    Ok((
        head_commit,
        MergeOutcome {
            merged: true,
            base_commit,
            remote_added: filter_entity(remote_added),
            remote_removed: filter_entity(remote_removed),
        },
    ))
}

#[cfg(test)]
#[path = "coedit_tests.rs"]
mod tests;
