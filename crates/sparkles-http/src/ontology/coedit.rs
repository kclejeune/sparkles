//! Real-time co-editing HTTP/SSE handlers and concurrent axiom-level merge planning
//! (spec U12, roadmap item 629). Hub state lives in [`sparkles_runtime::http::coedit`].

use super::*;
use axum::response::sse::{Event, KeepAlive, Sse};
use sparkles::handles::ontology::{EditOutcome, EditRequest, OntologyRequest};
use sparkles::history::At;
use sparkles::owl::{Annotation, Axiom, AxiomKind, AxiomType, ofn::Renderer};
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use sparkles_runtime::auth::{Endpoint, Kind, Level};
pub use sparkles_runtime::http::coedit::*;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Broadcast a committed ontology edit to the subscribed rooms of its branch whose
/// graph is in the write's mutation `scope` (the graphs it named and its target) and
/// whose entity the edit touches.
pub(super) fn broadcast_commit(
    hub: &CoeditHub,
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
    let subscribed = hub.subscribed_rooms(branch_id, &scope);
    if subscribed.is_empty() {
        return;
    }

    let limits = hub.limits();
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
            hub.retain(delta, bytes, &limits)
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
    hub.send_events(events);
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

/// `GET /api/v1/datasets/{ds}/ontology/coedit/presence?entity=IRI[&graph=GRAPH]`:
/// list active co-editors on one entity in a dataset/branch/graph.
pub(crate) async fn presence_get(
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

/// `POST /api/v1/datasets/{ds}/ontology/coedit/presence`:
/// join or refresh presence on one entity in a dataset/branch/graph.
pub(crate) async fn presence_post(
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

/// `DELETE /api/v1/datasets/{ds}/ontology/coedit/presence?entity=IRI&sessionId=ID[&graph=GRAPH]`:
/// remove an active presence session.
pub(crate) async fn presence_delete(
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
            if self.st.phase() == sparkles_runtime::obs::Phase::Draining {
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
                    if self.st.phase() == sparkles_runtime::obs::Phase::Draining || !self.access_current() {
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
            // The subscription outlives the HTTP request. Admit each historical
            // comparison independently and hold its credit through delta rendering.
            opts.grant = if let Some(pool) = st.catalog.pool() {
                let want = sparkles_runtime::server_memory::initial_grant(&st, pool);
                let wait = st
                    .admission
                    .wait
                    .min(deadline.checked_duration_since(Instant::now())?);
                let grant = pool
                    .admit_blocking(want, wait, || {
                        cancel_post.load(Ordering::Relaxed)
                            || Instant::now() >= deadline
                            || st.phase() == sparkles_runtime::obs::Phase::Draining
                    })
                    .ok()?;
                Some(Arc::new(grant))
            } else {
                None
            };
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
                return if self.st.phase() == sparkles_runtime::obs::Phase::Draining
                    || !self.access_current()
                {
                    self.cancel.0.store(true, Ordering::Relaxed);
                    Recomputed::Stopped
                } else {
                    Recomputed::Failed
                };
            };
            tokio::select! {
                r = &mut job => {
                    if self.st.phase() == sparkles_runtime::obs::Phase::Draining || !self.access_current() {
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
                    if self.st.phase() == sparkles_runtime::obs::Phase::Draining || !self.access_current() {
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

/// `GET /api/v1/datasets/{ds}/ontology/coedit/stream?entity=IRI[&graph=GRAPH][&sessionId=ID]`:
/// SSE stream of presence changes and committed entity-axiom deltas.
pub(crate) async fn stream(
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
// Concurrent axiom-level merge on `POST /api/v1/datasets/{ds}/ontology/axioms`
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
