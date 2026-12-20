//! Active HTTP queries. A registration lives exactly as long as the disconnect
//! guard, including when the cursor hands that guard to the response body.

use super::*;
use crate::auth::{Endpoint, Level, Principal, ServerPerm, on_branch};
use crate::obs::CancelOnDrop;

#[derive(Default)]
pub struct RunningQueries {
    entries: Mutex<BTreeMap<(String, String), Arc<Query>>>,
}

pub struct Query {
    pub id: String,
    pub principal: String,
    access_id: String,
    pub dataset: String,
    pub branch: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub started: Instant,
    pub cancel: Arc<AtomicBool>,
}

pub struct Registration {
    registry: Arc<RunningQueries>,
    key: (String, String),
    _disconnect: CancelOnDrop,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry.entries.lock().remove(&self.key);
    }
}

impl RunningQueries {
    /// Never replace a live cancellation handle when a client reuses a request id.
    pub fn register(
        self: &Arc<Self>,
        p: &Principal,
        ds: &Dataset,
        id: String,
        disconnect: CancelOnDrop,
    ) -> Option<Registration> {
        let principal = p.id();
        let key = (principal.clone(), id.clone());
        let query = Arc::new(Query {
            id,
            principal,
            access_id: p.access_id(),
            dataset: ds.name.clone(),
            branch: ds.branch_name(),
            started_at: chrono::Utc::now(),
            started: Instant::now(),
            cancel: disconnect.0.clone(),
        });
        let mut entries = self.entries.lock();
        let std::collections::btree_map::Entry::Vacant(slot) = entries.entry(key.clone()) else {
            return None;
        };
        slot.insert(query);
        Some(Registration {
            registry: self.clone(),
            key,
            _disconnect: disconnect,
        })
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
