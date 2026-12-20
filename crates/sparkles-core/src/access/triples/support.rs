//! Read support for materialized inferences. Only a committed snapshot with
//! its own retained proofs may show facts. An absent provider denies all.
use super::*;
use crate::access::{GuardSnapshot, Preparation, SnapshotContentKey, preparation::Buffer};
use std::sync::{LazyLock, Weak};

pub type Visit<'a> = dyn FnMut(&mut dyn FnMut([u64; 3]) -> Result<bool>) -> Result<()> + 'a;

/// A retained closure supplies one predicate for the duration of a mask build.
/// Its inputs are the already masked asserted quads, in SPO order.
pub trait Supports: Send + Sync {
    fn with_proofs(
        &self,
        key: SnapshotContentKey,
        access: &GraphAccess,
        hidden: &[Key],
        preparation: &Preparation,
        visit: &mut Visit<'_>,
    ) -> Result<()>;

    /// C25 additionally restricts asserted leaves to authenticated review outputs.
    /// Providers that cannot enforce that restriction fail closed.
    fn with_reviewed_proofs(
        &self,
        _key: SnapshotContentKey,
        _access: &GraphAccess,
        _hidden: &[Key],
        _outputs: &[Id],
        _preparation: &Preparation,
        visit: &mut Visit<'_>,
    ) -> Result<()> {
        visit(&mut |_| Ok(false))
    }
}

// One current rule program per store, even when two programs publish
// exactly the same RDF. The results UID belongs to the store's own view.
struct Publication {
    key: SnapshotContentKey,
    id: u64,
    provider: Option<Weak<dyn Supports>>,
}

type Providers = FxHashMap<u64, Publication>;
static PROVIDERS: LazyLock<parking_lot::Mutex<Providers>> = LazyLock::new(Default::default);

/// Owns the right to serve proofs for one successful materialization.
/// An older cache cannot regain that right by restoring a detached closure.
pub struct Registration {
    store: u64,
    id: u64,
}

impl Registration {
    pub fn set_provider(&self, provider: Option<&Arc<dyn Supports>>) {
        if let Some(current) = PROVIDERS.lock().get_mut(&self.store)
            && current.id == self.id
        {
            current.provider = provider.map(Arc::downgrade);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut providers = PROVIDERS.lock();
        if providers.get(&self.store).is_some_and(|p| p.id == self.id) {
            providers.remove(&self.store);
        }
    }
}

/// A materialization's place in writer order, independent of the RDF commit.
/// Dropping a reservation on commit failure leaves the previous proofs intact.
pub struct Reservation<'s> {
    store: &'s crate::store::Store,
    id: u64,
}

pub enum PublicationResult {
    /// A later writer has already published, possibly without a cache.
    Superseded,
    /// A snapshot without a content key cannot serve proofs.
    Current(Option<Registration>),
}

