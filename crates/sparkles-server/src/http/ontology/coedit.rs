//! Real-time co-editing in the Ontology Workbench (spec U12, roadmap item 629):
//! editor presence per `(branch, graph, entity)`, live SSE broadcast of presence
//! changes and committed entity-axiom deltas, and concurrent axiom-level merge on
//! `POST /$/ontology/{ds}/axioms`.
//!
//! A room is keyed by the store's branch id, so a branch never shares a room with `main`
//! or with an earlier branch of the same name. Presence carries no axiom text. A delta
//! carries the writer's axiom lists only when the write's mutation scope is exactly the
//! room's graph and the subscriber reads everything; every other subscriber recomputes
//! the entity's change from history through its own view.

use super::*;
use crate::auth::{Endpoint, Kind, Level};
use axum::response::sse::{Event, KeepAlive, Sse};
use parking_lot::{Mutex, RwLock};
use sparkles::handles::ontology::{EditOutcome, EditRequest, OntologyRequest};
use sparkles::history::At;
use sparkles::owl::{Annotation, Axiom, AxiomKind, AxiomType, ofn::Renderer};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Semaphore, broadcast};

/// Default time before an editor session without a heartbeat expires.
pub const DEFAULT_PRESENCE_TTL: Duration = Duration::from_secs(45);
/// Maximum concurrent `(branch, graph, entity)` rooms tracked in memory.
pub const DEFAULT_MAX_ROOMS: usize = 256;
/// Maximum active editor sessions in one room.
pub const DEFAULT_MAX_EDITORS_PER_ROOM: usize = 32;
/// Maximum active editor sessions across the server.
pub const DEFAULT_MAX_TOTAL_SESSIONS: usize = 1_024;
/// Maximum active editor sessions of one authenticated principal.
pub const DEFAULT_MAX_SESSIONS_PER_PRINCIPAL: usize = 64;
/// Maximum concurrent co-editing SSE streams across the server.
pub const DEFAULT_MAX_STREAMS: usize = 256;
/// Maximum concurrent co-editing SSE streams in one room.
pub const DEFAULT_MAX_STREAMS_PER_ROOM: usize = 32;
/// Maximum concurrent co-editing SSE streams of one authenticated principal.
pub const DEFAULT_MAX_STREAMS_PER_PRINCIPAL: usize = 16;
/// Ring-buffer capacity per room broadcast channel.
pub const DEFAULT_BROADCAST_CAPACITY: usize = 32;
/// Maximum lifetime of one co-editing SSE stream before clean rotation.
pub const DEFAULT_MAX_STREAM_DURATION: Duration = Duration::from_secs(300);
/// Maximum axioms included in one delta event per side, and in a merge reply's lists.
pub const DEFAULT_MAX_DELTA_AXIOMS: usize = 200;
/// Maximum serialized bytes of the axioms one delta event carries.
pub const DEFAULT_MAX_DELTA_BYTES: usize = 256 << 10;
/// Maximum bytes of delta content retained across every room's ring buffer.
pub const DEFAULT_MAX_RETAINED_BYTES: usize = 16 << 20;
/// Maximum historical recomputations running at once across the server.
pub const DEFAULT_MAX_RECOMPUTES: usize = 4;
/// Time limit of one historical recomputation, including its wait for a slot.
pub const DEFAULT_RECOMPUTE_TIMEOUT: Duration = Duration::from_secs(20);

const MAX_ENTITY_IRI_BYTES: usize = 2_048;
const MAX_SESSION_ID_BYTES: usize = 128;
const MAX_DISPLAY_NAME_BYTES: usize = 128;
/// The identity of every caller when authentication is off, which no per-principal cap
/// applies to.
const LOCAL_ID: &str = "local";

/// Runtime bounds of [`CoeditHub`].
#[derive(Clone, Debug)]
pub struct CoeditLimits {
    pub presence_ttl: Duration,
    pub max_rooms: usize,
    pub max_editors_per_room: usize,
    pub max_total_sessions: usize,
    pub max_sessions_per_principal: usize,
    pub max_streams: usize,
    pub max_streams_per_room: usize,
    pub max_streams_per_principal: usize,
    pub broadcast_capacity: usize,
    pub max_stream_duration: Duration,
    pub max_delta_axioms: usize,
    pub max_delta_bytes: usize,
    pub max_retained_bytes: usize,
    pub recompute_timeout: Duration,
}

impl Default for CoeditLimits {
    fn default() -> Self {
        Self {
            presence_ttl: DEFAULT_PRESENCE_TTL,
            max_rooms: DEFAULT_MAX_ROOMS,
            max_editors_per_room: DEFAULT_MAX_EDITORS_PER_ROOM,
            max_total_sessions: DEFAULT_MAX_TOTAL_SESSIONS,
            max_sessions_per_principal: DEFAULT_MAX_SESSIONS_PER_PRINCIPAL,
            max_streams: DEFAULT_MAX_STREAMS,
            max_streams_per_room: DEFAULT_MAX_STREAMS_PER_ROOM,
            max_streams_per_principal: DEFAULT_MAX_STREAMS_PER_PRINCIPAL,
            broadcast_capacity: DEFAULT_BROADCAST_CAPACITY,
            max_stream_duration: DEFAULT_MAX_STREAM_DURATION,
            max_delta_axioms: DEFAULT_MAX_DELTA_AXIOMS,
            max_delta_bytes: DEFAULT_MAX_DELTA_BYTES,
            max_retained_bytes: DEFAULT_MAX_RETAINED_BYTES,
            recompute_timeout: DEFAULT_RECOMPUTE_TIMEOUT,
        }
    }
}

/// Identifies one co-editing room: the store's branch id (the dataset id for `main`),
/// the graph (empty for the default graph) and the entity IRI. Names stay out of the key,
/// since a branch rename keeps its id and a branch made again under an old name gets a
/// new one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct RoomKey {
    pub branch_id: uuid::Uuid,
    pub graph: String,
    pub entity: String,
}

impl RoomKey {
    pub(crate) fn new(ds: &Dataset, graph: &GraphRef, entity: &str) -> Self {
        Self {
            branch_id: ds.store.branch_id(),
            graph: graph_str(graph),
            entity: entity.to_string(),
        }
    }

    fn graph_json(&self) -> Option<&str> {
        (!self.graph.is_empty()).then_some(self.graph.as_str())
    }
}

fn graph_str(graph: &GraphRef) -> String {
    match graph {
        GraphRef::Default => String::new(),
        GraphRef::Named(g) => g.clone(),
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
    pub joined_at: u64,
    pub last_seen: u64,
}

/// Wire representation of one axiom in a delta event.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct AxiomSummary {
    pub axiom: J,
    pub ofn: String,
}

/// The axioms of one delta, capped by count and bytes.
#[derive(Clone, Debug, Default)]
struct Delta {
    added: Vec<AxiomSummary>,
    removed: Vec<AxiomSummary>,
    truncated: bool,
}

impl Delta {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && !self.truncated
    }
}

