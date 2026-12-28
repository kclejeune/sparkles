//! `GET /api/v1/datasets/{ds}/live`: a live query over server-sent events (spec F13 §2.3).
//!
//! The query is a SELECT, ASK or CONSTRUCT query that a view could be. The stream
//! starts with the result in `snapshot` events of at most 10,000 rows, the last with
//! `more: false`, and then sends a `diff` event after each commit that changes the
//! result. Only complete results advance the event id. A client that reconnects with
//! `Last-Event-ID` (or `after=commit:N`) gets the change since that commit, or a
//! `reset` with the whole result when the server cannot compute it. `coalesceMs`
//! merges the diffs of commits that arrive within the interval.
//!
//! A row is `{"values": [term, …]}` in the order of `vars`, with SPARQL JSON terms and
//! `null` for unbound, plus `"count"` when the row was added or removed more than once.
//! A query with `ORDER BY` gives each row its `"position"` in the result, 0 for the
//! first: a snapshot lists the rows in order, and a diff gives a removed row its position
//! before the change and an added row its position after it (spec F13 §4.4). Its event
//! ids name the order beside the commit, since rows that `ORDER BY` does not tell apart
//! can stand otherwise after a restart, and a resume in another order starts with a
//! `reset`.
//! ASK streams `{commit, value}`. The stream ends when the client closes it, when the
//! server drains, and with an `error` event when the subscription fails or the access
//! policy changes.

use super::*;
use futures_util::StreamExt;
use sparkles::incr::live::QueuedEvent;
use sparkles::incr::{LiveEvent, LiveOptions, LiveQuery, LiveRow};
use sparkles_runtime::server_memory::transfer::Meter;
use std::time::Instant;

/// The most rows a `snapshot` event carries.
const PAGE_ROWS: usize = 10_000;
/// The longest merge window of `coalesceMs`.
const MAX_COALESCE: Duration = Duration::from_secs(60);

fn bad(msg: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, msg)
}

fn row_json(r: &LiveRow) -> J {
    let values: Vec<J> = r
        .terms
        .iter()
        .map(|t| t.as_ref().map_or(J::Null, results::term_json))
        .collect();
    let mut row = json!({ "values": values });
    if r.count != 1 {
        row["count"] = r.count.into();
    }
    if let Some(p) = r.position {
        row["position"] = p.into();
    }
    row
}

/// Bound the serialized page independently of its row count. A single wide
/// row can occupy a larger page, but a change is atomic and never split.
const PAGE_BYTES: usize = 1 << 20;
const MAX_ROW_BYTES: usize = 8 << 20;

fn row_bytes(row: &LiveRow, meter: &Meter, needed: &mut usize) -> Option<Bytes> {
    let width = row.terms.iter().try_fold(128usize, |n, term| {
        n.checked_add(256)?
            .checked_add(term.as_ref().map_or(0, sparkles::explain::term_bytes))
    })?;
    if width > MAX_ROW_BYTES {
        return None;
    }
    // Escaped control characters can take six bytes. Cover the term JSON
    // and transient serialization buffers as well as the resulting bytes.
    let scratch = width.checked_mul(10)?;
    let credit = meter
        .reserve(scratch)
        .inspect_err(|_| *needed = PAGE_BYTES + scratch)
        .ok()?;
    let bytes = serde_json::to_vec(&row_json(row)).ok()?;
    if bytes.len() > MAX_ROW_BYTES {
        return None;
    }
    Some(credit.attach(bytes.into()))
}

