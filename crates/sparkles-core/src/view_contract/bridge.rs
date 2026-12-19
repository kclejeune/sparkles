//! Internal bridge helpers exposing store/snapshot contract queries to `sparkles-incremental`
//! without changing `store/` or `store.rs`.

use crate::store::family::ManagedSlot;
use crate::store::{Snapshot, Store};
use std::sync::Arc;

/// Handle to a dataset family's live managed-graph registry slot for stale-event checks.
#[derive(Clone)]
pub struct LiveEvidenceGuard(Arc<ManagedSlot>);

impl LiveEvidenceGuard {
    pub fn from_store(store: &Store) -> Self {
        Self(store.family_managed())
    }

    pub fn matches(&self, managed_gen: u64, key: &Option<String>) -> bool {
        let version = self.0.load_version();
        let cfg = Snapshot::evidence_config_of_state(version.state.as_deref());
        let live_key = Snapshot::evidence_key_of_config(&cfg);
        version.generation == managed_gen
            && live_key.as_deref() != Some("unavailable")
            && live_key == *key
    }
}

pub fn snapshot_has_pinned_evidence(snap: &Snapshot) -> bool {
    snap.pinned_evidence.is_some()
}

pub fn snapshot_pin_evidence_none(snap: &mut Arc<Snapshot>) {
    Arc::make_mut(snap).pinned_evidence =
        Some(crate::access::triples::evidence::EvidenceConfig::None);
}

pub fn snapshot_evidence_projection_config(
    snap: &Snapshot,
) -> crate::access::triples::evidence::EvidenceConfig {
    snap.evidence_projection_config()
}

/// Prepare an independent read mask for a view or its containment proof.
/// Fixed and snapshot-bound guards with identical exemptions share a legacy
/// mask key, but may accept different earlier stored-fact support. Session
/// preparation neither reads nor populates that cache.
pub fn prepare_view_read(
    original: &crate::access::GraphAccess,
    snap: &Arc<Snapshot>,
    preparation: &crate::access::Preparation,
) -> crate::Result<crate::access::PreparedView> {
    crate::access::triples::controlled::Input::Session { original, snap }.prepare(preparation)
}

pub fn store_has_evidence_visibility_for_access(
    store: &Store,
    access: &crate::access::GraphAccess,
) -> bool {
    store.has_evidence_visibility_for_access(access)
}
