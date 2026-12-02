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
    let mut c = CACHE.lock();
    c.shrink(bytes);
}

struct Entry {
    graph: Arc<Graph>,
    owner: Option<Arc<dyn Any + Send + Sync>>,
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
    fn shrink(&mut self, limit: u64) {
        while self.bytes > limit {
            let Some(k) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(e) = self.map.remove(&k) {
                self.bytes -= e.bytes;
            }
        }
    }
}

static CACHE: std::sync::LazyLock<Mutex<Cache>> =
    std::sync::LazyLock::new(|| Mutex::new(Cache::default()));

/// The cached projection under `key`.
pub fn get(key: &str) -> Option<Arc<Graph>> {
    let mut c = CACHE.lock();
    c.tick += 1;
    let tick = c.tick;
    c.map.get_mut(key).map(|e| {
        e.used = tick;
        e.graph.clone()
    })
}

#[doc(hidden)]
pub fn get_owner<T: Send + Sync + 'static>(key: &str) -> Option<Arc<T>> {
    let mut c = CACHE.lock();
    c.tick += 1;
    let tick = c.tick;
    let entry = c.map.get_mut(key)?;
    entry.used = tick;
    entry
        .owner
        .as_ref()
        .and_then(|o| Arc::downcast::<T>(o.clone()).ok())
}

/// Keep `graph` under `key`, evicting the least recently used projections to make room.
pub fn put(key: String, graph: Arc<Graph>) {
    put_entry(key, graph, None);
}

#[doc(hidden)]
pub fn put_with_owner<T: Send + Sync + 'static>(key: String, graph: Arc<Graph>, owner: Arc<T>) {
    put_entry(key, graph, Some(owner));
}

fn put_entry(key: String, graph: Arc<Graph>, owner: Option<Arc<dyn Any + Send + Sync>>) {
    let limit = LIMIT.load(Ordering::Relaxed);
    // Fixed future retention, whether or not incoming rows are already initialized.
    let Ok(bytes) = graph.cache_bytes() else {
        return;
    };
    if bytes > limit {
        return;
    }
    let mut c = CACHE.lock();
    c.tick += 1;
    let tick = c.tick;
    if let Some(old) = c.map.insert(
        key,
        Entry {
            graph,
            owner,
            bytes,
            used: tick,
        },
    ) {
        c.bytes -= old.bytes;
    }
    c.bytes += bytes;
    c.shrink(limit);
}

/// The bytes and the number of projections the cache holds.
pub fn stats() -> (u64, usize) {
    let c = CACHE.lock();
    (c.bytes, c.map.len())
}

/// Drop every cached projection.
pub fn clear() {
    let mut c = CACHE.lock();
    c.map.clear();
    c.bytes = 0;
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::super::{Aggregate, Control, Par, RawEdges};
    use super::*;

    #[test]
    fn evicts_the_least_recently_used() {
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

        // The sole cache test also checks the retained Sum weights and the capacity
        // reserved for their later transpose, without another global-cache test.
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

        set_limit(256 << 20);
        clear();
    }
}
