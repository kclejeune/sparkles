//! Query inventory, cancellation and live progress (U04). The inventory never holds query
//! text or bindings. A query that was asked for its progress keeps its plan, which names
//! terms of the query. Only its owner and server administrators can read it, and only
//! while they may read everything that the query could.
use super::*;
use axum::response::sse::{Event, KeepAlive, Sse};
use serde::Serialize;
use sparkles::sparql::progress::{NodeProgress, Outcome, Progress, ProgressSnapshot};
use sparkles_runtime::state::running::{Query, Watch, may_read_progress};
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio::sync::watch;

/// The request header that asks a query to report its operators while it runs.
pub(super) const SPARKLES_PROGRESS: &str = "sparkles-progress";
/// The time between two `progress` events.
const EVERY: Duration = Duration::from_millis(250);
/// How long a stream waits for its query, so that a client can open it first.
const WAIT_FOR_QUERY: Duration = Duration::from_secs(5);
/// The time between two looks for a query or plan that is not there yet.
const LOOK: Duration = Duration::from_millis(20);
/// The caller may no longer read everything that the query could when it was sent.
const ACCESS_CHANGED: &str = "access-changed";
const CHANGED: &str = "the access policy or the caller's credential changed";

/// The progress a request asks for with `Sparkles-Progress: true`.
pub(super) fn requested(headers: &HeaderMap) -> ApiResult<Option<Arc<Progress>>> {
    match headers.get(SPARKLES_PROGRESS).map(|v| v.as_bytes()) {
        None => Ok(None),
        Some(v) if v.eq_ignore_ascii_case(b"false") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case(b"true") => Ok(Some(Progress::new())),
        Some(_) => Err(err(
            StatusCode::BAD_REQUEST,
            "Sparkles-Progress must be true or false",
        )),
    }
}

fn snapshot(q: &Query) -> J {
    let figures = q.figures();
    let mut j = json!({
        "registration": q.registration,
        "id": q.id, "dataset": q.dataset, "branch": q.branch, "principal": q.principal,
        "startedAt": q.started_at, "elapsedMs": q.started.elapsed().as_millis(),
        "state": if q.cancel.load(Ordering::Relaxed) { "cancelling" } else { "running" },
        "phase": figures.phase.as_str(),
        "rowsEmitted": figures.rows_emitted,
        "memoryBytes": figures.memory_bytes,
    });
    if let Some(limit) = q.memory_limit {
        j["memoryLimitBytes"] = limit.into();
    }
    if let Some(metadata) = q.metadata.get() {
        j["metadata"] = metadata.as_str().into();
    }
    if let Some(timeout) = q.timeout {
        j["timeoutMs"] = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .into();
    }
    j
}

/// The inventory entry of `q` with its operators. The plan is written as the text it is
/// kept as, since a parsed plan may nest deeper than a server thread's stack.
fn detailed(q: &Query, watch: &Watch) -> ApiResult {
    #[derive(Serialize)]
    struct Detailed {
        #[serde(flatten)]
        query: J,
        #[serde(flatten)]
        progress: ProgressSnapshot,
    }
    // read first, so that an entry with the state `ended` has the final figures
    let ended = *watch.ended().borrow();
    let mut query = snapshot(q);
    if let Some(fields) = query.as_object_mut() {
        // the progress has the time the query took, once it has ended
        fields.remove("elapsedMs");
        if ended {
            fields.insert("state".into(), "ended".into());
        }
    }
    let progress = watch.progress.snapshot();
    Ok(Json(Detailed { query, progress }).into_response())
}

pub(super) async fn list(State(st): St, Extension(p): Extension<Principal>, uri: Uri) -> Json<J> {
    let params = Params::from_query(&uri);
    Json(J::Array(
        st.running
            .visible(&p)
            .iter()
            .filter(|q| params.get("dataset").is_none_or(|name| q.dataset == name))
            .map(|q| snapshot(q))
            .collect(),
    ))
}

/// The query `id` of `entries` that the parameters select.
fn select(entries: Vec<Arc<Query>>, id: &str, params: &Params) -> Vec<Arc<Query>> {
    entries
        .into_iter()
        .filter(|q| {
            q.id == id
                && params
                    .get("registration")
                    .is_none_or(|key| q.registration == key)
                && params
                    .get("principal")
                    .is_none_or(|owner| q.principal == owner)
        })
        .collect()
}

/// The active query `id`, which may not be there or not be the caller's to see.
fn active(
    st: &AppState,
    p: &Principal,
    id: &str,
    params: &Params,
) -> ApiResult<Option<Arc<Query>>> {
    let mut matches = select(st.running.visible(p), id, params);
    if matches.len() > 1 {
        return Err(err(
            StatusCode::CONFLICT,
            "several active queries use this id, specify registration",
        ));
    }
    Ok(matches.pop())
}

/// The active query `id`, or the last one of that id whose end is still kept.
fn active_or_ended(
    st: &AppState,
    p: &Principal,
    id: &str,
    params: &Params,
) -> ApiResult<Option<Arc<Query>>> {
    if let Some(q) = active(st, p, id, params)? {
        return Ok(Some(q));
    }
    Ok(select(st.running.ended(p), id, params).into_iter().next())
}