/// Bytes of delta content held by the room rings, released when the last copy of the
/// event is dropped.
struct Retained {
    bytes: usize,
    counter: Arc<AtomicUsize>,
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// One committed change that touches a room's entity.
struct DeltaEvent {
    commit: u64,
    parent_commit: u64,
    author: Option<String>,
    message: Option<String>,
    graph: Option<String>,
    entity: String,
    /// the writer's axiom lists for the room's graph, or `None` when each subscriber
    /// recomputes the change from history
    content: Option<Delta>,
    _retained: Option<Retained>,
}

#[derive(Clone)]
enum RoomEvent {
    Presence {
        action: &'static str,
        session_id: String,
        editors: Arc<Vec<EditorView>>,
    },
    Delta(Arc<DeltaEvent>),
}

struct RoomState {
    editors: BTreeMap<String, EditorPresence>,
    tx: broadcast::Sender<RoomEvent>,
    active_streams: usize,
}

impl RoomState {
    fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(8));
        RoomState {
            editors: BTreeMap::new(),
            tx,
            active_streams: 0,
        }
    }

    fn announce(&self, action: &'static str, session_id: String) -> Vec<EditorView> {
        let editors = sorted_views(&self.editors);
        let _ = self.tx.send(RoomEvent::Presence {
            action,
            session_id,
            editors: Arc::new(editors.clone()),
        });
        editors
    }
}

#[derive(Default)]
struct HubInner {
    rooms: BTreeMap<RoomKey, RoomState>,
    total_sessions: usize,
    total_streams: usize,
    sessions_by_principal: HashMap<String, usize>,
    streams_by_principal: HashMap<String, usize>,
    /// the newest stream generation bound to each `(room, principal_id, session_id)`
    bindings: HashMap<(RoomKey, String, String), u64>,
    next_gen: u64,
}

fn count_up(map: &mut HashMap<String, usize>, key: &str) {
    *map.entry(key.to_string()).or_insert(0) += 1;
}

fn count_down(map: &mut HashMap<String, usize>, key: &str) {
    if let Some(n) = map.get_mut(key) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            map.remove(key);
        }
    }
}

