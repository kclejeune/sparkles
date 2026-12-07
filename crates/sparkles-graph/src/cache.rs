//! The cache of built projections (spec F14 §2.4).
//!
//! Building a projection reads the index ranges of its predicates once, which takes
//! seconds for tens of millions of edges. Calls on the same data and the same projection
//! share one build. The key names the data (generation, commit, the graphs the caller
//! sees) and the projection, so a call at a new commit builds a new projection and the
//! older one leaves the cache when it is the least recently used. The cache is bounded by
//! bytes, and a build larger than the bound is not kept.

use super::Graph;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static LIMIT: AtomicU64 = AtomicU64::new(256 << 20);

/// Set the most bytes of projections the cache keeps (`--algo-cache-mb`). Zero turns the
/// cache off.
pub fn set_limit(bytes: u64) {
    LIMIT.store(bytes, Ordering::Relaxed);
    let mut detached = Vec::new();
    {
        let mut c = CACHE.lock();
        c.shrink_into(bytes, &mut detached);
    }
    drop(detached);
}

struct Entry {
    value: Arc<dyn Any + Send + Sync>,
    bytes: u64,
    used: u64,
}

#[derive(Default)]
struct Cache {
    map: HashMap<String, Entry>,
    bytes: u64,
    tick: u64,
}

impl Cache {
    fn shrink_into(&mut self, limit: u64, detached: &mut Vec<Entry>) {
        while self.bytes > limit {
            let Some(k) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            detached.reserve(1);
            if let Some(e) = self.map.remove(&k) {
                self.bytes -= e.bytes;
                detached.push(e);
            }
        }
    }
}

static CACHE: std::sync::LazyLock<Mutex<Cache>> =
    std::sync::LazyLock::new(|| Mutex::new(Cache::default()));

/// The cached projection under `key`.
pub fn get(key: &str) -> Option<Arc<Graph>> {
    get_owner::<Graph>(key)
}

#[doc(hidden)]
pub fn get_owner<T: Send + Sync + 'static>(key: &str) -> Option<Arc<T>> {
    let mut c = CACHE.lock();
    let cache = &mut *c;
    let entry = cache.map.get_mut(key)?;
    if !entry.value.as_ref().is::<T>() {
        return None;
    }
    let value = Arc::downcast::<T>(entry.value.clone()).ok()?;
    cache.tick = cache.tick.wrapping_add(1);
    entry.used = cache.tick;
    Some(value)
}

/// Keep `graph` under `key`, evicting the least recently used projections to make room.
pub fn put(key: String, graph: Arc<Graph>) {
    // Fixed future retention, whether or not incoming rows are already initialized.
    let Ok(bytes) = graph.cache_bytes() else {
        return;
    };
    let _ = put_entry(key, bytes, graph);
}

/// Keep `owner` under `key` as [`put`] does, and say whether the cache admitted it. A
/// value the cache does not admit, because it is off or the value is larger than the
/// bound, is dropped.
#[doc(hidden)]
pub fn put_owner<T: Send + Sync + 'static>(key: String, bytes: u64, owner: Arc<T>) -> bool {
    put_entry(key, bytes, owner)
}

fn put_entry(key: String, bytes: u64, value: Arc<dyn Any + Send + Sync>) -> bool {
    let limit = LIMIT.load(Ordering::Relaxed);
    if bytes > limit {
        return false;
    }
    let mut detached = Vec::new();
    {
        let mut c = CACHE.lock();
        let limit = LIMIT.load(Ordering::Relaxed);
        if bytes > limit {
            return false;
        }
        if c.map.contains_key(&key) {
            detached.reserve(1);
            if let Some(old) = c.map.remove(&key) {
                c.bytes -= old.bytes;
                detached.push(old);
            }
        }
        c.shrink_into(limit - bytes, &mut detached);
        c.tick = c.tick.wrapping_add(1);
        let tick = c.tick;
        c.map.insert(
            key,
            Entry {
                value,
                bytes,
                used: tick,
            },
        );
        c.bytes += bytes;
    }
    drop(detached);
    true
}

/// The bytes and the number of projections the cache holds.
pub fn stats() -> (u64, usize) {
    let c = CACHE.lock();
    (c.bytes, c.map.len())
}

