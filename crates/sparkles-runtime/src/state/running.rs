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

#[derive(Default)]
pub struct RunningQueries {
    entries: Mutex<BTreeMap<(String, String), Arc<Query>>>,
    /// The ended queries with progress, the oldest first.
    ended: Mutex<VecDeque<(Instant, Arc<Query>)>>,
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
    /// What the operators report, when the request asked for it.
    pub progress: Option<Arc<Progress>>,
    ended: watch::Sender<bool>,
}

impl Query {
    /// Turns true when the query has ended and its response is written or abandoned.
    pub fn ended(&self) -> watch::Receiver<bool> {
        self.ended.subscribe()
    }
}

pub struct Registration {
    registry: Arc<RunningQueries>,
    key: (String, String),
    _disconnect: CancelOnDrop,
}

impl Registration {
    pub fn id(&self) -> &str {
        &self.key.1
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let Some(query) = self.registry.entries.lock().get(&self.key).cloned() else {
            return;
        };
        if let Some(progress) = &query.progress {
            progress.abandon(query.cancel.load(Ordering::Relaxed));
            // It is among the ended queries before it leaves the active ones, so a reader
            // that looks at the active ones first always finds it.
            let mut ended = self.registry.ended.lock();
            forget(&mut ended);
            if ended.len() == MAX_ENDED {
                ended.pop_front();
            }
            ended.push_back((Instant::now(), query.clone()));
        }
        self.registry.entries.lock().remove(&self.key);
        query.ended.send_replace(true);
    }
}

/// Drop the ended queries that are past their time.
fn forget(ended: &mut VecDeque<(Instant, Arc<Query>)>) {
    while ended
        .front()
        .is_some_and(|(at, _)| at.elapsed() >= KEEP_ENDED)
    {
        ended.pop_front();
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
        let mut entries = self.entries.lock();
        while entries.contains_key(&key) {
            key.1 = crate::obs::new_request_id();
        }
        entries.insert(
            key.clone(),
            Arc::new(Query {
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
                progress: opts.progress.clone(),
                ended: watch::Sender::new(false),
            }),
        );
        Registration {
            registry: self.clone(),
            key,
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
    /// `p` could see them while they ran.
    pub fn ended(&self, p: &Principal) -> Vec<Arc<Query>> {
        let mut entries: Vec<_> = {
            let mut ended = self.ended.lock();
            forget(&mut ended);
            ended
                .iter()
                .rev()
                .filter(|(_, q)| owns(p, q))
                .map(|(_, q)| q.clone())
                .collect()
        };
        entries.retain(|q| may_read(p, q));
        entries
    }
}

fn owns(p: &Principal, q: &Query) -> bool {
    p.has(ServerPerm::ServerAdmin) || (!p.is_anonymous() && q.access_id == p.access_id())
}

/// Whether `p` still may query the dataset, which a server administrator always may.
pub fn may_read(p: &Principal, q: &Query) -> bool {
    p.has(ServerPerm::ServerAdmin)
        || p.can_at(
            &on_branch(&q.dataset, &q.branch),
            Endpoint::Query,
            Level::Read,
        )
}