fn page(
    answer: &mut QueuedEvent,
    start: usize,
    checkpoint: Option<u64>,
    meter: &Meter,
    needed: &mut usize,
    id: Option<&str>,
) -> Option<(Bytes, Option<usize>)> {
    use std::io::Write;
    let mut credit = meter
        .reserve(PAGE_BYTES)
        .inspect_err(|_| *needed = PAGE_BYTES)
        .ok()?;
    let mut out = Vec::new();
    let mut next = None;
    let event = match &answer.event {
        LiveEvent::Snapshot { reset: true, .. } => "reset",
        LiveEvent::Snapshot { .. } => "snapshot",
        LiveEvent::Value { .. } | LiveEvent::Diff { .. } => "diff",
        LiveEvent::Error { .. } => "error",
    };
    if let Some(id) = id {
        out.extend_from_slice(b"{\"id\":");
        serde_json::to_writer(&mut out, id).ok()?;
        write!(out, ",\"event\":\"{event}\",\"data\":").ok()?;
    } else {
        write!(out, "event: {event}\ndata: ").ok()?;
    }
    match &answer.event {
        LiveEvent::Snapshot {
            commit,
            vars,
            rows,
            value,
            ..
        } => {
            write!(out, "{{\"commit\":{commit},").ok()?;
            if let Some(value) = value {
                write!(out, "\"value\":{value}}}").ok()?;
            } else {
                if vars
                    .iter()
                    .try_fold(0usize, |sum, s| sum.checked_add(s.len() + 3))?
                    > PAGE_BYTES / 8
                {
                    return None;
                }
                out.extend_from_slice(b"\"vars\":");
                serde_json::to_writer(&mut out, vars.as_ref()).ok()?;
                out.extend_from_slice(b",\"rows\":[");
                let rows = rows.clone();
                let mut accepted = 0;
                let mut push = |row: &LiveRow| {
                    let Some(bytes) = row_bytes(row, meter, needed) else {
                        return false;
                    };
                    let end = out.len() + bytes.len() + 80;
                    if end > PAGE_BYTES
                        && (accepted > 0
                            || credit
                                .grow(end - PAGE_BYTES)
                                .inspect_err(|_| *needed = end + bytes.len())
                                .is_err())
                    {
                        return false;
                    }
                    if accepted != 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(&bytes);
                    accepted += 1;
                    true
                };
                let more = match answer.visit_page(PAGE_ROWS, &mut push).ok()? {
                    Some(more) => more,
                    None => {
                        for row in rows.iter().skip(start).take(PAGE_ROWS) {
                            if !push(row) {
                                break;
                            }
                        }
                        start + accepted < rows.len()
                    }
                };
                if more {
                    if accepted == 0 {
                        return None;
                    }
                    next = Some(start + accepted);
                }
                write!(out, "],\"more\":{more}}}").ok()?;
            }
        }
        LiveEvent::Diff {
            commit,
            from,
            removed,
            added,
        } => {
            let from = checkpoint.unwrap_or(*from);
            write!(out, "{{\"commit\":{commit},\"from\":{from}").ok()?;
            for (field, rows) in [("removed", removed), ("added", added)] {
                write!(out, ",\"{field}\":[").ok()?;
                for (i, row) in rows.iter().enumerate() {
                    let bytes = row_bytes(row, meter, needed)?;
                    if out.len() + bytes.len() + 80 > PAGE_BYTES {
                        return None;
                    }
                    if i != 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(&bytes);
                }
                out.push(b']');
            }
            out.push(b'}');
        }
        LiveEvent::Value {
            commit,
            from,
            value,
        } => {
            let from = checkpoint.unwrap_or(*from);
            write!(
                out,
                "{{\"commit\":{commit},\"from\":{from},\"value\":{value}}}"
            )
            .ok()?;
        }
        LiveEvent::Error { code, message } => {
            if code.len().saturating_add(message.len()) > PAGE_BYTES / 8 {
                return None;
            }

            serde_json::to_writer(&mut out, &json!({"code":code, "error":message})).ok()?;
        }
    }
    let complete = answer.event.commit().filter(|_| next.is_none());
    if id.is_some() {
        // a server-sent event has its cursor as its id, and a message has a member
        if let (Some(commit), Some(order)) = (complete, answer.order) {
            write!(out, ",\"resume\":\"commit:{commit}.{order:016x}\"").ok()?;
        }
        out.push(b'}');
    } else {
        if let Some(commit) = complete {
            write!(out, "\nid: {commit}").ok()?;
            if let Some(order) = answer.order {
                write!(out, ".{order:016x}").ok()?;
            }
        }
        out.extend_from_slice(b"\n\n");
    }
    Some((credit.attach(out.into_boxed_slice().into()), next))
}

/// Where a client resumes: the commit of its rows, and for an ordered query the name of
/// the order they are in.
type Cursor = (u64, Option<u64>);

