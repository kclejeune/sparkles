//! Source loads, checks, fetches and mirrors as background tasks (spec C30, phase 3B).
//!
//! The work is the one of the synchronous request. A task only adds the progress that a
//! client polls and the flag that `DELETE /$/tasks/{id}` sets.

use super::Pin;
use crate::auth::{Level, Principal, ServerPerm};
use crate::http::params::{Params, WriteDeadline};
use crate::http::{ApiResult, blocking, err_code};
use crate::state::{AppState, Task, TaskFailure, TaskHandle, TaskStarter};
use axum::Json;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use sparkles::guard::WriteOptions;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LOAD: &str = "source-load";
pub const CHECK: &str = "source-check";
pub const FETCH: &str = "source-fetch";
pub const PIN: &str = "source-pin";
pub const MIRROR: &str = "source-mirror";
const KINDS: [&str; 5] = [LOAD, CHECK, FETCH, PIN, MIRROR];
/// The shortest time between two reports of received bytes.
const EVERY: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Connecting,
    Transferring,
    Verifying,
    Installing,
    Publishing,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Connecting => "connecting",
            Phase::Transferring => "transferring",
            Phase::Verifying => "verifying",
            Phase::Installing => "installing",
            Phase::Publishing => "publishing",
        }
    }
}

/// What the task does now with the source at position `source` of `sources`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Position {
    phase: Phase,
    resource: String,
    version: String,
    source: usize,
    sources: usize,
    /// The verified prefix and the bytes received since.
    received_bytes: u64,
    total_bytes: Option<u64>,
    /// The length of the saved prefix that the transfer continues.
    resumed_from: Option<u64>,
    /// Whether the source store already held the file.
    reused: bool,
}

struct Inner {
    task: TaskHandle,
    at: Mutex<Reported>,
}

struct Reported {
    at: Position,
    /// When the task last got a position.
    when: Instant,
    /// Whether `at` is newer than what the task got.
    pending: bool,
}

/// Where a source operation reports to. The default reports nowhere, which is what a
/// synchronous request uses.
#[derive(Clone, Default)]
pub struct Progress(Option<Arc<Inner>>);

impl Progress {
    fn of(task: TaskHandle) -> Progress {
        let at = Position {
            phase: Phase::Connecting,
            resource: String::new(),
            version: String::new(),
            source: 0,
            sources: 0,
            received_bytes: 0,
            total_bytes: None,
            resumed_from: None,
            reused: false,
        };
        Progress(Some(Arc::new(Inner {
            task,
            at: Mutex::new(Reported {
                at,
                when: Instant::now(),
                pending: false,
            }),
        })))
    }

    fn change(&self, now: bool, f: impl FnOnce(&mut Position)) {
        let Some(inner) = &self.0 else { return };
        let mut state = inner.at.lock();
        f(&mut state.at);
        if !now && state.when.elapsed() < EVERY {
            state.pending = true;
            return;
        }
        state.when = Instant::now();
        state.pending = false;
        let at = &state.at;
        let part = match (at.phase, at.total_bytes) {
            (Phase::Verifying | Phase::Installing, _) => 1.0,
            (_, Some(total)) if total > 0 => at.received_bytes as f32 / total as f32,
            _ => 0.0,
        };
        let done = at.source.saturating_sub(1) as f32 + part.min(1.0);
        let fraction = match at.phase {
            Phase::Publishing => 0.95,
            _ => 0.9 * done / at.sources.max(1) as f32,
        };
        inner
            .task
            .report(fraction, at.phase.as_str(), json!({ "progress": at }));
    }

    /// Run a transfer and report the bytes that came too soon after the last report, since
    /// no other bytes may follow them for a long time.
    pub(super) async fn follow<T>(&self, transfer: impl Future<Output = T>) -> T {
        let Some(inner) = &self.0 else {
            return transfer.await;
        };
        tokio::pin!(transfer);
        loop {
            tokio::select! {
                result = &mut transfer => return result,
                () = tokio::time::sleep(EVERY) => {
                    let pending = inner.at.lock().pending;
                    if pending {
                        self.change(true, |_| {});
                    }
                }
            }
        }
    }

    /// Begin the source at `position` (from 1) of `sources`.
    pub(super) fn source(&self, pin: &Pin, position: usize, sources: usize, size: Option<u64>) {
        self.change(true, |at| {
            *at = Position {
                phase: Phase::Connecting,
                resource: pin.resource.clone(),
                version: pin.version.clone(),
                source: position,
                sources,
                received_bytes: 0,
                total_bytes: size,
                resumed_from: None,
                reused: false,
            };
        });
    }

    pub(super) fn phase(&self, phase: Phase) {
        self.change(true, |at| at.phase = phase);
    }

    /// The store holds the file, which is read and verified.
    pub(super) fn reused(&self) {
        self.change(true, |at| {
            at.phase = Phase::Verifying;
            at.reused = true;
        });
    }

    /// The transfer continues a saved prefix of `bytes`, or starts again with zero.
    pub(super) fn resumed(&self, bytes: u64) {
        self.change(true, |at| {
            at.received_bytes = bytes;
            at.resumed_from = (bytes > 0).then_some(bytes);
        });
    }

    pub(super) fn received(&self, bytes: u64, total: Option<u64>) {
        self.change(false, |at| {
            if at.phase == Phase::Connecting {
                at.phase = Phase::Transferring;
            }
            at.received_bytes = bytes;
            at.total_bytes = total;
        });
    }

    /// Refuse cancellation from now on, or fail when it was already requested.
    pub(super) fn begin_publication(&self) -> sparkles::Result<()> {
        self.0
            .as_ref()
            .map_or(Ok(()), |inner| inner.task.begin_publication())
    }

