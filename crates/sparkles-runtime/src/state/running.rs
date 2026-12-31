//! Active HTTP queries. A registration lives exactly as long as the disconnect
//! guard, including when the cursor hands that guard to the response body. A query that
//! was asked for its progress (U04) keeps answering with its end for [`KEEP_ENDED`].

use super::*;
use crate::auth::{Endpoint, Level, Principal, ServerPerm, on_branch};
use crate::http::StreamAbort;
use crate::obs::CancelOnDrop;
use sparkles::sparql::progress::{Outcome, Progress};
use sparkles::sparql::{QueryOptions, QueryPhase, QueryTelemetry};
use std::collections::VecDeque;
use std::sync::{OnceLock, Weak};
use std::time::Duration;
use tokio::sync::watch;

/// How long the progress of an ended query stays readable.
pub const KEEP_ENDED: Duration = Duration::from_secs(60);
/// The most ended queries kept. Each holds its executed plan. The oldest goes first.
pub const MAX_ENDED: usize = 128;
/// The most bytes of plans and operators that the ended queries hold together. Their
/// queries have returned the memory they were charged, so this is what bounds them. The
/// oldest goes first, and a query over the whole bound is not kept.
pub const MAX_ENDED_BYTES: u64 = 32 << 20;

#[derive(Default)]
pub struct RunningQueries {
    entries: Mutex<BTreeMap<(String, String), Arc<Query>>>,
    /// The ended queries with progress, the oldest first.
    ended: Mutex<Ended>,
}

pub struct Query {
    pub id: String,
    pub principal: String,
    pub registration: String,
    access_id: String,
    pub dataset: String,
    pub branch: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub started: Instant,
    pub cancel: Arc<AtomicBool>,
    /// The query's timeout, which starts when its execution does and stands still while
    /// the query waits for its client.
    pub timeout: Option<Duration>,
    pub memory_limit: Option<u64>,
    /// What the client says about the query, such as the `tx_metadata` of Bolt. Anyone who
    /// sees the query sees it, and no log or metric has it.
    pub metadata: OnceLock<String>,
    /// What the executor reports while the query runs. It holds no query text.
    pub telemetry: Arc<QueryTelemetry>,
    /// What a request that asked for its progress shares with its readers. Any other query
    /// allocates and does nothing for them.
    pub watch: Option<Watch>,
}

/// The figures of the whole query, as its executor reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Figures {
    pub phase: QueryPhase,
    pub rows_emitted: u64,
    pub memory_bytes: u64,
}

impl Query {
    /// The figures now, or those at the end of a watched query that has ended.
    pub fn figures(&self) -> Figures {
        let last = self.watch.as_ref().and_then(|watch| watch.last.get());
        last.copied().unwrap_or_else(|| Figures {
            phase: self.telemetry.phase(),
            rows_emitted: self.telemetry.rows_emitted(),
            memory_bytes: self.telemetry.memory_bytes(),
        })
    }
}

/// The progress of a query, and what its caller could read when it was sent.
pub struct Watch {
    pub progress: Arc<Progress>,
    /// The figures at the end, set before the end is published. A producer that finds its
    /// reader gone can still report to the telemetry while it unwinds.
    last: OnceLock<Figures>,
    ended: watch::Sender<bool>,
    /// Whether the response or the abort of its transfer has begun to publish the end.
    ending: AtomicBool,
    epoch: Option<u64>,
    /// The key of the caller's view, `None` when it read every quad.
    view: Option<String>,
}

impl Watch {
    fn new(p: &Principal, target: &str, progress: Arc<Progress>) -> Self {
        Self {
            progress,
            last: OnceLock::new(),
            ended: watch::Sender::new(false),
            ending: AtomicBool::new(false),
            epoch: p.access_epoch(),
            view: p.view(target, Endpoint::Query).map(|v| v.view_key()),
        }
    }

    /// Turns true when the query has ended and its response is written or abandoned.
    pub fn ended(&self) -> watch::Receiver<bool> {
        self.ended.subscribe()
    }
}

/// The ended queries with progress, the oldest first, within their limits.
#[derive(Default)]
struct Ended {
    queries: VecDeque<Kept>,
    bytes: u64,
}

struct Kept {
    at: Instant,
    bytes: u64,
    query: Arc<Query>,
}

impl Ended {
    /// Keep `query`, which holds `bytes`. Returns what had to go, which the caller drops
    /// once it has let go of the lock.
    fn keep(&mut self, query: Arc<Query>, bytes: u64) -> Vec<Kept> {
        let mut gone = self.forget();
        let kept = Kept {
            at: Instant::now(),
            bytes,
            query,
        };
        if bytes > MAX_ENDED_BYTES {
            gone.push(kept);
            return gone;
        }
        while self.queries.len() >= MAX_ENDED || self.bytes + bytes > MAX_ENDED_BYTES {
            let Some(oldest) = self.pop() else { break };
            gone.push(oldest);
        }
        self.bytes += bytes;
        self.queries.push_back(kept);
        gone
    }

