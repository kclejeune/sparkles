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

// A weak reference per active closure. A cache replacement must never extend
// the lifetime of a snapshot, its budget or its rules.
type Providers = FxHashMap<SnapshotContentKey, (u64, Weak<dyn Supports>)>;
static PROVIDERS: LazyLock<parking_lot::Mutex<Providers>> = LazyLock::new(Default::default);

/// A publication owns its entry. Removing a displaced closure must not
/// unregister its successor, even if both publish at the very same commit.
pub struct Registration {
    key: SnapshotContentKey,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut providers = PROVIDERS.lock();
        if providers
            .get(&self.key)
            .is_some_and(|(id, _)| *id == self.id)
        {
            providers.remove(&self.key);
        }
    }
}

pub fn register(snapshot: &Snapshot, provider: &Arc<dyn Supports>) -> Option<Registration> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let key = GuardSnapshot::new(snapshot).content_key()?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    PROVIDERS.lock().insert(key, (id, Arc::downgrade(provider)));
    Some(Registration { key, id })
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
    Some(PROVIDERS.lock().get(&key).map_or(0, |(id, _)| *id))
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
        let (id, weak) = providers.get(&key)?;
        if Some(*id) != expected {
            return None;
        }
        weak.upgrade().map(|p| (key, p))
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