    /// Start the clock of a request's options, and let the task's cancellation end them.
    pub fn options(&self, deadline: WriteDeadline) -> WriteOptions {
        let (mut opts, _) = deadline.start();
        if let Some(inner) = &self.0 {
            opts.cancel = Some(inner.task.cancel_flag());
        }
        opts
    }

    fn end(&self, name: &str, value: Value) {
        if let Some(inner) = &self.0 {
            let state = inner.at.lock();
            inner
                .task
                .set_detail(json!({ "progress": state.at, name: value }));
        }
    }
}

/// Whether the request asks for a task (`async=true`).
pub fn asked(params: &Params) -> ApiResult<bool> {
    match params.get("async") {
        None | Some("false") => Ok(false),
        Some("" | "true") => Ok(true),
        Some(_) => Err(err_code(
            StatusCode::BAD_REQUEST,
            "bad-async",
            "async is true or false",
        )),
    }
}

/// Run `work` as a task of `p` on the catalog resources `ids`, and on `dataset` unless it
/// is empty. The caller has already decided that `p` may do it.
pub fn start<T: Serialize>(
    st: &Arc<AppState>,
    p: &Principal,
    kind: &'static str,
    dataset: &str,
    ids: impl IntoIterator<Item = String>,
    work: impl FnOnce(&Progress) -> ApiResult<T> + Send + 'static,
) -> ApiResult<Task> {
    debug_assert!(KINDS.contains(&kind));
    let starter = p.identity().map(|identity| TaskStarter {
        identity: identity.to_owned(),
        // an id has no spaces
        access: ids.into_iter().collect::<Vec<_>>().join(" "),
    });
    if starter.is_none() && !p.has(ServerPerm::ServerAdmin) {
        return Err(err_code(
            StatusCode::FORBIDDEN,
            "forbidden",
            "a caller without a name cannot follow a task; send the request without async",
        ));
    }
    st.task_room()
        .map_err(|m| err_code(StatusCode::SERVICE_UNAVAILABLE, "tasks-busy", m))?;
    // Downloads need the runtime, and a task runs on a thread of its own.
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|_| super::load::unreadable("the source download runtime is unavailable"))?;
    let (authority, principal) = (st.clone(), p.clone());
    Ok(st.start_task_by(kind, dataset, starter, move |task| {
        let _runtime = runtime.enter();
        let progress = Progress::of(task.clone());
        let result = if authority.access_current(&principal) {
            work(&progress)
        } else {
            Err(sparkles::Error::NotPermitted(
                "the caller's authorization changed before the task started".into(),
            )
            .into())
        };
        match result {
            Ok(done) => {
                progress.end("result", serde_json::to_value(done)?);
                Ok("done".into())
            }
            Err(_) if task.is_cancelled() => Err(sparkles::Error::Cancelled.into()),
            Err(e) => {
                let message = e.1["error"]
                    .as_str()
                    .unwrap_or("the source operation failed")
                    .to_owned();
                let mut error = e.1;
                error["status"] = e.0.as_u16().into();
                progress.end("error", error);
                Err(TaskFailure(message).into())
            }
        }
    }))
}

/// Answer an operation on the resource `id`: its result, or the task that runs it with
/// `async=true`. The dataset is empty for an operation without a target. `admit` refuses
/// what `p` may not start, before any request upstream.
#[allow(clippy::too_many_arguments)]
pub(super) async fn respond<T: Serialize + Send + 'static>(
    st: Arc<AppState>,
    p: Principal,
    kind: &'static str,
    (id, dataset): (String, String),
    uri: &Uri,
    headers: &HeaderMap,
    admit: impl FnOnce(&Arc<AppState>, &Principal) -> ApiResult<()> + Send + 'static,
    work: impl FnOnce(&Arc<AppState>, &Principal, &WriteOptions, &Progress) -> ApiResult<T>
    + Send
    + 'static,
) -> ApiResult<Response> {
    st.resources.grants.view(&p).changes(&id)?;
    super::http::writable(&st)?;
    let params = Params::from_query(uri);
    let background = asked(&params)?;
    let (deadline, cancel) = crate::http::body_write_options(&st, &params, headers, Some(&p))?;
    if !background {
        let _cancel = cancel;
        let (opts, _) = deadline.start();
        return blocking(move || {
            admit(&st, &p)?;
            Ok(Json(work(&st, &p, &opts, &Progress::default())?).into_response())
        })
        .await;
    }
    blocking(move || {
        admit(&st, &p)?;
        let (state, principal) = (st.clone(), p.clone());
        let task = start(&st, &p, kind, &dataset, [id], move |progress| {
            work(&state, &principal, &progress.options(deadline), progress)
        })?;
        Ok(crate::http::tasks_ctx::accepted(task))
    })
    .await
}

/// Whether `p` may follow and cancel `t`, or `None` for a task that is not of this module.
/// Its starter may as long as it sees every resource and the dataset of the task, and
/// server administrators always may.
pub fn follows(st: &AppState, p: &Principal, t: &Task) -> Option<bool> {
    if !KINDS.contains(&t.kind.as_str()) {
        return None;
    }
    let started = || {
        t.starter.as_ref().is_some_and(|s| {
            let view = st.resources.grants.view(p);
            p.identity() == Some(s.identity.as_str())
                && s.access.split(' ').all(|id| view.sees(id))
                && (t.dataset.is_empty() || p.can(&t.dataset, Level::Read))
        })
    };
    Some(p.has(ServerPerm::ServerAdmin) || started())
}
