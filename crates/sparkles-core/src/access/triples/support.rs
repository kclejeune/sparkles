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

/// Retire the previous proofs before attempting to keep the new closure.
/// Without a replacement, the store stays closed to supported inference reads.
pub fn publish(snapshot: &Snapshot) -> Option<Registration> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let store = snapshot.results.uid();
    let mut providers = PROVIDERS.lock();
    let Some(key) = GuardSnapshot::new(snapshot).content_key() else {
        providers.remove(&store);
        return None;
    };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    providers.insert(
        store,
        Publication {
            key,
            id,
            provider: None,
        },
    );
    Some(Registration { store, id })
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
        provider.with_proofs(key, access, hidden, prep, &mut scan)?;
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

    #[test]
    fn uncached_publication_retires_only_its_store_and_cannot_be_undone_by_restore() {
        let a = Store::in_memory(StoreOptions::default()).snapshot();
        let b = Store::in_memory(StoreOptions::default()).snapshot();
        let access = GraphAccess::graphs(Graphs::All.supported(), Graphs::none());
        let provider: Arc<dyn Supports> = Arc::new(Proofs);
        let old = publish(&a).unwrap();
        let other = publish(&b).unwrap();
        old.set_provider(Some(&provider));
        other.set_provider(Some(&provider));
        assert_eq!(generation(&access, &a), Some(old.id));

        drop(publish(&a));
        old.set_provider(Some(&provider));
        assert_eq!(generation(&access, &a), Some(0));
        assert_eq!(generation(&access, &b), Some(other.id));

        let current = publish(&a).unwrap();
        current.set_provider(Some(&provider));
        old.set_provider(None);
        drop(old);
        assert_eq!(generation(&access, &a), Some(current.id));
    }
}