/// Drop every cached projection.
pub fn clear() {
    let mut entries = HashMap::new();
    {
        let mut c = CACHE.lock();
        c.bytes = 0;
        std::mem::swap(&mut c.map, &mut entries);
    }
    drop(entries);
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::super::{Aggregate, Control, Par, RawEdges};
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct CacheReset;
    impl Drop for CacheReset {
        fn drop(&mut self) {
            set_limit(256 << 20);
            clear();
        }
    }

    #[test]
    fn evicts_the_least_recently_used() {
        let _lock = TEST_LOCK.lock();
        let _reset = CacheReset;
        clear();
        let g = Arc::new(digraph(100, &[(0, 1)]));
        let one = g.bytes() + g.out.bytes();
        set_limit(one * 2 + 1);
        put("a".into(), g.clone());
        put("b".into(), g.clone());
        assert!(get("a").is_some());
        put("c".into(), g);
        assert!(get("a").is_some());
        assert!(get("b").is_none(), "b was the least recently used");

        clear();
        let g = Arc::new(
            Graph::build(
                RawEdges {
                    nodes: vec![0, 1, 2],
                    src: vec![0, 0, 0],
                    dst: vec![1, 1, 2],
                    ..Default::default()
                },
                Aggregate::Sum,
                &Par::single(),
                &Control::unlimited(),
            )
            .unwrap(),
        );
        // Three ids take 24 bytes; each CSR has four offsets and two weighted edges.
        assert_eq!(g.out.bytes(), 48);
        assert_eq!(g.bytes(), 72);
        set_limit(119);
        put("sum".into(), g.clone());
        assert!(get("sum").is_none());
        assert_eq!(stats(), (0, 0));
        set_limit(120);
        put("sum".into(), g);
        let hit = get("sum").unwrap();
        assert_eq!(hit.out.row(0), &[1, 2]);
        assert_eq!(hit.out.wrow(0), Some([2.0, 1.0].as_slice()));
        assert_eq!(
            hit.inn(&Control::unlimited()).unwrap().wrow(1),
            Some([2.0].as_slice())
        );
        assert_eq!(
            hit.inn(&Control::unlimited()).unwrap().wrow(2),
            Some([1.0].as_slice())
        );
        assert_eq!(hit.bytes(), 120);
        assert_eq!(stats(), (120, 1));
        let before = hit.cache_bytes().unwrap();
        clear();
        put("already-transposed".into(), hit.clone());
        assert!(get("already-transposed").is_some());
        assert_eq!(stats(), (before, 1));
        assert_eq!(before, 120);
    }

    #[test]
    fn drops_owners_outside_cache_lock() {
        let _lock = TEST_LOCK.lock();
        let _reset = CacheReset;
        clear();
        set_limit(1024);

        type DropLog = Arc<Mutex<Vec<(&'static str, (u64, usize))>>>;

        struct ReentrantDrop {
            label: &'static str,
            observed: DropLog,
        }

        impl Drop for ReentrantDrop {
            fn drop(&mut self) {
                let s = stats();
                self.observed.lock().push((self.label, s));
            }
        }

        let observed = Arc::new(Mutex::new(Vec::new()));
        let owner = |label| {
            Arc::new(ReentrantDrop {
                label,
                observed: observed.clone(),
            })
        };

        // 1. clear() must release owners after releasing the cache lock.
        put_owner("clear".into(), 100, owner("clear"));
        clear();

        // 2. Replacing an existing key must drop the previous owner outside the lock.
        put_owner("key".into(), 100, owner("replaced"));
        put_owner("key".into(), 200, owner("replacement"));

        // 3. LRU eviction during put_owner must drop evicted owners outside the lock.
        set_limit(250);
        put_owner("other".into(), 150, owner("evicted-by-put"));

        // 4. Shrinking via set_limit must drop evicted owners outside the lock.
        set_limit(50);

        // 5. Replacing an entry near u64::MAX must neither overflow nor drop under the lock.
        clear();
        set_limit(u64::MAX);
        put_owner("large".into(), u64::MAX - 1, owner("max-large"));
        put_owner("replace".into(), 1, owner("max-replaced"));
        assert_eq!(stats(), (u64::MAX, 2));
        put_owner("replace".into(), 2, owner("max-replacement"));
        assert_eq!(stats(), (2, 1));
        clear();

        assert_eq!(
            *observed.lock(),
            vec![
                ("clear", (0, 0)),
                ("replaced", (200, 1)),
                ("replacement", (150, 1)),
                ("evicted-by-put", (0, 0)),
                ("max-replaced", (2, 1)),
                ("max-large", (2, 1)),
                ("max-replacement", (0, 0)),
            ]
        );
    }
}
