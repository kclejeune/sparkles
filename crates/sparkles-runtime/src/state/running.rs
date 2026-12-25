//! Active HTTP queries. A registration lives exactly as long as the disconnect
//! guard, including when the cursor hands that guard to the response body. A query that
//! was asked for its progress (U04) keeps answering with its end for [`KEEP_ENDED`].

use super::*;
use crate::auth::{Endpoint, Level, Principal, ServerPerm, on_branch};
use crate::obs::CancelOnDrop;
use sparkles::sparql::progress::Progress;
use sparkles::sparql::{QueryOptions, QueryTelemetry};
use std::collections::VecDeque;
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
    /// What the executor reports while the query runs. It holds no query text.
    pub telemetry: Arc<QueryTelemetry>,
    /// What a request that asked for its progress shares with its readers. Any other query
    /// allocates and does nothing for them.
    pub watch: Option<Watch>,
}

/// The progress of a query, and what its caller could read when it was sent.
pub struct Watch {
    pub progress: Arc<Progress>,
    ended: watch::Sender<bool>,
    epoch: Option<u64>,
    /// The key of the caller's view, `None` when it read every quad.
    view: Option<String>,
}

impl Watch {
    fn new(p: &Principal, target: &str, progress: Arc<Progress>) -> Self {
        Self {
            progress,
            ended: watch::Sender::new(false),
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
    /// The query, when it was asked for its progress.
    watched: Option<Arc<Query>>,
    _disconnect: CancelOnDrop,
}

impl Registration {
    pub fn id(&self) -> &str {
        &self.key.1
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let watched = self.watched.take();
        if let Some(query) = &watched
            && let Some(watch) = &query.watch
        {
            watch.progress.abandon(query.cancel.load(Ordering::Relaxed));
            // It is among the ended queries before it leaves the active ones, so a reader
            // that looks at the active ones first always finds it.
            let bytes = watch.progress.retained_bytes();
            let gone = self.registry.ended.lock().keep(query.clone(), bytes);
            drop(gone);
        }
        self.registry.entries.lock().remove(&self.key);
        if let Some(watch) = watched.as_ref().and_then(|query| query.watch.as_ref()) {
            watch.ended.send_replace(true);
        }
    }
}

impl RunningQueries {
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
            telemetry,
            watch,
        });
        let watched = query.watch.is_some().then(|| query.clone());
        entries.insert(key.clone(), query);
        Registration {
            registry: self.clone(),
            key,
            watched,
            _disconnect: disconnect,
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
mod tests {
    use super::*;

    fn query(id: &str) -> Arc<Query> {
        Arc::new(Query {
            id: id.into(),
            principal: "user:bob".into(),
            registration: id.into(),
            access_id: "bob".into(),
            dataset: "wiki".into(),
            branch: "main".into(),
            started_at: chrono::Utc::now(),
            started: Instant::now(),
            cancel: Default::default(),
            timeout: None,
            memory_limit: None,
            telemetry: Default::default(),
            watch: None,
        })
    }

    fn ids(ended: &Ended) -> Vec<&str> {
        ended.queries.iter().map(|k| k.query.id.as_str()).collect()
    }

    #[test]
    fn ended_queries_are_bounded_by_their_bytes() {
        let mut ended = Ended::default();
        let part = MAX_ENDED_BYTES / 4;
        for id in ["a", "b", "c", "d"] {
            assert!(ended.keep(query(id), part).is_empty());
        }
        assert_eq!(ended.bytes, MAX_ENDED_BYTES);
        // the oldest go until the new one fits
        let gone = ended.keep(query("e"), part + 1);
        assert_eq!(gone.len(), 2);
        assert_eq!(ids(&ended), ["c", "d", "e"]);
        assert_eq!(ended.bytes, 3 * part + 1);
        // one over the whole bound is not kept, and the others stay
        assert_eq!(ended.keep(query("f"), MAX_ENDED_BYTES + 1).len(), 1);
        assert_eq!(ids(&ended), ["c", "d", "e"]);
        // one that takes it all leaves nothing else
        assert_eq!(ended.keep(query("g"), MAX_ENDED_BYTES).len(), 3);
        assert_eq!(ids(&ended), ["g"]);
        assert_eq!(ended.bytes, MAX_ENDED_BYTES);
    }

    #[test]
    fn ended_queries_are_bounded_by_their_number_and_age() {
        let mut ended = Ended::default();
        for n in 0..MAX_ENDED + 3 {
            ended.keep(query(&n.to_string()), 10);
        }
        assert_eq!(ended.queries.len(), MAX_ENDED);
        assert_eq!(ended.bytes, 10 * MAX_ENDED as u64);
        assert_eq!(ended.queries[0].query.id, "3");
        if let Some(past) = Instant::now().checked_sub(KEEP_ENDED) {
            ended.queries[0].at = past;
            assert_eq!(ended.forget().len(), 1);
            assert_eq!(ended.bytes, 10 * (MAX_ENDED as u64 - 1));
        }
    }
}