/// A cursor from `commit:N`, `N` or the event id `N.ORDER` of an ordered query.
fn cursor_param(v: &str) -> Option<Cursor> {
    let v = v.strip_prefix("commit:").unwrap_or(v).trim();
    match v.split_once('.') {
        None => Some((v.parse().ok()?, None)),
        Some((commit, order)) => Some((
            commit.parse().ok()?,
            Some(u64::from_str_radix(order, 16).ok()?),
        )),
    }
}

/// The error that ends a stream whose caller's access changed or ended.
fn access_changed() -> QueuedEvent {
    QueuedEvent::error(
        "access-changed",
        "the access policy, a disclosure registry or the caller's credential changed or expired; reconnect to read under the new rules",
    )
}

// Opening identity alone survives rename. Pin the name used by the grant,
// the immutable branch UUID and the rename epoch (including rename back).
#[derive(Clone)]
struct LiveAccess {
    principal: Principal,
    branch: uuid::Uuid,
    identity: (String, u64),
}

impl LiveAccess {
    fn bind(ds: &Dataset, principal: Principal) -> ApiResult<Self> {
        let identity = ds
            .store
            .branch_identity()
            .filter(|(name, _)| {
                principal.is_local()
                    || name
                        == principal
                            .branch
                            .as_deref()
                            .unwrap_or(sparkles::branch::MAIN)
            })
            .ok_or_else(|| err(StatusCode::FORBIDDEN, "live query branch changed"))?;
        Ok(Self {
            principal,
            branch: ds.store.branch_id(),
            identity,
        })
    }

    fn current(&self, ds: &Dataset) -> bool {
        self.branch == ds.store.branch_id()
            && ds.store.branch_identity().as_ref() == Some(&self.identity)
    }
}

struct Stream {
    id: Option<String>,
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    live: Arc<LiveQuery>,
    _subscriber: sparkles_runtime::server_memory::transfer::Subscriber,
    coalesce: Duration,
    /// Last complete answer, initially the cursor supplied on this connection.
    checkpoint: Option<u64>,
    /// One immutable answer and the next row to send. Never interleave a diff.
    sending: Option<(QueuedEvent, usize)>,
    /// the caller, whose views were decided under its authority: a policy change or
    /// the revocation of its own credential ends the stream
    access: LiveAccess,
    /// whether `principal` is restricted on this dataset, so dataset evidence changes
    /// must invalidate queued events and end the stream
    restricted: bool,
    /// dataset managed-registry generation when the subscription opened
    managed_gen: u64,
    /// evidence visibility key when the subscription opened
    evidence_key: Option<String>,
    done: bool,
    /// an event read while coalescing that does not merge
    pending: Option<QueuedEvent>,
}

impl Stream {
    fn access_current(&self) -> bool {
        if !self.access.current(&self.ds)
            || !self.st.access_current(&self.access.principal)
            || !self.st.opening_current(&self.ds)
            || self.ds.offline.load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        if !self.restricted {
            return true;
        }
        let (now_gen, now_ev_key) = self.ds.store.snapshot().evidence_visibility_stamp();
        now_gen == self.managed_gen
            && self.evidence_key.as_deref() != Some("unavailable")
            && now_ev_key == self.evidence_key
    }

