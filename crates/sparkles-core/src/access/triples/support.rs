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
type Providers = FxHashMap<SnapshotContentKey, Weak<dyn Supports>>;
static PROVIDERS: LazyLock<parking_lot::Mutex<Providers>> = LazyLock::new(Default::default);

pub fn register(snapshot: &Snapshot, provider: &Arc<dyn Supports>) {
    if let Some(key) = GuardSnapshot::new(snapshot).content_key() {
        let weak = Arc::downgrade(provider);
        let mut providers = PROVIDERS.lock();
        providers.retain(|_, old| old.strong_count() != 0 && !old.ptr_eq(&weak));
        providers.insert(key, weak);
    }
}

pub(super) fn filter(
    access: &GraphAccess,
    snap: &Snapshot,
    prep: &Preparation,
    hidden: &mut Buffer<Key>,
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
    let provider = GuardSnapshot::new(snap)
        .content_key()
        .and_then(|key| PROVIDERS.lock().get(&key)?.upgrade().map(|p| (key, p)));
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