    /// Take out the queries that are past their time.
    fn forget(&mut self) -> Vec<Kept> {
        let mut gone = Vec::new();
        while self
            .queries
            .front()
            .is_some_and(|kept| kept.at.elapsed() >= KEEP_ENDED)
        {
            gone.extend(self.pop());
        }
        gone
    }

    fn pop(&mut self) -> Option<Kept> {
        let oldest = self.queries.pop_front()?;
        self.bytes -= oldest.bytes;
        Some(oldest)
    }
}

pub struct Registration {
    registry: Arc<RunningQueries>,
    key: (String, String),
    /// The query, when it was asked for its progress. The registry holds it until its end
    /// and as long as it keeps ended queries, which a held body must not extend.
    watched: Option<Weak<Query>>,
    /// What aborts the transfer of a watched query's answer.
    abort: Option<StreamAbort>,
    /// The layer that writes a watched query's answer in another form, and so ends it.
    rewrite: Option<Arc<Mutex<Rewritten>>>,
    /// Whether the client still waits for something, so that a drop means that it went
    /// away.
    waiting: bool,
    disconnect: CancelOnDrop,
}

/// Cancels a query whose request is dropped while its handler waits. It is dropped before
/// the work that it waits for, so a producer that finds its reader gone finds the query
/// cancelled and its outcome settled.
struct Gone<'a>(Option<&'a Registration>);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        if let Some(registration) = self.0 {
            registration.gone();
        }
    }
}

tokio::task_local! {
    /// The rewrite of the response that the handler in this task makes.
    static REWRITE: Arc<Mutex<Rewritten>>;
}

/// The answer that a layer around the handler reads whole and writes in another form. The
/// response is then the layer's, so a watched query stays active after its own answer was
/// read and ends as the layer says. A drop without a word means that the client went away.
#[derive(Default)]
pub struct Rewrite(Arc<Mutex<Rewritten>>);

#[derive(Default)]
struct Rewritten {
    query: Option<Followed>,
    /// The cancellation of the query, which its registration left here when its answer was
    /// read. It stays unset, so that a caller can still cancel the rewrite.
    parked: Option<CancelOnDrop>,
    /// The layer has settled the end, or has left it to the registration.
    settled: bool,
}

struct Followed {
    registry: Arc<RunningQueries>,
    key: (String, String),
    query: Weak<Query>,
    cancel: Arc<AtomicBool>,
}

impl Rewrite {
    /// Run the handler whose query this follows.
    pub async fn run<T>(&self, handler: impl Future<Output = T>) -> T {
        REWRITE.scope(self.0.clone(), handler).await
    }

    /// The flag that cancels the followed query, and with it the rewrite.
    pub fn cancel(&self) -> Option<Arc<AtomicBool>> {
        Some(self.0.lock().query.as_ref()?.cancel.clone())
    }

    /// The answer goes to the client as the handler made it, so its body ends the query.
    pub fn release(&self) {
        let (query, parked) = self.settle();
        if parked.is_some()
            && let Some(query) = query
        {
            query.end(|_| ());
        }
    }

    /// The whole answer is written, or failed with the outcome `failure`. Call this before
    /// the body of a failed answer is dropped, which looks like a client that went away.
    pub fn answered(&self, failure: Option<Outcome>) {
        // the parked cancellation goes after the end, which reads its flag
        let (query, _parked) = self.settle();
        if let Some(query) = query {
            query.end(|progress| {
                if let Some(outcome) = failure {
                    progress.seal_failed(outcome);
                }
            });
        }
    }

    /// Take what is left to end. Only the first call returns the query.
    fn settle(&self) -> (Option<Followed>, Option<CancelOnDrop>) {
        let mut state = self.0.lock();
        state.settled = true;
        (state.query.take(), state.parked.take())
    }
}

impl Drop for Rewrite {
    fn drop(&mut self) {
        let (query, _parked) = self.settle();
        if let Some(query) = query {
            query.cancel.store(true, Ordering::Relaxed);
            query.end(|progress| progress.seal(true, true));
        }
    }
}

impl Rewritten {
    /// Follow the watched query of the request. A later one of the same request, which has
    /// no answer of its own, is not followed.
    fn follow(&mut self, query: Followed) -> bool {
        let free = !self.settled && self.query.is_none();
        if free {
            self.query = Some(query);
        }
        free
    }
}