    async fn recv(&mut self) -> Option<QueuedEvent> {
        loop {
            if self.st.phase() == sparkles_runtime::obs::Phase::Draining {
                return None;
            }
            if !self.access_current() {
                return Some(access_changed());
            }
            tokio::select! {
                e = self.live.recv_leased() => {
                    // an event read after the access ended is not sent
                    if e.is_some() && !self.access_current() {
                        return Some(access_changed());
                    }
                    return e;
                }
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    async fn next(mut self) -> Option<(Result<Bytes, std::convert::Infallible>, Stream)> {
        loop {
            if self.st.phase() == sparkles_runtime::obs::Phase::Draining {
                return None;
            }
            // Checked before every event, so the rest of a paged snapshot and events
            // read or merged under an access that has since ended are dropped.
            if !self.done && !self.access_current() {
                self.sending = Some((access_changed(), 0));
                self.pending = None;
                self.done = true;
            }
            if let Some((mut answer, start)) = self.sending.take() {
                let meter = self.st.admission.response_meter();
                // A failure before accepting the first row leaves the pinned
                // position untouched. Wait for other transfers to drain, but
                // never spin on a row larger than the entire allowance.
                let attempt = tokio::time::timeout(self.st.stream_idle_timeout, async {
                    loop {
                        let mut needed = 0;
                        let result = page(
                            &mut answer,
                            start,
                            self.checkpoint,
                            &meter,
                            &mut needed,
                            self.id.as_deref(),
                        );
                        if result.is_some() || needed == 0 || !meter.wait_for_room(needed).await {
                            break result;
                        }
                        if !self.done && !self.access_current() {
                            break None;
                        }
                    }
                })
                .await;
                if !self.done && !self.access_current() {
                    continue;
                }
                let Ok(Some((bytes, next))) = attempt else {
                    if matches!(answer.event, LiveEvent::Diff { .. }) {
                        if self
                            .pending
                            .as_ref()
                            .is_some_and(|e| matches!(e.event, LiveEvent::Error { .. }))
                        {
                            continue;
                        }
                        if attempt.is_ok() {
                            self.pending = None;
                            self.live.request_reset();
                            continue;
                        }
                    }
                    self.done = true;
                    self.live.close();
                    self.pending = None;
                    if let Some(id) = &self.id {
                        let error = json!({"id":id, "event":"error", "data":{"code":"over-budget","error":"live page expired; reconnect for a new snapshot"}});
                        return Some((Ok(Bytes::from(error.to_string())), self));
                    }
                    return Some((Ok(Bytes::from_static(b"event: error\ndata: {\"code\":\"over-budget\",\"error\":\"live page expired; reconnect for a new snapshot\"}\n\n")), self));
                };
                if let Some(at) = next {
                    self.sending = Some((answer, at));
                } else if let Some(commit) = answer.event.commit() {
                    self.checkpoint = Some(commit);
                }
                return Some((Ok(bytes), self));
            }
            if self.done {
                return None;
            }
            let mut e = match self.pending.take() {
                Some(e) => e,
                None => self.recv().await?,
            };
            if !self.coalesce.is_zero()
                && matches!(e.event, LiveEvent::Diff { .. } | LiveEvent::Value { .. })
            {
                #[cfg(all(test, feature = "auth"))]
                if let Some(a) = &self.st.auth {
                    a.run_hook(|h| &mut h.coalescing);
                }
                let until = Instant::now() + self.coalesce;
                // Waits at most a second at a time, so an access that ends while
                // diffs are merged ends the stream instead of sending them.
                while let Some(left) = until.checked_duration_since(Instant::now()) {
                    if !self.access_current() {
                        break;
                    }
                    let tick = left.min(Duration::from_secs(1));
                    match tokio::time::timeout(tick, self.live.recv_leased()).await {
                        Ok(Some(next)) => match self.live.merge_leased(&e, &next) {
                            Some(m) => e = m,
                            None => {
                                self.pending = Some(next);
                                break;
                            }
                        },
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
                // the check at the top of the loop sends the error instead
                if !self.access_current() {
                    continue;
                }
                // a merge that cancels out sends nothing
                if let LiveEvent::Diff { removed, added, .. } = &e.event
                    && removed.is_empty()
                    && added.is_empty()
                {
                    continue;
                }
            }
            if matches!(e.event, LiveEvent::Error { .. }) {
                self.done = true;
            }
            self.sending = Some((e, 0));
        }
    }
}

pub(super) async fn live(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let Some(query) = params.get("query").map(str::to_string) else {
        return Err(bad("a live query needs ?query="));
    };
    let last_event = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(cursor_param);
    let after = match (last_event, params.get("after")) {
        (Some(n), _) => Some(n),
        (None, Some(v)) => Some(cursor_param(v).ok_or_else(|| bad("after takes commit:N"))?),
        (None, None) => None,
    };
    let coalesce = match params.get("coalesceMs") {
        None => Duration::ZERO,
        Some(v) => match v.parse::<u64>() {
            Ok(ms) => Duration::from_millis(ms).min(MAX_COALESCE),
            Err(_) => return Err(bad("coalesceMs must be a number of milliseconds")),
        },
    };
    let access = LiveAccess::bind(&ds, p)?;
    let stream = subscribe(st, ds, access, query, after, coalesce, None).await?;
    let events = futures_util::stream::unfold(stream, Stream::next);
    // Keep the pending receive future alive between keep-alives. Cancelling
    // it could lose a coalesced change or the remainder of a pinned snapshot.
    let frames = futures_util::stream::unfold(Box::pin(events), |mut events| async move {
        let frame = match tokio::time::timeout(Duration::from_secs(15), events.next()).await {
            Ok(frame) => frame?,
            Err(_) => Ok(Bytes::from_static(b":\n\n")),
        };
        Some((frame, events))
    });
    let mut resp = Response::new(axum::body::Body::from_stream(frames));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(resp)
}

async fn subscribe(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    bound: LiveAccess,
    query: String,
    after: Option<Cursor>,
    coalesce: Duration,
    id: Option<String>,
) -> ApiResult<Stream> {
    let p = &bound.principal;
    let access = p.view(&ds.name, sparkles_runtime::auth::Endpoint::Query);
    let restricted = access.as_ref().is_some_and(|a| !a.reads_everything());
    let (managed_gen, evidence_key) = if restricted {
        ds.store.snapshot().evidence_visibility_stamp()
    } else {
        (ds.store.managed_generation(), None)
    };
    let order = after.and_then(|(_, order)| order);
    let after = after.map(|(commit, _)| commit);
    let o = LiveOptions {
        after,
        order,
        max_memory_bytes: None,
        principal: (!p.is_local()).then(|| p.rate_key()),
    };
    let subscriber = st.admission.subscribe(
        p.rate_key(),
        if p.is_local() {
            st.views_options.max_live
        } else {
            st.views_options.max_live_per_principal
        },
    )?;
    let ds2 = ds.clone();
    let (live, subscriber) =
        blocking(move || Ok((ds2.dataset.live_paged_as(&query, access, &o)?, subscriber))).await?;
    Ok(Stream {
        id,
        st: st.clone(),
        ds: ds.clone(),
        live: Arc::new(live),
        _subscriber: subscriber,
        coalesce,
        checkpoint: after,
        sending: None,
        access: bound,
        restricted,
        managed_gen,
        evidence_key,
        done: false,
        pending: None,
    })
}

pub(super) mod provenance;
mod ws;
pub(super) use ws::websocket;

#[tokio::test]
async fn an_oversized_diff_does_not_discard_a_coalesced_terminal_error() {
    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = st.attach("c", DbType::Mem, None).unwrap();
    let live = ds
        .dataset
        .live_paged_as(
            "SELECT ?o WHERE { ?s ?p ?o }",
            None,
            &LiveOptions::default(),
        )
        .unwrap();
    let mut answer = live.recv_leased().await.unwrap();
    answer.event = LiveEvent::Diff {
        from: 1,
        commit: 2,
        removed: Arc::new([]),
        added: Arc::new([LiveRow {
            terms: vec![Some(
                oxrdf::Literal::new_simple_literal("x".repeat(PAGE_BYTES)).into(),
            )],
            count: 1,
            position: None,
        }]),
    };
    let principal = Principal::local();
    let stream = Stream {
        id: None,
        _subscriber: st
            .admission
            .subscribe(principal.rate_key(), 1)
            .unwrap_or_else(|e| panic!("{}", e.1)),
        access: LiveAccess::bind(&ds, principal).unwrap_or_else(|e| panic!("{}", e.1)),
        st,
        ds,
        live: Arc::new(live),
        coalesce: Duration::ZERO,
        checkpoint: Some(1),
        sending: Some((answer, 0)),
        restricted: false,
        managed_gen: 0,
        evidence_key: None,
        done: false,
        pending: Some(QueuedEvent::error("stopped", "query terminated")),
    };
    let (event, stream) = stream.next().await.unwrap();
    let frame = event.unwrap();
    assert!(
        std::str::from_utf8(&frame)
            .unwrap()
            .contains("\"code\":\"stopped\"")
    );
    assert_eq!(stream.checkpoint, Some(1));
    assert!(stream.next().await.is_none());
}
