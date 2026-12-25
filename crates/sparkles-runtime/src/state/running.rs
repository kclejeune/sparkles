//! Active HTTP queries. A registration lives exactly as long as the disconnect
//! guard, including when the cursor hands that guard to the response body.

use super::*;
use crate::auth::{Endpoint, Level, Principal, ServerPerm, on_branch};
use crate::obs::CancelOnDrop;
use sparkles::sparql::{QueryOptions, QueryTelemetry};
use std::time::Duration;

#[derive(Default)]
pub struct RunningQueries {
    entries: Mutex<BTreeMap<(String, String), Arc<Query>>>,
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
        self.registry.entries.lock().remove(&self.key);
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
            }),
        );
        Registration {
            registry: self.clone(),
            key,
            _disconnect: disconnect,
        }
    }

    pub fn visible(&self, p: &Principal) -> Vec<Arc<Query>> {
        let admin = p.has(ServerPerm::ServerAdmin);
        let access_id = p.access_id();
        let mut entries: Vec<_> = self
            .entries
            .lock()
            .values()
            .filter(|q| admin || (!p.is_anonymous() && q.access_id == access_id))
            .cloned()
            .collect();
        // Recheck current access outside the registry lock. Anonymous callers
        // have no stable identity and cannot control each other's queries.
        if !admin {
            entries.retain(|q| {
                p.can_at(
                    &on_branch(&q.dataset, &q.branch),
                    Endpoint::Query,
                    Level::Read,
                )
            });
        }
        entries
    }
}