impl Followed {
    /// End the query after `settle`, unless its body or the abort of its transfer did.
    fn end(self, settle: impl FnOnce(&Progress)) {
        let Some(query) = self.query.upgrade() else {
            return;
        };
        if let Some(watch) = &query.watch {
            settle(&watch.progress);
        }
        self.registry.end(&self.key, &query);
    }
}

impl Registration {
    pub fn id(&self) -> &str {
        &self.key.1
    }

    /// Show what the client says about its query beside the query.
    pub fn describe(&self, metadata: String) {
        if let Some(query) = self.registry.entries.lock().get(&self.key) {
            let _ = query.metadata.set(metadata);
        }
    }

    /// Wait for `work`, whose result the client waits for. When the request is dropped
    /// meanwhile, the query ends as cancelled.
    pub async fn waiting<T>(&mut self, work: impl Future<Output = T>) -> T {
        self.waiting = true;
        let result = {
            let mut work = std::pin::pin!(work);
            let mut gone = Gone(Some(&*self));
            let result = work.as_mut().await;
            gone.0 = None;
            result
        };
        self.waiting = false;
        result
    }

    /// The client now reads the answer, and went away if this drops before
    /// [`answered`](Self::answered).
    pub fn answering(&mut self) {
        self.waiting = true;
    }

    /// The client has the whole answer, or the failure that ends it. `failure` is the
    /// outcome of an answer that its transport gave up, which the query itself does not
    /// know.
    pub fn answered(&mut self, failure: Option<Outcome>) {
        self.waiting = false;
        if let Some(outcome) = failure {
            self.failed(outcome);
        }
    }

    /// End a watched query as soon as its transfer is aborted, with the outcome of the
    /// transfer's first failure. The connection of a client that stopped reading may
    /// neither poll nor drop the body, so the end cannot wait for this registration.
    pub fn end_on(&mut self, abort: &StreamAbort) {
        let Some(query) = self.watched.clone() else {
            return;
        };
        self.abort = Some(abort.clone());
        let (registry, key) = (self.registry.clone(), self.key.clone());
        abort.bind_registration(move |outcome| {
            // it is gone when it ended with its body before
            let Some(query) = query.upgrade() else { return };
            if let Some(watch) = &query.watch {
                watch.progress.seal_failed(outcome);
            }
            registry.end(&key, &query);
        });
    }

    fn progress(&self) -> Option<Arc<Progress>> {
        let query = self.watched.as_ref()?.upgrade()?;
        Some(query.watch.as_ref()?.progress.clone())
    }

    /// The transfer of the answer failed. Its producer can find itself cancelled at any
    /// moment from now on, so the outcome is final at once.
    fn failed(&self, outcome: Outcome) {
        if let Some(progress) = self.progress() {
            progress.seal_failed(outcome);
        }
    }

    /// Leave the end to the layer that rewrites the answer, if one still does.
    fn park(&mut self) -> bool {
        let Some(rewrite) = &self.rewrite else {
            return false;
        };
        let mut state = rewrite.lock();
        if state.settled {
            return false;
        }
        let unset = CancelOnDrop(Arc::default());
        state.parked = Some(std::mem::replace(&mut self.disconnect, unset));
        true
    }

    /// The client went away before it had the whole answer.
    fn gone(&self) {
        self.disconnect.0.store(true, Ordering::Relaxed);
        if let Some(progress) = self.progress() {
            progress.seal(true, true);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // The abort can be under way and not have told of its cause yet, which came before
        // this drop.
        if let Some(outcome) = self.abort.as_ref().and_then(StreamAbort::cause) {
            self.failed(outcome);
        }
        if self.waiting {
            self.gone();
        } else if self.park() {
            return;
        }
        match &self.watched {
            // the registry lets go of it only after its end
            Some(query) => {
                if let Some(query) = query.upgrade() {
                    self.registry.end(&self.key, &query);
                }
            }
            None => drop(self.registry.entries.lock().remove(&self.key)),
        }
    }
}

impl RunningQueries {
    /// Publish the end of the watched `query` and give back its memory. Only the first call
    /// does anything, as another query may have taken over the key by the next one.
    fn end(&self, key: &(String, String), query: &Arc<Query>) {
        let Some(watch) = &query.watch else { return };
        if watch.ending.swap(true, Ordering::Relaxed) {
            return;
        }
        // the figures and the outcome are final before a reader can see the end
        let _ = watch.last.set(Figures {
            memory_bytes: 0,
            ..query.figures()
        });
        watch
            .progress
            .seal(false, query.cancel.load(Ordering::Relaxed));
        // It is among the ended queries before it leaves the active ones, so a reader
        // that looks at the active ones first always finds it.
        let bytes = watch.progress.retained_bytes();
        let gone = self.ended.lock().keep(query.clone(), bytes);
        drop(gone);
        // the ended queries account for it now
        watch.progress.release();
        self.entries.lock().remove(key);
        watch.ended.send_replace(true);
    }