/// Server-wide bounded registry of active Ontology Workbench co-editing rooms and streams.
pub struct CoeditHub {
    limits: RwLock<CoeditLimits>,
    inner: Mutex<HubInner>,
    retained: Arc<AtomicUsize>,
    recompute: Arc<Semaphore>,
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
            retained: Arc::new(AtomicUsize::new(0)),
            recompute: Arc::new(Semaphore::new(DEFAULT_MAX_RECOMPUTES)),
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
        let keys: Vec<RoomKey> = inner.rooms.keys().cloned().collect();
        for key in keys {
            Self::prune_room(inner, &key, ttl, now);
        }
    }

    /// Prune expired sessions in one room; returns whether the room still exists.
    fn prune_room(inner: &mut HubInner, key: &RoomKey, ttl: Duration, now: Instant) -> bool {
        let Some(room) = inner.rooms.get_mut(key) else {
            return false;
        };
        let expired: Vec<(String, String)> = room
            .editors
            .iter()
            .filter(|(_, e)| now.saturating_duration_since(e.last_seen) >= ttl)
            .map(|(id, e)| (id.clone(), e.principal_id.clone()))
            .collect();
        for (id, principal) in expired {
            if room.editors.remove(&id).is_some() {
                inner.total_sessions = inner.total_sessions.saturating_sub(1);
                count_down(&mut inner.sessions_by_principal, &principal);
                room.announce("expired", id);
            }
        }
        if room.editors.is_empty() && room.active_streams == 0 {
            inner.rooms.remove(key);
            false
        } else {
            true
        }
    }

    /// Prune one room, so that an idle stream reports expired sessions.
    fn tick(&self, key: &RoomKey) {
        let ttl = self.limits().presence_ttl;
        Self::prune_room(&mut self.inner.lock(), key, ttl, Instant::now());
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

    fn join_or_heartbeat(
        &self,
        key: RoomKey,
        session_id: String,
        principal_id: String,
        user: String,
        display_name: String,
        mode: PresenceMode,
    ) -> ApiResult<(Vec<EditorView>, u64)> {
        let limits = self.limits();
        let now = Instant::now();
        let now_ms = epoch_ms();
        let inner = &mut *self.inner.lock();
        Self::prune_room(inner, &key, limits.presence_ttl, now);

        let room_exists = inner.rooms.contains_key(&key);
        let existing = inner
            .rooms
            .get(&key)
            .and_then(|r| r.editors.get(&session_id));
        if let Some(existing) = existing
            && existing.principal_id != principal_id
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "session-owned-by-other",
                "that presence session belongs to another caller",
            ));
        }
        let session_exists = existing.is_some();
        let capped = principal_id != LOCAL_ID;
        let principal_full = |inner: &HubInner| {
            capped
                && inner
                    .sessions_by_principal
                    .get(&principal_id)
                    .is_some_and(|n| *n >= limits.max_sessions_per_principal)
        };

        // Before rejecting on capacity, run a full sweep to reclaim expired sessions.
        if (!room_exists && inner.rooms.len() >= limits.max_rooms)
            || (!session_exists
                && (inner.total_sessions >= limits.max_total_sessions || principal_full(inner)))
        {
            Self::prune_all(inner, limits.presence_ttl, now);
        }

        if !inner.rooms.contains_key(&key) && inner.rooms.len() >= limits.max_rooms {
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
        if !session_exists && principal_full(inner) {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-sessions",
                format!(
                    "this caller already holds {} co-editing sessions",
                    limits.max_sessions_per_principal
                ),
            ));
        }

        let room = inner
            .rooms
            .entry(key)
            .or_insert_with(|| RoomState::new(limits.broadcast_capacity));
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
            entry.last_seen = now;
            entry.last_seen_ms = now_ms;
            "heartbeat"
        } else {
            room.editors.insert(
                session_id.clone(),
                EditorPresence {
                    session_id: session_id.clone(),
                    principal_id: principal_id.clone(),
                    user,
                    display_name,
                    mode,
                    joined_at_ms: now_ms,
                    last_seen: now,
                    last_seen_ms: now_ms,
                },
            );
            inner.total_sessions = inner.total_sessions.saturating_add(1);
            count_up(&mut inner.sessions_by_principal, &principal_id);
            "join"
        };
        let editors = room.announce(action, session_id);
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
        let (removed, editors) = match room.editors.remove(session_id) {
            Some(e) => {
                inner.total_sessions = inner.total_sessions.saturating_sub(1);
                count_down(&mut inner.sessions_by_principal, &e.principal_id);
                (true, room.announce("leave", session_id.to_string()))
            }
            None => (false, sorted_views(&room.editors)),
        };
        if room.editors.is_empty() && room.active_streams == 0 {
            inner.rooms.remove(key);
        }
        Ok((removed, editors))
    }

    fn subscribe(
        self: &Arc<Self>,
        key: RoomKey,
        principal_id: String,
        bound_session: Option<String>,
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

        if let Some(sid) = bound_session.as_deref()
            && let Some(existing) = inner.rooms.get(&key).and_then(|r| r.editors.get(sid))
            && existing.principal_id != principal_id
        {
            return Err(err_code(
                StatusCode::FORBIDDEN,
                "session-owned-by-other",
                "that presence session belongs to another caller",
            ));
        }

        if !inner.rooms.contains_key(&key) && inner.rooms.len() >= limits.max_rooms {
            Self::prune_all(inner, limits.presence_ttl, now);
        }
        if !inner.rooms.contains_key(&key) && inner.rooms.len() >= limits.max_rooms {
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
        if principal_id != LOCAL_ID
            && inner
                .streams_by_principal
                .get(&principal_id)
                .is_some_and(|n| *n >= limits.max_streams_per_principal)
        {
            return Err(err_code(
                StatusCode::TOO_MANY_REQUESTS,
                "too-many-coedit-streams",
                format!(
                    "this caller already holds {} co-editing streams",
                    limits.max_streams_per_principal
                ),
            ));
        }

        let room = inner
            .rooms
            .entry(key.clone())
            .or_insert_with(|| RoomState::new(limits.broadcast_capacity));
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
        let rx = room.tx.subscribe();
        let editors = sorted_views(&room.editors);
        inner.total_streams = inner.total_streams.saturating_add(1);
        count_up(&mut inner.streams_by_principal, &principal_id);
        let bound = bound_session.map(|sid| {
            let generation = inner.next_gen;
            inner.next_gen = inner.next_gen.wrapping_add(1);
            inner
                .bindings
                .insert((key.clone(), principal_id.clone(), sid.clone()), generation);
            (sid, generation)
        });
        let guard = StreamGuard {
            hub: Arc::clone(self),
            key,
            principal_id,
            bound,
            keep_bound: false,
        };
        Ok((guard, rx, editors, limits.presence_ttl.as_secs().max(1)))
    }

    /// Broadcast a committed ontology edit to the subscribed rooms of its branch whose
    /// graph is in the write's mutation `scope` (the graphs it named and its target) and
    /// whose entity the edit touches. The writer's axiom lists go out only when the
    /// scope is one graph, since they carry no graph of origin; otherwise each subscriber
    /// recomputes its room's change. A write that made no commit sends nothing.
    pub(super) fn broadcast_commit(
        &self,
        ds: &Dataset,
        scope: &[GraphRef],
        principal: &Principal,
        outcome: &EditOutcome,
        entity_hint: Option<&str>,
    ) {
        if !outcome.receipt.committed {
            return;
        }
        let branch_id = ds.store.branch_id();
        let scope: Vec<String> = scope.iter().map(graph_str).collect();
        let trusted = scope.len() == 1;
        let subscribed: Vec<RoomKey> = {
            let inner = self.inner.lock();
            inner
                .rooms
                .iter()
                .filter(|(k, r)| {
                    r.active_streams > 0 && k.branch_id == branch_id && scope.contains(&k.graph)
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        if subscribed.is_empty() {
            return;
        }

        let limits = self.limits();
        let r = Renderer::new(ds.store.prefixes());
        let author = Some(principal_display(principal, None).1);
        let commit = outcome.receipt.commit.seq;
        let parent_commit = commit.saturating_sub(1);
        let message = outcome
            .receipt
            .annotation
            .message
            .as_deref()
            .map(str::to_string);

        let mut events: Vec<(RoomKey, RoomEvent)> = Vec::new();
        for key in subscribed {
            let entity = key.entity.as_str();
            let touches = |ax: &&Axiom| ax.mentions(entity);
            let mentioned = entity_hint == Some(entity)
                || outcome.added_axioms.iter().any(|a| touches(&a))
                || outcome.removed_axioms.iter().any(|a| touches(&a));
            if !mentioned {
                continue;
            }
            let (content, retained) = if trusted {
                let (delta, bytes) = build_delta_checked(
                    outcome.added_axioms.iter(),
                    outcome.removed_axioms.iter(),
                    Some(entity),
                    &r,
                    &limits,
                    &mut || false,
                )
                .unwrap_or_default();
                if delta.is_empty() {
                    continue;
                }
                self.retain(delta, bytes, &limits)
            } else {
                (None, None)
            };
            events.push((
                key.clone(),
                RoomEvent::Delta(Arc::new(DeltaEvent {
                    commit,
                    parent_commit,
                    author: author.clone(),
                    message: message.clone(),
                    graph: key.graph_json().map(str::to_string),
                    entity: key.entity.clone(),
                    content,
                    _retained: retained,
                })),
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

    /// Charge `bytes` of delta content to the retained budget, or replace the content with
    /// an empty truncated delta when the budget is spent, which tells clients to reload.
    fn retain(
        &self,
        delta: Delta,
        bytes: usize,
        limits: &CoeditLimits,
    ) -> (Option<Delta>, Option<Retained>) {
        let mut current = self.retained.load(Ordering::Relaxed);
        loop {
            let Some(next) = current
                .checked_add(bytes)
                .filter(|n| *n <= limits.max_retained_bytes)
            else {
                let empty = Delta {
                    truncated: true,
                    ..Default::default()
                };
                return (Some(empty), None);
            };
            match self.retained.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(seen) => current = seen,
            }
        }
        let retained = Retained {
            bytes,
            counter: Arc::clone(&self.retained),
        };
        (Some(delta), Some(retained))
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (usize, usize, usize) {
        let inner = self.inner.lock();
        (inner.rooms.len(), inner.total_sessions, inner.total_streams)
    }

    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained.load(Ordering::Relaxed)
    }
}

struct StreamGuard {
    hub: Arc<CoeditHub>,
    key: RoomKey,
    principal_id: String,
    /// the bound session and the generation of this stream's binding
    bound: Option<(String, u64)>,
    /// keep the bound session when the stream ends by rotation; the client reconnects
    /// and the TTL removes a session it abandons
    keep_bound: bool,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let inner = &mut *self.hub.inner.lock();
        inner.total_streams = inner.total_streams.saturating_sub(1);
        count_down(&mut inner.streams_by_principal, &self.principal_id);
        // only the newest stream bound to a session removes it, so a stream that a
        // reconnect replaced does not remove the session its successor serves
        let mut remove = None;
        if let Some((sid, generation)) = &self.bound {
            let binding = (self.key.clone(), self.principal_id.clone(), sid.clone());
            if inner.bindings.get(&binding) == Some(generation) {
                inner.bindings.remove(&binding);
                if !self.keep_bound {
                    remove = Some(sid.clone());
                }
            }
        }
        let Some(room) = inner.rooms.get_mut(&self.key) else {
            return;
        };
        room.active_streams = room.active_streams.saturating_sub(1);
        if let Some(sid) = remove
            && room
                .editors
                .get(&sid)
                .is_some_and(|e| e.principal_id == self.principal_id)
            && room.editors.remove(&sid).is_some()
        {
            inner.total_sessions = inner.total_sessions.saturating_sub(1);
            count_down(&mut inner.sessions_by_principal, &self.principal_id);
            room.announce("leave", sid);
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

/// Counts exact UTF-8 JSON bytes written by `serde_json::to_writer`, stopping immediately
/// once `limit` is exceeded without allocating a wire buffer.
struct BoundedCounter {
    written: usize,
    limit: usize,
}

impl std::io::Write for BoundedCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let next = self.written.saturating_add(buf.len());
        if next > self.limit {
            return Err(std::io::Error::other("exceeded delta byte limit"));
        }
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum DeltaStop {
    Truncated,
    Cancelled,
}

/// Render one [`AxiomSummary`] only if its true JSON-encoded wire size (plus 1 byte for an
/// array separator) fits within `max_bytes`, polling `check_stop` during rendering.
fn render_summary_bounded(
    ax: &Axiom,
    r: &Renderer,
    max_bytes: usize,
    check_stop: &mut impl FnMut() -> bool,
) -> std::result::Result<(AxiomSummary, usize), DeltaStop> {
    if check_stop() {
        return Err(DeltaStop::Cancelled);
    }
    if max_bytes < 2 || !sparkles::owl::json::axiom_fits_bytes(ax, max_bytes) {
        return Err(DeltaStop::Truncated);
    }
    let mut ofn_bytes = 0usize;
    let ofn = r.axiom_controlled(ax, &mut |piece| {
        if check_stop() {
            return Err(DeltaStop::Cancelled);
        }
        ofn_bytes = ofn_bytes.saturating_add(piece);
        if ofn_bytes > max_bytes {
            return Err(DeltaStop::Truncated);
        }
        Ok(())
    })?;
    if check_stop() {
        return Err(DeltaStop::Cancelled);
    }
    let axiom = json!({
        "type": ax.axiom_type().name(),
        "ofn": ofn,
        "axiom": sparkles::owl::json::axiom(ax),
    });
    let summary = AxiomSummary { axiom, ofn };
    let mut counter = BoundedCounter {
        written: 0,
        limit: max_bytes.saturating_sub(1),
    };
    serde_json::to_writer(&mut counter, &summary).map_err(|_| DeltaStop::Truncated)?;
    if check_stop() {
        return Err(DeltaStop::Cancelled);
    }
    Ok((summary, counter.written.saturating_add(1)))
}

/// The delta of `added` and `removed` (optionally filtered to axioms mentioning `entity`),
/// capped at the per-side axiom count and exact wire-encoded byte budget. Returns `None`
/// if `check_stop` fires during filtering, rendering, or finalization.
fn build_delta_checked<'a>(
    added: impl Iterator<Item = &'a Axiom>,
    removed: impl Iterator<Item = &'a Axiom>,
    entity: Option<&str>,
    r: &Renderer,
    limits: &CoeditLimits,
    check_stop: &mut impl FnMut() -> bool,
) -> Option<(Delta, usize)> {
    let mut d = Delta::default();
    let mut bytes = 0usize;
    let mut truncated = false;
    if !push_capped(
        &mut d.added,
        added,
        entity,
        r,
        limits,
        &mut bytes,
        &mut truncated,
        check_stop,
    ) {
        return None;
    }
    if !push_capped(
        &mut d.removed,
        removed,
        entity,
        r,
        limits,
        &mut bytes,
        &mut truncated,
        check_stop,
    ) {
        return None;
    }
    if check_stop() {
        return None;
    }
    d.truncated = truncated;
    Some((d, bytes))
}

/// Build a historical recomputed delta using sampled deadline reads during hot traversal
/// and an unconditional cancellation and deadline check before accepting the completed
/// delta, so a short delta that crosses the deadline between clock samples is rejected.
#[allow(clippy::too_many_arguments)]
fn build_delta_with_deadline<'a>(
    added: impl Iterator<Item = &'a Axiom>,
    removed: impl Iterator<Item = &'a Axiom>,
    entity: Option<&str>,
    r: &Renderer,
    limits: &CoeditLimits,
    cancel: &AtomicBool,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
) -> Option<Delta> {
    let mut check_ticks = 0usize;
    let mut check_stop = || {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        check_ticks = check_ticks.wrapping_add(1);
        (check_ticks & 63) == 1 && now() >= deadline
    };
    let (delta, _) = build_delta_checked(added, removed, entity, r, limits, &mut check_stop)?;
    if cancel.load(Ordering::Relaxed) || now() >= deadline {
        return None;
    }
    Some(delta)
}

#[allow(clippy::too_many_arguments)]
fn push_capped<'a>(
    out: &mut Vec<AxiomSummary>,
    axioms: impl Iterator<Item = &'a Axiom>,
    entity: Option<&str>,
    r: &Renderer,
    limits: &CoeditLimits,
    bytes: &mut usize,
    truncated: &mut bool,
    check_stop: &mut impl FnMut() -> bool,
) -> bool {
    let mut scanned = 0usize;
    for ax in axioms {
        scanned = scanned.wrapping_add(1);
        if (scanned & 63) == 1 && check_stop() {
            return false;
        }
        if let Some(iri) = entity {
            match ax.try_mentions(iri, &mut || {
                if check_stop() {
                    Err(DeltaStop::Cancelled)
                } else {
                    Ok(())
                }
            }) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(DeltaStop::Cancelled) => return false,
                Err(DeltaStop::Truncated) => unreachable!(),
            }
        }
        if check_stop() {
            return false;
        }
        if out.len() >= limits.max_delta_axioms {
            *truncated = true;
            return true;
        }
        let remaining = limits.max_delta_bytes.saturating_sub(*bytes);
        match render_summary_bounded(ax, r, remaining, check_stop) {
            Ok((s, n)) => {
                *bytes = bytes.saturating_add(n);
                out.push(s);
            }
            Err(DeltaStop::Truncated) => {
                *truncated = true;
                return true;
            }
            Err(DeltaStop::Cancelled) => return false,
        }
    }
    true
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

/// The identity that owns presence sessions. Every anonymous caller shares one identity,
/// as every caller does when authentication is off.
fn principal_identity(p: &Principal) -> String {
    match p.kind {
        Kind::Local => LOCAL_ID.to_string(),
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

/// Verify that `p` can read `graph` on `ds` through `Endpoint::Query`, qualifying `p`
/// against the branch table's current committed branch name and capturing its monotonic
/// rename epoch atomically so a racing branch rename cannot reuse stale branch grants.
fn check_graph_read(
    p: &Principal,
    ds: &Dataset,
    graph: &GraphRef,
) -> ApiResult<(
    Principal,
    String,
    u64,
    Option<Arc<sparkles::access::GraphAccess>>,
)> {
    let Some((branch_name, branch_rename_gen)) = ds.store.branch_identity() else {
        return Err(err_code(
            StatusCode::NOT_FOUND,
            "no-such-branch",
            "branch no longer exists",
        ));
    };
    let p = p.clone().on_branch(Some(&branch_name));
    if p.kind != Kind::Local && !p.can_at(&ds.name, Endpoint::Query, Level::Read) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            "caller does not have read access on this dataset or branch",
        ));
    }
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
    Ok((p, branch_name, branch_rename_gen, view))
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

fn query_graph(params: &Params) -> ApiResult<GraphRef> {
    match params.get("graph") {
        None | Some("") => Ok(GraphRef::Default),
        Some(g) => graph_ref(g),
    }
}

fn query_entity(params: &Params) -> ApiResult<String> {
    validate_entity_iri(
        params
            .get("entity")
            .ok_or_else(|| bad("entity names the entity IRI"))?,
    )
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
    let entity = query_entity(&params)?;
    let graph = query_graph(&params)?;
    let (_, branch_name, _, _) = check_graph_read(&p, &ds, &graph)?;
    let key = RoomKey::new(&ds, &graph, &entity);
    let (editors, ttl_seconds) = st.coedit.list(&key);
    Ok(Json(json!({
        "dataset": ds.name,
        "branch": branch_name,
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
        &["entity", "graph", "sessionId", "displayName", "mode"],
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

    let (p, branch_name, _, _) = check_graph_read(&p, &ds, &graph)?;
    if mode == PresenceMode::Editing {
        check_graph_write(&st, &p, &ds, &graph)?;
    }

    let principal_id = principal_identity(&p);
    let (user, display_name) = principal_display(&p, requested_display);
    let key = RoomKey::new(&ds, &graph, &entity);
    let (editors, ttl_seconds) = st.coedit.join_or_heartbeat(
        key.clone(),
        session_id.clone(),
        principal_id,
        user,
        display_name,
        mode,
    )?;

    Ok(Json(json!({
        "dataset": ds.name,
        "branch": branch_name,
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
    let entity = query_entity(&params)?;
    let session_id = validate_session_id(
        params
            .get("sessionId")
            .ok_or_else(|| bad("sessionId names the session to remove"))?,
    )?;
    let graph = query_graph(&params)?;
    let (p, _, _, _) = check_graph_read(&p, &ds, &graph)?;
    let key = RoomKey::new(&ds, &graph, &entity);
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

/// Sets the stream's cancel flag when the stream is dropped, so a recomputation still
/// running for a closed connection stops.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

enum Step {
    Emit(Event),
    Skip,
    Resync,
    Stop,
}

struct CoeditStream {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    graph: GraphRef,
    key: RoomKey,
    dataset_name: String,
    branch_name: String,
    branch_rename_gen: u64,
    principal: Principal,
    /// whether the subscriber's view hides anything on this dataset, so it never takes
    /// the writer's axiom lists and a disclosure-registry change ends the stream
    restricted: bool,
    /// dataset managed-registry generation when the subscription opened
    managed_gen: u64,
    /// evidence visibility key when the subscription opened
    evidence_key: Option<String>,
    guard: StreamGuard,
    cancel: CancelOnDrop,
    rx: broadcast::Receiver<RoomEvent>,
    initial: Option<Event>,
    until: Instant,
    done: bool,
}

fn access_changed_event() -> Event {
    Event::default().event("error").data(
        json!({
            "error": "the access policy, branch identity, disclosure registry or caller credential changed or expired; reconnect to read under the new rules",
            "code": "access-changed",
        })
        .to_string(),
    )
}

impl CoeditStream {
    fn access_current(&self) -> bool {
        if !self.st.access_current(&self.principal) {
            return false;
        }
        // A branch rename changes which branch-scoped grants apply and invalidates the
        // branch name carried by this stream; deletion or recreation changes the branch
        // table entry. Checking the branch table's committed `(name, rename_epoch)` closes
        // rename-and-rename-back races even when the initiating request is cancelled.
        let Some((live_name, live_gen)) = self.ds.store.branch_identity() else {
            return false;
        };
        if live_name != self.branch_name
            || live_gen != self.branch_rename_gen
            || self.ds.store.branch_name() != self.branch_name
            || self.ds.branch_name() != self.branch_name
        {
            return false;
        }
        if let Some(main) = self.ds.main()
            && main.store.branch_id_of(&self.branch_name).ok() != Some(self.key.branch_id)
        {
            return false;
        }
        if !self.restricted {
            return true;
        }
        let (now_gen, now_key) = self.ds.store.snapshot().evidence_visibility_stamp();
        now_gen == self.managed_gen
            && self.evidence_key.as_deref() != Some("unavailable")
            && now_key == self.evidence_key
    }

    fn resync_event(&self) -> Event {
        let (editors, ttl_seconds) = self.st.coedit.list(&self.key);
        let head = self.ds.store.snapshot().commit;
        Event::default().event("resync").data(
            json!({
                "dataset": self.dataset_name,
                "branch": self.branch_name,
                "graph": self.key.graph_json(),
                "entity": self.key.entity,
                "headCommit": head,
                "ttlSeconds": ttl_seconds,
                "editors": editors,
            })
            .to_string(),
        )
    }

    async fn next(mut self) -> Option<(Result<Event, std::convert::Infallible>, Self)> {
        loop {
            if !self.done && !self.access_current() {
                self.done = true;
                return Some((Ok(access_changed_event()), self));
            }
            if self.done {
                return None;
            }
            if let Some(ev) = self.initial.take() {
                return Some((Ok(ev), self));
            }
            if self.st.phase() == crate::obs::Phase::Draining {
                return None;
            }
            let now = Instant::now();
            if now >= self.until {
                self.guard.keep_bound = true;
                return None;
            }
            let tick = (self.until - now).min(Duration::from_secs(1));
            let ev = match tokio::time::timeout(tick, self.rx.recv()).await {
                Err(_) => {
                    // a periodic wakeup checks draining and access, and prunes the room
                    // so that expired sessions reach an idle reader
                    self.st.coedit.tick(&self.key);
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    if !self.access_current() {
                        continue;
                    }
                    self.resync_event()
                }
                Ok(Ok(RoomEvent::Presence {
                    action,
                    session_id,
                    editors,
                })) => {
                    if !self.access_current() {
                        continue;
                    }
                    Event::default().event("presence").data(
                        json!({
                            "action": action,
                            "sessionId": session_id,
                            "dataset": self.dataset_name,
                            "branch": self.branch_name,
                            "graph": self.key.graph_json(),
                            "entity": self.key.entity,
                            "editors": &*editors,
                        })
                        .to_string(),
                    )
                }
                Ok(Ok(RoomEvent::Delta(d))) => {
                    if !self.access_current() {
                        continue;
                    }
                    match self.delta(&d).await {
                        Step::Emit(ev) => ev,
                        Step::Skip | Step::Stop => continue,
                        Step::Resync => self.resync_event(),
                    }
                }
            };
            #[cfg(all(test, feature = "auth"))]
            if let Some(a) = &self.st.auth {
                a.run_hook(|h| &mut h.coedit_emit);
            }
            // an event read or recomputed after the access ended is not sent; the check
            // at the top of the loop sends the error instead
            if !self.access_current() {
                continue;
            }
            return Some((Ok(ev), self));
        }
    }

    async fn delta(&self, d: &DeltaEvent) -> Step {
        let content = match (&d.content, self.restricted) {
            (Some(c), false) => c.clone(),
            _ => match self.recompute(d.parent_commit, d.commit, &d.entity).await {
                Recomputed::Done(c) => c,
                Recomputed::Failed => return Step::Resync,
                Recomputed::Stopped => return Step::Stop,
            },
        };
        if content.is_empty() {
            return Step::Skip;
        }
        Step::Emit(
            Event::default()
                .event("delta")
                .id(d.commit.to_string())
                .data(
                    json!({
                        "commit": d.commit,
                        "parentCommit": d.parent_commit,
                        "author": d.author,
                        "message": d.message,
                        "dataset": self.dataset_name,
                        "branch": self.branch_name,
                        "graph": d.graph,
                        "entity": d.entity,
                        "added": content.added,
                        "removed": content.removed,
                        "truncated": content.truncated,
                    })
                    .to_string(),
                ),
        )
    }

    /// The entity's change between `from` and `to` in this room's graph, read through the
    /// subscriber's own view (graph grants, triple protections and evidence projection).
    /// It waits for one of the hub's recomputation slots, runs under the stream's cancel
    /// flag and a deadline, and stops when the server drains or the access ends.
    async fn recompute(&self, from: u64, to: u64, entity: &str) -> Recomputed {
        let limits = self.st.coedit.limits();
        let deadline = Instant::now() + limits.recompute_timeout;
        let slot = Arc::clone(&self.st.coedit.recompute);
        let mut acquire = Box::pin(slot.acquire_owned());
        let permit = loop {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Recomputed::Failed;
            };
            tokio::select! {
                r = &mut acquire => match r {
                    Ok(p) => break p,
                    Err(_) => return Recomputed::Failed,
                },
                _ = tokio::time::sleep(rem.min(Duration::from_secs(1))) => {
                    if self.st.phase() == crate::obs::Phase::Draining || !self.access_current() {
                        return Recomputed::Stopped;
                    }
                }
            }
        };
        let ds = Arc::clone(&self.ds);
        let st = Arc::clone(&self.st);
        let p = self.principal.clone();
        let graph = self.graph.clone();
        let entity = entity.to_string();
        let cancel = Arc::clone(&self.cancel.0);
        let mut job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let req = OntologyRequest {
                graphs: vec![graph],
                imports: ImportMode::None,
                mode: owl::Mode::Lenient,
                at: None,
                inferences: false,
                import_targets: Default::default(),
            };
            let mut opts = CallerContext::for_caller(&st, &ds, &p)
                .options(&Params(Vec::new()), Endpoint::Query);
            let cancel_post = Arc::clone(&cancel);
            opts.cancel = Some(cancel);
            opts.deadline = Some(deadline);
            opts.timeout = None;
            opts.grant = None;
            let d = ds
                .dataset
                .ontology()
                .diff(&req, &At::Commit(from), &At::Commit(to), true, &opts)
                .ok()?;
            let r = Renderer::new(ds.store.prefixes());
            build_delta_with_deadline(
                d.added.iter().map(|c| &c.axiom),
                d.removed.iter().map(|c| &c.axiom),
                Some(&entity),
                &r,
                &limits,
                &cancel_post,
                deadline,
                Instant::now,
            )
        });
        loop {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return if self.st.phase() == crate::obs::Phase::Draining || !self.access_current() {
                    self.cancel.0.store(true, Ordering::Relaxed);
                    Recomputed::Stopped
                } else {
                    Recomputed::Failed
                };
            };
            tokio::select! {
                r = &mut job => {
                    if self.st.phase() == crate::obs::Phase::Draining || !self.access_current() {
                        self.cancel.0.store(true, Ordering::Relaxed);
                        return Recomputed::Stopped;
                    }
                    if self.cancel.0.load(Ordering::Relaxed) || Instant::now() >= deadline {
                        return Recomputed::Failed;
                    }
                    return match r {
                        Ok(Some(d)) => Recomputed::Done(d),
                        _ => Recomputed::Failed,
                    };
                }
                _ = tokio::time::sleep(rem.min(Duration::from_secs(1))) => {
                    if self.st.phase() == crate::obs::Phase::Draining || !self.access_current() {
                        self.cancel.0.store(true, Ordering::Relaxed);
                        return Recomputed::Stopped;
                    }
                }
            }
        }
    }
}

enum Recomputed {
    Done(Delta),
    Failed,
    Stopped,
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
    let entity = query_entity(&params)?;
    let graph = query_graph(&params)?;
    let bound_session = match params.get("sessionId") {
        None | Some("") => None,
        Some(s) => Some(validate_session_id(s)?),
    };
    let (p, branch_name, branch_rename_gen, view) = check_graph_read(&p, &ds, &graph)?;
    let restricted = view.as_ref().is_some_and(|v| !v.reads_everything());
    let (managed_gen, evidence_key) = if restricted {
        ds.store.snapshot().evidence_visibility_stamp()
    } else {
        (ds.store.managed_generation(), None)
    };

    let key = RoomKey::new(&ds, &graph, &entity);
    let (guard, rx, editors, ttl_seconds) =
        st.coedit
            .subscribe(key.clone(), principal_identity(&p), bound_session)?;
    let head = ds.store.snapshot().commit;
    let dataset_name = ds.name.clone();
    let initial = Event::default().event("presence").data(
        json!({
            "action": "snapshot",
            "dataset": dataset_name,
            "branch": branch_name,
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
        dataset_name,
        branch_name,
        branch_rename_gen,
        principal: p,
        restricted,
        managed_gen,
        evidence_key,
        guard,
        cancel: CancelOnDrop(Arc::new(AtomicBool::new(false))),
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
/// removes an entity being edited. `axiom` and `ofn` are left out when the caller's diff
/// view cannot show the axiom.
#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct MergeConflict {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axiom: Option<J>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ofn: Option<String>,
    pub message: String,
}

/// Metadata attached to a merged edit response. The remote lists hold only what the
/// caller's diff view shows, capped at the per-side delta limit.
#[derive(Clone, Debug)]
pub(super) struct MergeOutcome {
    pub merged: bool,
    pub base_commit: u64,
    pub remote_added: Vec<Axiom>,
    pub remote_removed: Vec<Axiom>,
    pub remote_truncated: bool,
}

/// Failure modes while planning a concurrent axiom-level merge.
pub(super) enum MergePlanError {
    /// the base names a commit after the head
    HeadMoved {
        base: u64,
        head: u64,
    },
    /// the head kept moving between the plan and the write
    HeadRaced {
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
        remote_truncated: bool,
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
            MergePlanError::HeadRaced { base, head } => ApiError(
                StatusCode::CONFLICT,
                json!({
                    "error": "the head moved during the merge; retry",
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
                remote_truncated,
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
                    "remoteTruncated": remote_truncated,
                }),
            ),
            MergePlanError::Store(e) => ontology_error(e),
        }
    }
}

/// Wait, bounded, until the published head reaches `head`: a grouped commit can start
/// from a speculative head that is not published yet, and a plan made from the published
/// snapshot would then never match it.
pub(super) fn await_published(ds: &Dataset, head: u64, opts: &QueryOptions) {
    let until = Instant::now() + Duration::from_secs(2);
    while ds.store.snapshot().commit < head && Instant::now() < until && poll(opts).is_ok() {
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn poll(opts: &QueryOptions) -> std::result::Result<(), MergePlanError> {
    if opts
        .cancel
        .as_ref()
        .is_some_and(|c| c.load(Ordering::Relaxed))
    {
        return Err(MergePlanError::Store(Error::Cancelled));
    }
    if opts.deadline.is_some_and(|d| Instant::now() >= d) {
        return Err(MergePlanError::Store(Error::Timeout));
    }
    Ok(())
}

fn same_view(a: &QueryOptions, b: &QueryOptions) -> bool {
    match (&a.graphs, &b.graphs) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// Hash-bucketed index of remotely added axioms keyed by `(AxiomType, cooperative_hash)`
/// so both indexing and lookup poll cancellation inside wide axiom cores and large
/// annotation sets rather than hashing or comparing whole structures uninterruptibly.
struct RemoteAddedIndex<'a> {
    hasher: RandomState,
    buckets: HashMap<(AxiomType, u64), Vec<&'a Axiom>>,
}

fn index_remote_added_polled<'a>(
    remote_added: &'a [Axiom],
    check: &mut impl FnMut() -> std::result::Result<(), MergePlanError>,
) -> std::result::Result<RemoteAddedIndex<'a>, MergePlanError> {
    let hasher = RandomState::new();
    let mut buckets: HashMap<(AxiomType, u64), Vec<&'a Axiom>> = HashMap::new();
    for rem in remote_added {
        check()?;
        let mut h = hasher.build_hasher();
        rem.kind.try_hash(&mut h, check)?;
        buckets
            .entry((rem.axiom_type(), h.finish()))
            .or_default()
            .push(rem);
    }
    Ok(RemoteAddedIndex { hasher, buckets })
}

fn index_remote_added<'a>(
    remote_added: &'a [Axiom],
    detect: &QueryOptions,
) -> std::result::Result<RemoteAddedIndex<'a>, MergePlanError> {
    let mut ticks = 0usize;
    let mut step = || -> std::result::Result<(), MergePlanError> {
        if detect
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(MergePlanError::Store(Error::Cancelled));
        }
        ticks = ticks.wrapping_add(1);
        if (ticks & 63) == 1 && detect.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(MergePlanError::Store(Error::Timeout));
        }
        Ok(())
    };
    let index = index_remote_added_polled(remote_added, &mut step)?;
    poll(detect)?;
    Ok(index)
}

fn collect_axioms_polled<T>(
    items: impl IntoIterator<Item = T>,
    mut extract: impl FnMut(T) -> Axiom,
    check: &mut impl FnMut() -> std::result::Result<(), MergePlanError>,
) -> std::result::Result<Vec<Axiom>, MergePlanError> {
    let iter = items.into_iter();
    let (lower, _) = iter.size_hint();
    let mut out = Vec::with_capacity(lower);
    for item in iter {
        check()?;
        out.push(extract(item));
    }
    Ok(out)
}

/// Find local additions whose axiom core was added concurrently with different annotations,
/// polling `check` during outer iteration, cooperative core hashing, cooperative core
/// equality, and cooperative annotation-set comparison.
fn remote_added_conflicts<'a>(
    by_kind: &RemoteAddedIndex<'a>,
    local_add: &'a [Axiom],
    check: &mut impl FnMut() -> std::result::Result<(), MergePlanError>,
) -> std::result::Result<Vec<&'a Axiom>, MergePlanError> {
    let mut out = Vec::new();
    for ax in local_add {
        check()?;
        let mut h = by_kind.hasher.build_hasher();
        ax.kind.try_hash(&mut h, check)?;
        if let Some(rems) = by_kind.buckets.get(&(ax.axiom_type(), h.finish())) {
            for rem in rems {
                check()?;
                if !ax.kind.try_eq(&rem.kind, check)? {
                    continue;
                }
                if !Annotation::try_set_eq(&rem.annotations, &ax.annotations, check)? {
                    out.push(ax);
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Find remotely removed entity declarations touched by the local edit (without being
/// re-declared), polling `check` across the outer scan, inner local-addition scan, and
/// inside each local axiom's `try_mentions` walk.
fn remote_removed_declaration_conflicts<'a>(
    remote_removed: &'a [Axiom],
    local_add: &[Axiom],
    local_redeclared: &HashSet<&str>,
    entity_hint: Option<&str>,
    check: &mut impl FnMut() -> std::result::Result<(), MergePlanError>,
) -> std::result::Result<Vec<(&'a Axiom, &'a str)>, MergePlanError> {
    let mut out = Vec::new();
    for rem in remote_removed {
        check()?;
        if let AxiomKind::Declaration(e) = &rem.kind {
            let iri = e.iri().as_str();
            if local_redeclared.contains(iri) {
                continue;
            }
            let mut touched = entity_hint == Some(iri);
            if !touched {
                for ax in local_add {
                    check()?;
                    if ax.try_mentions(iri, check)? {
                        touched = true;
                        break;
                    }
                }
            }
            if touched {
                out.push((rem, iri));
            }
        }
    }
    Ok(out)
}

enum ShownDiff {
    None,
    SameAsDetect,
    Separate {
        added: Vec<Axiom>,
        removed: Vec<Axiom>,
    },
}

/// Plan a concurrent axiom-level merge before the writer lock is taken.
///
/// Reads the published head (`checked_head`) and compares `base_commit` with it over the
/// write's mutation `scope` (the graphs the request names and its target), under the
/// write's own view `detect`. The caller then commits under the writer lock only when the
/// opened head is still `checked_head`, and plans again otherwise.
///
/// A local removal conflicts when its axiom was present at the base and is gone at the
/// head. A local addition conflicts when the remote side added the same axiom core with
/// other annotations. A remote removal of a declaration conflicts when the edit adds
/// axioms about that entity or names it as its entity without declaring it again.
/// Conflicts render the caller's own axioms, and a remote axiom only when the caller's
/// diff view `show` holds it. The remote lists in the answer come from `show` alone, so
/// the reply discloses nothing that the diff route would not.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_concurrent_merge(
    ds: &Dataset,
    req: &OntologyRequest,
    scope: &[GraphRef],
    edit: &EditRequest,
    base_commit: u64,
    entity_hint: Option<&str>,
    detect: &QueryOptions,
    show: Option<&QueryOptions>,
    max_axioms: usize,
) -> std::result::Result<(u64, MergeOutcome), MergePlanError> {
    let head_commit = ds.store.snapshot().commit;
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
                remote_truncated: false,
            },
        ));
    }

    let scope_req = OntologyRequest {
        graphs: scope.to_vec(),
        imports: ImportMode::None,
        mode: req.mode,
        at: None,
        inferences: false,
        import_targets: Default::default(),
    };
    let unavailable = |e: Error| match e {
        Error::NotFound(m) | Error::Invalid(m) => MergePlanError::BaseUnavailable {
            base: base_commit,
            reason: m,
        },
        other => MergePlanError::Store(other),
    };
    let open_at = |commit: u64| {
        let mut r = scope_req.clone();
        r.at = Some(At::Commit(commit));
        ds.dataset.ontology().open(&r, detect)
    };
    let diff_with = |opts: &QueryOptions| {
        ds.dataset.ontology().diff(
            &scope_req,
            &At::Commit(base_commit),
            &At::Commit(head_commit),
            true,
            opts,
        )
    };
    let at_base = open_at(base_commit).map_err(unavailable)?;
    let at_head = open_at(head_commit).map_err(MergePlanError::Store)?;
    let mut poll_ticks = 0usize;
    let mut poll_step = || -> std::result::Result<(), MergePlanError> {
        if detect
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(MergePlanError::Store(Error::Cancelled));
        }
        poll_ticks = poll_ticks.wrapping_add(1);
        if (poll_ticks & 63) == 1 && detect.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(MergePlanError::Store(Error::Timeout));
        }
        Ok(())
    };
    poll(detect)?;
    let diff = diff_with(detect).map_err(unavailable)?;
    let remote_added = collect_axioms_polled(diff.added, |c| c.axiom, &mut poll_step)?;
    let remote_removed = collect_axioms_polled(diff.removed, |c| c.axiom, &mut poll_step)?;
    poll(detect)?;

    // What the caller's diff view shows of the remote change. The same-view path borrows
    // the detect diff directly and avoids cloning both remote axiom lists.
    let shown = match show {
        None => ShownDiff::None,
        Some(o) if same_view(o, detect) => ShownDiff::SameAsDetect,
        Some(o) => {
            let d = diff_with(o).map_err(unavailable)?;
            let added = collect_axioms_polled(d.added, |c| c.axiom, &mut poll_step)?;
            let removed = collect_axioms_polled(d.removed, |c| c.axiom, &mut poll_step)?;
            ShownDiff::Separate { added, removed }
        }
    };

    let r = Renderer::new(ds.store.prefixes());
    let render = |ax: &Axiom| {
        (
            Some(onto::wire::axiom_json(ax, None, &r)),
            Some(r.axiom(ax)),
        )
    };
    let mut conflicts: Vec<MergeConflict> = Vec::new();

    {
        let visible_hasher = RandomState::new();
        let mut visible_removed: HashMap<u64, Vec<&Axiom>> = HashMap::new();
        if let ShownDiff::Separate { removed, .. } = &shown {
            for ax in removed {
                poll_step()?;
                if !matches!(ax.kind, AxiomKind::Declaration(_)) {
                    continue;
                }
                let mut h = visible_hasher.build_hasher();
                ax.try_hash(&mut h, &mut poll_step)?;
                visible_removed.entry(h.finish()).or_default().push(ax);
            }
        }

        // 1. Local removal of an axiom that was present at the base and is gone at the head.
        //    An axiom absent at both stays an ordinary `absent` outcome of the write.
        for ax in &edit.remove {
            poll(detect)?;
            let was = at_base.contains_axiom(ax).map_err(MergePlanError::Store)?;
            let is = at_head.contains_axiom(ax).map_err(MergePlanError::Store)?;
            if was && !is {
                let (axiom, ofn) = render(ax);
                conflicts.push(MergeConflict {
                    kind: "axiom-removed-remotely",
                    message: format!(
                        "a concurrent commit removed or modified this axiom: {}",
                        ofn.as_deref().unwrap_or_default()
                    ),
                    axiom,
                    ofn,
                });
            }
        }

        // 2. Local addition whose axiom core a concurrent commit added with other annotations.
        let by_kind = index_remote_added(&remote_added, detect)?;
        for ax in remote_added_conflicts(&by_kind, &edit.add, &mut poll_step)? {
            let (axiom, ofn) = render(ax);
            conflicts.push(MergeConflict {
                kind: "axiom-modified-remotely",
                message: format!(
                    "a concurrent commit added this axiom with other annotations: {}",
                    ofn.as_deref().unwrap_or_default()
                ),
                axiom,
                ofn,
            });
        }

        // 3. Remote removal of an entity declaration while the local edit adds axioms about
        //    it, unless the local edit declares it again.
        let mut local_redeclared: HashSet<&str> = HashSet::new();
        for ax in &edit.add {
            poll_step()?;
            if let AxiomKind::Declaration(e) = &ax.kind {
                local_redeclared.insert(e.iri().as_str());
            }
        }
        for (rem, iri) in remote_removed_declaration_conflicts(
            &remote_removed,
            &edit.add,
            &local_redeclared,
            entity_hint,
            &mut poll_step,
        )? {
            let can_show = match &shown {
                ShownDiff::None => false,
                ShownDiff::SameAsDetect => true,
                ShownDiff::Separate { .. } => {
                    let mut h = visible_hasher.build_hasher();
                    rem.try_hash(&mut h, &mut poll_step)?;
                    let mut found = false;
                    if let Some(cands) = visible_removed.get(&h.finish()) {
                        for cand in cands {
                            if cand.try_eq(rem, &mut poll_step)? {
                                found = true;
                                break;
                            }
                        }
                    }
                    found
                }
            };
            let (axiom, ofn) = if can_show { render(rem) } else { (None, None) };
            conflicts.push(MergeConflict {
                kind: "entity-removed-remotely",
                axiom,
                ofn,
                message: format!("entity <{iri}> was removed by a concurrent commit"),
            });
        }
    }

    // Deterministic ordering for conflict reports.
    conflicts.sort_by(|a, b| a.kind.cmp(b.kind).then_with(|| a.ofn.cmp(&b.ofn)));

    let mut truncated = false;
    let mut pick = |axioms: Vec<Axiom>| -> std::result::Result<Vec<Axiom>, MergePlanError> {
        let mut out: Vec<Axiom> = Vec::new();
        for a in axioms {
            poll_step()?;
            let mentions = match entity_hint {
                None => true,
                Some(iri) => a.try_mentions(iri, &mut poll_step)?,
            };
            if mentions {
                if out.len() >= max_axioms {
                    truncated = true;
                    break;
                }
                out.push(a);
            }
        }
        Ok(out)
    };
    let (shown_added, shown_removed) = match shown {
        ShownDiff::None => (Vec::new(), Vec::new()),
        ShownDiff::SameAsDetect => (remote_added, remote_removed),
        ShownDiff::Separate { added, removed } => (added, removed),
    };
    let remote_added = pick(shown_added)?;
    let remote_removed = pick(shown_removed)?;
    poll(detect)?;

    if !conflicts.is_empty() {
        return Err(MergePlanError::Conflict {
            base_commit,
            head_commit,
            conflicts,
            remote_added,
            remote_removed,
            remote_truncated: truncated,
        });
    }

    Ok((
        head_commit,
        MergeOutcome {
            merged: true,
            base_commit,
            remote_added,
            remote_removed,
            remote_truncated: truncated,
        },
    ))
}

#[cfg(test)]
#[path = "coedit_tests.rs"]
mod tests;
