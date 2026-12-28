//! Real-time co-editing in the Ontology Workbench (spec U12, roadmap item 629):
//! editor presence per `(branch, graph, entity)`, live SSE broadcast of presence
//! changes and committed entity-axiom deltas, and concurrent axiom-level merge on
//! `POST /api/v1/datasets/{ds}/ontology/axioms`.
//!
//! A room is keyed by the store's branch id, so a branch never shares a room with `main`
//! or with an earlier branch of the same name. Presence carries no axiom text. A delta
//! carries the writer's axiom lists only when the write's mutation scope is exactly the
//! room's graph and the subscriber reads everything; every other subscriber recomputes
//! the entity's change from history through its own view.

use super::{ApiResult, err_code};
use crate::state::Dataset;
use axum::http::StatusCode;
use parking_lot::{Mutex, RwLock};
use serde_json::Value as J;
use sparkles_reasoner::inputs::GraphRef;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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

pub const MAX_ENTITY_IRI_BYTES: usize = 2_048;
pub const MAX_SESSION_ID_BYTES: usize = 128;
pub const MAX_DISPLAY_NAME_BYTES: usize = 128;
/// The identity of every caller when authentication is off, which no per-principal cap
/// applies to.
pub const LOCAL_ID: &str = "local";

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
pub struct RoomKey {
    pub branch_id: uuid::Uuid,
    pub graph: String,
    pub entity: String,
}

impl RoomKey {
    pub fn new(ds: &Dataset, graph: &GraphRef, entity: &str) -> Self {
        Self {
            branch_id: ds.store.branch_id(),
            graph: graph_str(graph),
            entity: entity.to_string(),
        }
    }

    pub fn graph_json(&self) -> Option<&str> {
        (!self.graph.is_empty()).then_some(self.graph.as_str())
    }
}

pub fn graph_str(graph: &GraphRef) -> String {
    match graph {
        GraphRef::Default => String::new(),
        GraphRef::Named(g) => g.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PresenceMode {
    Viewing,
    Editing,
}

impl PresenceMode {
    pub fn parse(s: &str) -> ApiResult<Self> {
        match s {
            "viewing" => Ok(Self::Viewing),
            "editing" => Ok(Self::Editing),
            other => Err(err_code(
                StatusCode::BAD_REQUEST,
                "invalid-request",
                format!("mode must be viewing or editing, not '{other}'"),
            )),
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
pub struct EditorView {
    pub session_id: String,
    pub user: String,
    pub display_name: String,
    pub mode: PresenceMode,
    pub joined_at: u64,
    pub last_seen: u64,
}

/// Wire representation of one axiom in a delta event.
#[derive(Clone, Debug, serde::Serialize)]
pub struct AxiomSummary {
    pub axiom: J,
    pub ofn: String,
}

/// The axioms of one delta, capped by count and bytes.
#[derive(Clone, Debug, Default)]
pub struct Delta {
    pub added: Vec<AxiomSummary>,
    pub removed: Vec<AxiomSummary>,
    pub truncated: bool,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && !self.truncated
    }
}

/// Bytes of delta content held by the room rings, released when the last copy of the
/// event is dropped.
pub struct Retained {
    bytes: usize,
    counter: Arc<AtomicUsize>,
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// One committed change that touches a room's entity.
pub struct DeltaEvent {
    pub commit: u64,
    pub parent_commit: u64,
    pub author: Option<String>,
    pub message: Option<String>,
    pub graph: Option<String>,
    pub entity: String,
    /// the writer's axiom lists for the room's graph, or `None` when each subscriber
    /// recomputes the change from history
    pub content: Option<Delta>,
    pub _retained: Option<Retained>,
}

#[derive(Clone)]
pub enum RoomEvent {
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
    pub recompute: Arc<Semaphore>,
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

    #[cfg(any(test, feature = "failpoints"))]
    pub fn set_limits(&self, limits: CoeditLimits) {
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
    pub fn tick(&self, key: &RoomKey) {
        let ttl = self.limits().presence_ttl;
        Self::prune_room(&mut self.inner.lock(), key, ttl, Instant::now());
    }

    pub fn list(&self, key: &RoomKey) -> (Vec<EditorView>, u64) {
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

    pub fn join_or_heartbeat(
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

    pub fn leave(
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

    pub fn subscribe(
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

    /// Rooms with active streams on `branch_id` whose graph is in `scope`.
    pub fn subscribed_rooms(&self, branch_id: uuid::Uuid, scope: &[String]) -> Vec<RoomKey> {
        let inner = self.inner.lock();
        inner
            .rooms
            .iter()
            .filter(|(k, r)| {
                r.active_streams > 0 && k.branch_id == branch_id && scope.contains(&k.graph)
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Deliver prepared room events to any currently subscribed rooms.
    pub fn send_events(&self, events: Vec<(RoomKey, RoomEvent)>) {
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
    pub fn retain(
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

    #[cfg(any(test, feature = "failpoints"))]
    pub fn stats(&self) -> (usize, usize, usize) {
        let inner = self.inner.lock();
        (inner.rooms.len(), inner.total_sessions, inner.total_streams)
    }

    #[cfg(any(test, feature = "failpoints"))]
    pub fn retained_bytes(&self) -> usize {
        self.retained.load(Ordering::Relaxed)
    }
}

pub struct StreamGuard {
    hub: Arc<CoeditHub>,
    key: RoomKey,
    principal_id: String,
    /// the bound session and the generation of this stream's binding
    bound: Option<(String, u64)>,
    /// keep the bound session when the stream ends by rotation; the client reconnects
    /// and the TTL removes a session it abandons
    pub keep_bound: bool,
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