    /// Never replace a live cancellation handle when a client reuses a request id.
    /// The registration takes the limits of `opts` and gives the query the telemetry
    /// that the registry reads, so `opts` must hold the request's final limits.
    pub fn register(
        self: &Arc<Self>,
        p: &Principal,
        ds: &Dataset,
        id: String,
        disconnect: CancelOnDrop,
        opts: &mut QueryOptions,
    ) -> Registration {
        let telemetry = Arc::new(QueryTelemetry::new());
        opts.telemetry = Some(telemetry.clone());
        let access_id = p.access_id();
        // A server-issued discriminator lets an administrator select one of
        // several tokens of the same principal without exposing their scopes.
        let registration = crate::obs::new_request_id();
        let requested = if p.is_anonymous() {
            registration.clone()
        } else {
            id
        };
        let mut key = (access_id.clone(), requested);
        let branch = ds.branch_name();
        let watch = opts
            .progress
            .clone()
            .map(|progress| Watch::new(p, &on_branch(&ds.name, &branch), progress));
        let mut entries = self.entries.lock();
        while entries.contains_key(&key) {
            key.1 = crate::obs::new_request_id();
        }
        let query = Arc::new(Query {
            id: key.1.clone(),
            principal: p.id(),
            access_id,
            registration,
            dataset: ds.name.clone(),
            branch,
            started_at: chrono::Utc::now(),
            started: Instant::now(),
            cancel: disconnect.0.clone(),
            timeout: opts.timeout,
            memory_limit: opts.max_memory_bytes,
            metadata: OnceLock::new(),
            telemetry,
            watch,
        });
        let watched = query.watch.is_some().then(|| Arc::downgrade(&query));
        entries.insert(key.clone(), query);
        drop(entries);
        let rewrite = watched.as_ref().and_then(|query| {
            let rewrite = REWRITE.try_with(Arc::clone).ok()?;
            let followed = rewrite.lock().follow(Followed {
                registry: self.clone(),
                key: key.clone(),
                query: query.clone(),
                cancel: disconnect.0.clone(),
            });
            followed.then_some(rewrite)
        });
        Registration {
            registry: self.clone(),
            key,
            watched,
            abort: None,
            rewrite,
            waiting: false,
            disconnect,
        }
    }

    /// The active queries that `p` may see and cancel.
    pub fn visible(&self, p: &Principal) -> Vec<Arc<Query>> {
        // Recheck current access outside the registry lock. Anonymous callers
        // have no stable identity and cannot control each other's queries.
        let mut entries: Vec<_> = self
            .entries
            .lock()
            .values()
            .filter(|q| owns(p, q))
            .cloned()
            .collect();
        entries.retain(|q| may_read(p, q));
        entries
    }

    /// The queries with progress that ended a short time ago, the latest first, as far as
    /// `p` may read their progress (see [`may_read_progress`]).
    pub fn ended(&self, p: &Principal) -> Vec<Arc<Query>> {
        let (gone, mut entries) = {
            let mut ended = self.ended.lock();
            let gone = ended.forget();
            let entries: Vec<_> = ended
                .queries
                .iter()
                .rev()
                .filter(|kept| owns(p, &kept.query))
                .map(|kept| kept.query.clone())
                .collect();
            (gone, entries)
        };
        drop(gone);
        entries.retain(|q| may_read_progress(p, q));
        entries
    }
}

fn owns(p: &Principal, q: &Query) -> bool {
    p.has(ServerPerm::ServerAdmin) || (!p.is_anonymous() && q.access_id == p.access_id())
}

/// Whether `p` still may query the dataset, which a server administrator always may.
fn may_read(p: &Principal, q: &Query) -> bool {
    p.has(ServerPerm::ServerAdmin)
        || p.can_at(
            &on_branch(&q.dataset, &q.branch),
            Endpoint::Query,
            Level::Read,
        )
}

/// Whether `p` may read the plan and the counts of `q`, which tell of every quad that the
/// caller of `q` could read when it was sent. `p` reads every quad of the dataset, or its
/// view is the same one, decided under the same policy.
pub fn may_read_progress(p: &Principal, q: &Query) -> bool {
    let Some(watch) = &q.watch else {
        return false;
    };
    may_read(p, q)
        && match p.view(&on_branch(&q.dataset, &q.branch), Endpoint::Query) {
            None => true,
            Some(view) => {
                watch.epoch == p.access_epoch() && watch.view.as_ref() == Some(&view.view_key())
            }
        }
}

#[cfg(test)]
#[path = "running_tests.rs"]
mod tests;
