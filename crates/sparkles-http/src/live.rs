//! `GET /{ds}/live`: a live query over server-sent events (spec F13 §2.3).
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
//! A query with `ORDER BY` and `LIMIT` gives each row its `"position"` in the result, 0
//! for the first: a snapshot lists the rows in order, and a diff gives a removed row its
//! position before the change and an added row its position after it (spec F13 §4.4).
//! ASK streams `{commit, value}`. The stream ends when the client closes it, when the
//! server drains, and with an `error` event when the subscription fails or the access
//! policy changes.

use super::*;
use axum::response::sse::{Event, KeepAlive, Sse};
use sparkles::incr::{LiveEvent, LiveOptions, LiveQuery, LiveRow};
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

/// The SSE events of a live event.
fn events(e: &LiveEvent) -> Vec<Event> {
    match e {
        LiveEvent::Snapshot {
            commit,
            vars,
            rows,
            value,
            reset,
        } => {
            let name = if *reset { "reset" } else { "snapshot" };
            let id = commit.to_string();
            if let Some(v) = value {
                return vec![
                    Event::default()
                        .event(name)
                        .id(id)
                        .data(json!({ "commit": commit, "value": v }).to_string()),
                ];
            }
            let pages: Vec<&[LiveRow]> = if rows.is_empty() {
                vec![&[]]
            } else {
                rows.chunks(PAGE_ROWS).collect()
            };
            let n = pages.len();
            pages
                .into_iter()
                .enumerate()
                .map(|(i, page)| {
                    let rows: Vec<J> = page.iter().map(row_json).collect();
                    // EventSource retains the previous id when an event omits it.
                    // A partial replacement must never become the resume point.
                    let more = i + 1 < n;
                    let event = Event::default().event(name);
                    let event = if more { event } else { event.id(&id) };
                    event.data(
                        json!({
                            "commit": commit,
                            "vars": &**vars,
                            "rows": rows,
                            "more": more,
                        })
                        .to_string(),
                    )
                })
                .collect()
        }
        LiveEvent::Diff {
            commit,
            from,
            removed,
            added,
        } => vec![
            Event::default().event("diff").id(commit.to_string()).data(
                json!({
                    "commit": commit,
                    "from": from,
                    "removed": removed.iter().map(row_json).collect::<Vec<_>>(),
                    "added": added.iter().map(row_json).collect::<Vec<_>>(),
                })
                .to_string(),
            ),
        ],
        LiveEvent::Value {
            commit,
            from,
            value,
        } => vec![
            Event::default()
                .event("diff")
                .id(commit.to_string())
                .data(json!({ "commit": commit, "from": from, "value": value }).to_string()),
        ],
        LiveEvent::Error { code, message } => vec![
            Event::default()
                .event("error")
                .data(json!({ "code": code, "error": message }).to_string()),
        ],
    }
}

/// A commit number from `commit:N` or `N`.
fn commit_param(v: &str) -> Option<u64> {
    v.strip_prefix("commit:").unwrap_or(v).trim().parse().ok()
}

/// The error that ends a stream whose caller's access changed or ended.
fn access_changed() -> LiveEvent {
    LiveEvent::Error {
        code: "access-changed".into(),
        message: "the access policy, a disclosure registry or the caller's credential changed or expired; reconnect to read under the new rules".into(),
    }
}

struct Stream {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    live: Arc<LiveQuery>,
    coalesce: Duration,
    queue: std::collections::VecDeque<Event>,
    /// the caller, whose views were decided under its authority: a policy change or
    /// the revocation of its own credential ends the stream
    principal: Principal,
    /// whether `principal` is restricted on this dataset, so dataset evidence changes
    /// must invalidate queued events and end the stream
    restricted: bool,
    /// dataset managed-registry generation when the subscription opened
    managed_gen: u64,
    /// evidence visibility key when the subscription opened
    evidence_key: Option<String>,
    done: bool,
    /// an event read while coalescing that does not merge
    pending: Option<LiveEvent>,
}

impl Stream {
    fn access_current(&self) -> bool {
        if !self.st.access_current(&self.principal) {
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

    async fn recv(&mut self) -> Option<LiveEvent> {
        loop {
            if self.st.phase() == sparkles_runtime::obs::Phase::Draining {
                return None;
            }
            if !self.access_current() {
                return Some(access_changed());
            }
            tokio::select! {
                e = self.live.recv() => {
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

    async fn next(mut self) -> Option<(Result<Event, std::convert::Infallible>, Stream)> {
        loop {
            // Checked before every event, so the rest of a paged snapshot and events
            // read or merged under an access that has since ended are dropped.
            if !self.done && !self.access_current() {
                self.queue.clear();
                self.pending = None;
                self.done = true;
                self.queue.extend(events(&access_changed()));
            }
            if let Some(e) = self.queue.pop_front() {
                return Some((Ok(e), self));
            }
            if self.done {
                return None;
            }
            let mut e = match self.pending.take() {
                Some(e) => e,
                None => self.recv().await?,
            };
            // positioned diffs do not merge, so waiting for the next would only delay them
            if !self.coalesce.is_zero()
                && !e.positioned()
                && matches!(e, LiveEvent::Diff { .. } | LiveEvent::Value { .. })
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
                    match tokio::time::timeout(tick, self.live.recv()).await {
                        Ok(Some(next)) => match e.merge(&next) {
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
                if let LiveEvent::Diff { removed, added, .. } = &e
                    && removed.is_empty()
                    && added.is_empty()
                {
                    continue;
                }
            }
            if matches!(e, LiveEvent::Error { .. }) {
                self.done = true;
            }
            self.queue.extend(events(&e));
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
        .and_then(commit_param);
    let after = match (last_event, params.get("after")) {
        (Some(n), _) => Some(n),
        (None, Some(v)) => Some(commit_param(v).ok_or_else(|| bad("after takes commit:N"))?),
        (None, None) => None,
    };
    let coalesce = match params.get("coalesceMs") {
        None => Duration::ZERO,
        Some(v) => match v.parse::<u64>() {
            Ok(ms) => Duration::from_millis(ms).min(MAX_COALESCE),
            Err(_) => return Err(bad("coalesceMs must be a number of milliseconds")),
        },
    };
    let access = p.view(&ds.name, sparkles_runtime::auth::Endpoint::Query);
    let restricted = access.as_ref().is_some_and(|a| !a.reads_everything());
    let (managed_gen, evidence_key) = if restricted {
        ds.store.snapshot().evidence_visibility_stamp()
    } else {
        (ds.store.managed_generation(), None)
    };
    let o = LiveOptions {
        after,
        max_memory_bytes: None,
        principal: (!p.is_local()).then(|| p.rate_key()),
    };
    let ds2 = ds.clone();
    let live = blocking(move || Ok(ds2.dataset.live_as(&query, access, &o)?)).await?;
    let stream = Stream {
        st: st.clone(),
        ds: ds.clone(),
        live: Arc::new(live),
        coalesce,
        queue: Default::default(),
        principal: p,
        restricted,
        managed_gen,
        evidence_key,
        done: false,
        pending: None,
    };
    let events = futures_util::stream::unfold(stream, Stream::next);
    let mut resp = Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(resp)
}