impl<'s> Reservation<'s> {
    pub(crate) fn new(store: &'s crate::store::Store) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            store,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Retire the previous proofs before attempting to keep the new closure.
    pub fn publish(self, snapshot: &Snapshot) -> PublicationResult {
        let store = self.store.result_cache().uid();
        let id = self.id;
        let mut providers = PROVIDERS.lock();
        // The registry lock serializes the comparison and replacement. Keep the
        // latest order on the store so even dropping an uncached registration
        // cannot make an earlier writer current again.
        if id <= self.store.proof_publication.load(Ordering::Relaxed) {
            return PublicationResult::Superseded;
        }
        self.store.proof_publication.store(id, Ordering::Relaxed);
        let Some(key) = GuardSnapshot::new(snapshot)
            .content_key()
            .filter(|k| k.results_uid == store)
        else {
            providers.remove(&store);
            return PublicationResult::Current(None);
        };
        providers.insert(
            store,
            Publication {
                key,
                id,
                provider: None,
            },
        );
        PublicationResult::Current(Some(Registration { store, id }))
    }
}

/// A mask keeps the results identity of its source. Look up that identity
/// only to validate re-entry, never to run a proof against a masked snapshot.
pub(super) fn generation(access: &GraphAccess, snap: &Snapshot) -> Option<u64> {
    if !access.read.requires_support() {
        return None;
    }
    let key = SnapshotContentKey {
        results_uid: snap.results.uid(),
        generation_uid: snap.generation.uid,
        commit: snap.commit,
    };
    Some(
        PROVIDERS
            .lock()
            .get(&key.results_uid)
            .filter(|p| p.key == key && p.provider.is_some())
            .map_or(0, |p| p.id),
    )
}

pub(super) fn validate(access: &GraphAccess, snap: &Snapshot, expected: Option<u64>) -> Result<()> {
    if expected != generation(access, snap) {
        return Err(Error::Unsupported(
            "inference support changed during mask preparation".into(),
        ));
    }
    Ok(())
}

pub(super) fn filter(
    access: &GraphAccess,
    snap: &Snapshot,
    prep: &Preparation,
    hidden: &mut Buffer<Key>,
    expected: Option<u64>,
    reviewed: Option<&[Id]>,
) -> Result<()> {
    if !access.read.requires_support() || !access.read.allows_named_iri(INFERRED_GRAPH) {
        return Ok(());
    }
    let Some(graph) = prep.lookup_iri(snap, INFERRED_GRAPH)? else {
        return Ok(());
    };
    let limits = access
        .triples
        .as_ref()
        .map_or_else(Limits::default, |r| r.limits);
    let mut denied = Buffer::new(prep)?;
    let mut scan = |supported: &mut dyn FnMut([u64; 3]) -> Result<bool>| {
        prep.scan(snap, Perm::Gspo, &[graph.0], |q| {
            let key = q.map(|id| id.0);
            if hidden.binary_search(&key).is_err() && !supported([key[0], key[1], key[2]])? {
                if hidden.len().saturating_add(denied.len()) as u64 >= limits.max_hidden {
                    return Err(too_many(&limits, limits.max_hidden.saturating_add(1)));
                }
                denied.push(key)?;
            }
            Ok(true)
        })
    };
    // Bind the scan to the same publication as the mask key. In
    // particular, a provider installed and removed while a no-provider
    // mask is being built must never add visible facts to that mask.
    let provider = GuardSnapshot::new(snap).content_key().and_then(|key| {
        let providers = PROVIDERS.lock();
        let current = providers.get(&key.results_uid)?;
        if current.key != key || Some(current.id) != expected {
            return None;
        }
        current.provider.as_ref()?.upgrade().map(|p| (key, p))
    });
    if let Some((key, provider)) = provider {
        if let Some(outputs) = reviewed {
            debug_assert!(!outputs.is_empty());
            provider.with_reviewed_proofs(key, access, hidden, outputs, prep, &mut scan)?;
        } else {
            provider.with_proofs(key, access, hidden, prep, &mut scan)?;
        }
    } else if reviewed.is_some() {
        // Preparation already excluded the graph for a missing provider.
        // The registration changed while building this view.
        return Err(Error::Unsupported(
            "inference support changed during mask preparation".into(),
        ));
    } else {
        scan(&mut |_| Ok(false))?;
    }
    if !denied.is_empty() {
        for &k in denied.iter() {
            hidden.push(k)?;
        }
        crate::access::preparation::sort_keys(hidden, prep)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Graphs;
    use crate::store::{Store, StoreOptions};

    struct Proofs;

    impl Supports for Proofs {
        fn with_proofs(
            &self,
            _: SnapshotContentKey,
            _: &GraphAccess,
            _: &[Key],
            _: &Preparation,
            _: &mut Visit<'_>,
        ) -> Result<()> {
            unreachable!("publication checks never read proofs")
        }
    }

    fn publish(store: &Store) -> Registration {
        let txn = store.write();
        let order = txn.reserve_proof_publication();
        let (_, snapshot) = txn.commit_with_snapshot().unwrap();
        let PublicationResult::Current(Some(registration)) = order.publish(&snapshot) else {
            panic!("expected the current publication");
        };
        registration
    }

    #[test]
    fn delayed_publication_cannot_replace_or_clear_newer_proofs() {
        let store = Store::in_memory(StoreOptions::default());
        let txn = store.write();
        let older = txn.reserve_proof_publication();
        let (_, snapshot) = txn.commit_with_snapshot().unwrap();
        let current = publish(&store);
        let provider: Arc<dyn Supports> = Arc::new(Proofs);
        current.set_provider(Some(&provider));
        assert!(matches!(
            older.publish(&snapshot),
            PublicationResult::Superseded
        ));
        let access = GraphAccess::graphs(Graphs::All.supported(), Graphs::none());
        assert_eq!(generation(&access, &snapshot), Some(current.id));
    }

    #[test]
    fn uncached_publication_retires_only_its_store_and_cannot_be_undone_by_restore() {
        let a = Store::in_memory(StoreOptions::default());
        let b = Store::in_memory(StoreOptions::default());
        let access = GraphAccess::graphs(Graphs::All.supported(), Graphs::none());
        let provider: Arc<dyn Supports> = Arc::new(Proofs);
        let old = publish(&a);
        let other = publish(&b);
        old.set_provider(Some(&provider));
        other.set_provider(Some(&provider));
        assert_eq!(generation(&access, &a.snapshot()), Some(old.id));

        drop(publish(&a));
        old.set_provider(Some(&provider));
        assert_eq!(generation(&access, &a.snapshot()), Some(0));
        assert_eq!(generation(&access, &b.snapshot()), Some(other.id));

        let current = publish(&a);
        current.set_provider(Some(&provider));
        old.set_provider(None);
        drop(old);
        assert_eq!(generation(&access, &a.snapshot()), Some(current.id));
    }
}