fn unknown() -> ApiError {
    err(StatusCode::NOT_FOUND, "no such running query")
}

pub(super) async fn one(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    let params = Params::from_query(&uri);
    if method == Method::DELETE {
        let q = active(&st, &p, &id, &params)?.ok_or_else(unknown)?;
        q.cancel.store(true, Ordering::Relaxed);
        return Ok((StatusCode::ACCEPTED, Json(snapshot(&q))).into_response());
    }
    let events = headers
        .get(header::ACCEPT)
        .and_then(|a| a.to_str().ok())
        .is_some_and(|a| a.contains("text/event-stream"));
    if events {
        return stream(st, p, &id, &params).await;
    }
    let q = active_or_ended(&st, &p, &id, &params)?.ok_or_else(unknown)?;
    match &q.watch {
        Some(watch) if may_read_progress(&p, &q) => detailed(&q, watch),
        // its owner still sees and cancels a query whose plan it may no longer read
        _ => Ok(Json(snapshot(&q)).into_response()),
    }
}

/// `GET /api/v1/server/queries/{id}` as server-sent events: `plan` once the query is planned,
/// `progress` with the operators that changed, and `end` with the outcome, the executed
/// plan and every operator.
async fn stream(st: Arc<AppState>, p: Principal, id: &str, params: &Params) -> ApiResult {
    let opened = Instant::now();
    let query = loop {
        if let Some(q) = active_or_ended(&st, &p, id, params)? {
            break q;
        }
        if opened.elapsed() >= WAIT_FOR_QUERY {
            return Err(unknown());
        }
        tokio::time::sleep(LOOK).await;
    };
    let Some(watch) = &query.watch else {
        return Err(err_code(
            StatusCode::CONFLICT,
            "no-progress",
            "the query was sent without Sparkles-Progress: true",
        ));
    };
    if !may_read_progress(&p, &query) {
        return Err(err_code(StatusCode::FORBIDDEN, ACCESS_CHANGED, CHANGED));
    }
    let (ended, progress) = (watch.ended(), watch.progress.clone());
    let watched = Watched {
        ended,
        st,
        p,
        query,
        progress,
        known: Vec::new(),
        next: Next::Plan,
    };
    let events = futures_util::stream::unfold(watched, Watched::next);
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Plan,
    /// The first counts follow the plan at once.
    First,
    Progress,
    Nothing,
}

struct Watched {
    st: Arc<AppState>,
    p: Principal,
    query: Arc<Query>,
    progress: Arc<Progress>,
    ended: watch::Receiver<bool>,
    /// The operators as the client knows them.
    known: Vec<NodeProgress>,
    next: Next,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct End<'a> {
    id: &'a str,
    outcome: Outcome,
    #[serde(flatten)]
    progress: ProgressSnapshot,
}

fn event(name: &str, data: &impl Serialize) -> Event {
    let data = serde_json::to_string(data).expect("progress serializes");
    Event::default().event(name).data(data)
}

impl Watched {
    async fn next(mut self) -> Option<(Result<Event, std::convert::Infallible>, Self)> {
        loop {
            let wait = match self.next {
                Next::Nothing => return None,
                Next::Plan => LOOK,
                Next::First => Duration::ZERO,
                Next::Progress => EVERY,
            };
            let already = *self.ended.borrow();
            let ended = already
                || tokio::time::timeout(wait, self.ended.wait_for(|ended| *ended))
                    .await
                    .is_ok();
            if !self.st.access_current(&self.p) || !may_read_progress(&self.p, &self.query) {
                self.next = Next::Nothing;
                let data = json!({ "error": CHANGED, "code": ACCESS_CHANGED });
                return Some((Ok(event("error", &data)), self));
            }
            if ended {
                self.next = Next::Nothing;
                let mut progress = self.progress.snapshot();
                let end = End {
                    id: &self.query.id,
                    // an ended query always has one
                    outcome: progress.outcome.take().unwrap_or(Outcome::Error),
                    progress,
                };
                return Some((Ok(event("end", &end)), self));
            }
            if self.next == Next::Plan {
                if !self.progress.is_planned() {
                    continue;
                }
                self.next = Next::First;
                let data = plan_event(&self.query, self.progress.snapshot());
                return Some((Ok(data), self));
            }
            self.next = Next::Progress;
            let mut now = self.progress.snapshot();
            now.plan = None;
            let nodes = now.nodes.clone();
            let mut at = 0;
            now.nodes.retain(|node| {
                let changed = self.known.get(at) != Some(node);
                at += 1;
                changed
            });
            self.known = nodes;
            if !now.nodes.is_empty() {
                return Some((Ok(event("progress", &now)), self));
            }
        }
    }
}

fn plan_event(q: &Query, progress: ProgressSnapshot) -> Event {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Plan<'a> {
        id: &'a str,
        registration: &'a str,
        dataset: &'a str,
        branch: &'a str,
        started_at: chrono::DateTime<chrono::Utc>,
        plan: Option<Arc<serde_json::value::RawValue>>,
    }
    let data = Plan {
        id: &q.id,
        registration: &q.registration,
        dataset: &q.dataset,
        branch: &q.branch,
        started_at: q.started_at,
        plan: progress.plan,
    };
    event("plan", &data)
}
