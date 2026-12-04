//! Per-generation, memory-bounded LRU result cache for repeated vector searches.
//!
//! Each `GenerationVectors` owns one [`VectorResultCache`], so switching to a new
//! generation automatically drops and invalidates every cached result from the old
//! generation. Within a generation, keys incorporate `(generation_uid, snapshot_version,
//! commit, pred, index_build_id, index_config_hash, live_nodes, query_bits, metric, k,
//! mode, dedup, distinct_subject, filter_signature)` so delta commits, index rebuilds,
//! catch-up progress, and graph/subject filter differences never serve stale hits.

use super::Metric;
use super::search::{Hit, SearchInfo};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};

/// Default per-generation vector result cache memory limit (32 MiB).
pub const DEFAULT_CACHE_BYTES: u64 = 32 << 20;

/// Maximum distinct graphs in scope for a cached query (larger graph sets skip caching
/// so computing the graph-filter signature never outweighs the search itself).
pub(crate) const MAX_CACHED_GRAPHS: usize = 256;

/// Maximum candidate subject IDs stored in a cached query key.
pub(crate) const MAX_CACHED_SUBJECTS: usize = 2048;

/// Maximum delta rows (inserts + deletes) for a predicate when computing a cached query's
/// exact graph-filter signature.
pub(crate) const MAX_CACHED_DELTA_ROWS: usize = 2048;

/// FNV-1a 64-bit hash of a `u32` slice (used for query vector `f32::to_bits()`).
#[inline]
pub fn hash_u32_slice(xs: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in xs {
        for b in x.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// FNV-1a 64-bit hash of a `u64` slice.
#[inline]
fn hash_u64_slice(xs: &[u64]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in xs {
        for b in x.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Exact fingerprint of a search's active-graph filter and optional candidate-subject
/// filter on a given snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterSignature {
    /// Sorted list of graph IDs present in the snapshot for this predicate that the
    /// search's graph filter accepted.
    pub accepted_graphs: Vec<u64>,
    /// Optional sorted list of candidate subject IDs (`candidates:join`).
    pub subjects: Option<Vec<u64>>,
    /// Precomputed hash over `accepted_graphs` and `subjects` for O(1) map hashing.
    pub hash: u64,
}

impl FilterSignature {
    pub fn new(accepted_graphs: Vec<u64>, subjects: Option<Vec<u64>>) -> Self {
        let mut h = hash_u64_slice(&accepted_graphs);
        h ^= 0x9e37_79b9_7f4a_7c15;
        if let Some(ref s) = subjects {
            h = h.wrapping_mul(0x0100_0000_01b3) ^ 1;
            h ^= hash_u64_slice(s);
        }
        FilterSignature {
            accepted_graphs,
            subjects,
            hash: h,
        }
    }

    fn heap_bytes(&self) -> u64 {
        let g = (self.accepted_graphs.capacity() as u64).saturating_mul(size_of::<u64>() as u64);
        let s = self
            .subjects
            .as_ref()
            .map_or(0, |v| (v.capacity() as u64).saturating_mul(size_of::<u64>() as u64));
        g.saturating_add(s)
    }
}

impl Hash for FilterSignature {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

/// Complete cache key for a vector search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorCacheKey {
    pub generation_uid: u64,
    pub snapshot_version: u64,
    pub commit: u64,
    pub pred: u64,
    pub index_build_id: u64,
    pub index_config_hash: u64,
    pub live_nodes: usize,
    pub query_hash: u64,
    pub query_bits: Vec<u32>,
    pub metric: Metric,
    pub k: usize,
    pub exact: bool,
    pub ef: Option<usize>,
    pub dedup: bool,
    pub distinct_subject: bool,
    pub filter: FilterSignature,
}

impl VectorCacheKey {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        generation_uid: u64,
        snapshot_version: u64,
        commit: u64,
        pred: u64,
        index_build_id: u64,
        index_config_hash: u64,
        live_nodes: usize,
        query: &[f32],
        metric: Metric,
        k: usize,
        exact: bool,
        ef: Option<usize>,
        dedup: bool,
        distinct_subject: bool,
        filter: FilterSignature,
    ) -> Self {
        let query_bits: Vec<u32> = query.iter().map(|x| x.to_bits()).collect();
        let query_hash = hash_u32_slice(&query_bits);
        VectorCacheKey {
            generation_uid,
            snapshot_version,
            commit,
            pred,
            index_build_id,
            index_config_hash,
            live_nodes,
            query_hash,
            query_bits,
            metric,
            k,
            exact,
            ef,
            dedup,
            distinct_subject,
            filter,
        }
    }

    fn heap_bytes(&self) -> u64 {
        let q = (self.query_bits.capacity() as u64).saturating_mul(size_of::<u32>() as u64);
        q.saturating_add(self.filter.heap_bytes())
    }
}

impl Hash for VectorCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.generation_uid.hash(state);
        self.snapshot_version.hash(state);
        self.commit.hash(state);
        self.pred.hash(state);
        self.index_build_id.hash(state);
        self.index_config_hash.hash(state);
        self.live_nodes.hash(state);
        self.query_hash.hash(state);
        self.query_bits.len().hash(state);
        self.metric.hash(state);
        self.k.hash(state);
        self.exact.hash(state);
        self.ef.hash(state);
        self.dedup.hash(state);
        self.distinct_subject.hash(state);
        self.filter.hash(state);
    }
}

/// Cached output of a vector search.
#[derive(Clone, Debug)]
pub struct CachedResult {
    pub hits: Vec<Hit>,
    pub info: SearchInfo,
}

impl CachedResult {
    fn heap_bytes(&self) -> u64 {
        let h = (self.hits.capacity() as u64).saturating_mul(size_of::<Hit>() as u64);
        let idx = self.info.index.as_ref().map_or(0, |s| s.capacity() as u64);
        h.saturating_add(idx)
    }
}

/// Counters and byte usage of a [`VectorResultCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub entries: usize,
    pub used_bytes: u64,
    pub max_bytes: u64,
}

struct Node {
    key: VectorCacheKey,
    value: CachedResult,
    bytes: u64,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Fixed overhead per cached entry (slab slot + map bucket estimate).
const ENTRY_OVERHEAD_BYTES: u64 = (size_of::<Option<Node>>() + size_of::<VectorCacheKey>() + 32) as u64;

fn entry_bytes(key: &VectorCacheKey, value: &CachedResult) -> u64 {
    ENTRY_OVERHEAD_BYTES
        .saturating_add(key.heap_bytes())
        .saturating_add(value.heap_bytes())
}

struct Inner {
    map: FxHashMap<VectorCacheKey, usize>,
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    /// Most-recently-used slot.
    head: Option<usize>,
    /// Least-recently-used slot.
    tail: Option<usize>,
    used_bytes: u64,
    max_bytes: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Inner {
    fn new(max_bytes: u64) -> Self {
        Inner {
            map: FxHashMap::default(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            used_bytes: 0,
            max_bytes,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = {
            let n = self.nodes[idx].as_ref().expect("live node");
            (n.prev, n.next)
        };
        if let Some(p) = prev {
            self.nodes[p].as_mut().expect("prev node").next = next;
        } else {
            self.head = next;
        }
        if let Some(nx) = next {
            self.nodes[nx].as_mut().expect("next node").prev = prev;
        } else {
            self.tail = prev;
        }
        let n = self.nodes[idx].as_mut().expect("live node");
        n.prev = None;
        n.next = None;
    }

    fn push_front(&mut self, idx: usize) {
        let old_head = self.head;
        {
            let n = self.nodes[idx].as_mut().expect("live node");
            n.prev = None;
            n.next = old_head;
        }
        if let Some(h) = old_head {
            self.nodes[h].as_mut().expect("head node").prev = Some(idx);
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn remove_slot(&mut self, idx: usize) -> Option<Node> {
        self.detach(idx);
        let node = self.nodes[idx].take()?;
        self.map.remove(&node.key);
        self.used_bytes = self.used_bytes.saturating_sub(node.bytes);
        self.free.push(idx);
        Some(node)
    }

    fn evict_lru_to(&mut self, target_bytes: u64) {
        while self.used_bytes > target_bytes {
            let Some(tail) = self.tail else {
                break;
            };
            if self.remove_slot(tail).is_some() {
                self.evictions += 1;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = None;
        self.tail = None;
        self.used_bytes = 0;
    }
}

/// Thread-safe, memory-bounded LRU cache for vector search results.
pub struct VectorResultCache {
    inner: Mutex<Inner>,
}

impl Default for VectorResultCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_BYTES)
    }
}

impl VectorResultCache {
    pub fn new(max_bytes: u64) -> Self {
        VectorResultCache {
            inner: Mutex::new(Inner::new(max_bytes)),
        }
    }

    /// Look up `key`, promoting it to MRU on a hit and updating hit/miss stats.
    pub fn get(&self, key: &VectorCacheKey) -> Option<CachedResult> {
        let mut inner = self.inner.lock();
        if inner.max_bytes == 0 {
            inner.misses += 1;
            return None;
        }
        if let Some(&idx) = inner.map.get(key) {
            inner.detach(idx);
            inner.push_front(idx);
            inner.hits += 1;
            return inner.nodes[idx].as_ref().map(|n| n.value.clone());
        }
        inner.misses += 1;
        None
    }

    /// Insert `(key, value)` while enforcing `min(self.max_bytes, effective_budget)`.
    /// Entries larger than the effective limit are not inserted.
    pub fn insert_with_limit(
        &self,
        key: VectorCacheKey,
        value: CachedResult,
        effective_budget: u64,
    ) -> bool {
        let mut inner = self.inner.lock();
        let limit = inner.max_bytes.min(effective_budget);
        if limit == 0 {
            inner.evict_lru_to(0);
            return false;
        }
        let bytes = entry_bytes(&key, &value);
        if bytes > limit {
            if inner.used_bytes > limit {
                inner.evict_lru_to(limit);
            }
            return false;
        }
        if let Some(&idx) = inner.map.get(&key) {
            inner.detach(idx);
            let old_bytes = inner.nodes[idx].as_ref().expect("live node").bytes;
            inner.used_bytes = inner
                .used_bytes
                .saturating_sub(old_bytes)
                .saturating_add(bytes);
            if let Some(n) = inner.nodes[idx].as_mut() {
                n.value = value;
                n.bytes = bytes;
            }
            inner.push_front(idx);
            if inner.used_bytes > limit {
                inner.evict_lru_to(limit);
            }
            return true;
        }
        inner.evict_lru_to(limit.saturating_sub(bytes));
        let idx = if let Some(slot) = inner.free.pop() {
            inner.nodes[slot] = Some(Node {
                key: key.clone(),
                value,
                bytes,
                prev: None,
                next: None,
            });
            slot
        } else {
            let slot = inner.nodes.len();
            inner.nodes.push(Some(Node {
                key: key.clone(),
                value,
                bytes,
                prev: None,
                next: None,
            }));
            slot
        };
        inner.map.insert(key, idx);
        inner.used_bytes = inner.used_bytes.saturating_add(bytes);
        inner.push_front(idx);
        true
    }

    /// Insert `(key, value)` bounded by this cache's `max_bytes`.
    pub fn insert(&self, key: VectorCacheKey, value: CachedResult) -> bool {
        self.insert_with_limit(key, value, u64::MAX)
    }

    /// Set the cache's maximum byte budget, immediately evicting LRU entries if needed.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        let mut inner = self.inner.lock();
        inner.max_bytes = max_bytes;
        if inner.used_bytes > max_bytes {
            inner.evict_lru_to(max_bytes);
        }
    }

    /// Remove every entry for predicate `pred`.
    pub fn invalidate_pred(&self, pred: u64) {
        let mut inner = self.inner.lock();
        let slots: Vec<usize> = inner
            .map
            .iter()
            .filter(|(k, _)| k.pred == pred)
            .map(|(_, &idx)| idx)
            .collect();
        for idx in slots {
            inner.remove_slot(idx);
        }
    }

    /// Clear all cached entries (preserving cumulative hit/miss/eviction counters).
    pub fn clear(&self) {
        self.inner.lock().clear();
    }

    /// Current bytes held by cached entries.
    pub fn used_bytes(&self) -> u64 {
        self.inner.lock().used_bytes
    }

    /// Snapshot of cache counters and byte usage.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
            entries: inner.map.len(),
            used_bytes: inner.used_bytes,
            max_bytes: inner.max_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_key(gen_uid: u64, pred: u64, q0: f32, k: usize, graphs: Vec<u64>) -> VectorCacheKey {
        VectorCacheKey::new(
            gen_uid,
            1,
            1,
            pred,
            1,
            42,
            0,
            &[q0, 0.5, -0.25, 1.0],
            Metric::Cosine,
            k,
            false,
            Some(64),
            false,
            false,
            FilterSignature::new(graphs, None),
        )
    }

    fn make_val(n: usize) -> CachedResult {
        let hits = (0..n)
            .map(|i| Hit {
                s: i as u64,
                o: i as u64 + 10,
                g: 0,
                score: 1.0 - (i as f32) * 0.01,
            })
            .collect();
        CachedResult {
            hits,
            info: SearchInfo {
                method: "hnsw",
                ef: 64,
                ..Default::default()
            },
        }
    }

    #[test]
    fn lru_hit_miss_eviction_and_memory_bound() {
        let k1 = make_key(1, 10, 1.0, 5, vec![0]);
        let k2 = make_key(1, 10, 2.0, 5, vec![0]);
        let k3 = make_key(1, 10, 3.0, 5, vec![0]);
        let v = make_val(5);
        let one_size = entry_bytes(&k1, &v);

        // Capacity for exactly 2 entries.
        let cache = VectorResultCache::new(one_size * 2);
        assert!(cache.get(&k1).is_none());
        assert!(cache.insert(k1.clone(), v.clone()));
        assert!(cache.insert(k2.clone(), v.clone()));
        assert_eq!(cache.stats().entries, 2);
        assert!(cache.used_bytes() <= one_size * 2);

        // Touch k1 so k2 becomes LRU.
        assert!(cache.get(&k1).is_some());
        assert!(cache.insert(k3.clone(), v.clone()));
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().evictions, 1);
        assert!(cache.used_bytes() <= one_size * 2);
        assert!(cache.get(&k2).is_none(), "LRU k2 must be evicted");
        assert!(cache.get(&k1).is_some(), "MRU k1 must remain");
        assert!(cache.get(&k3).is_some(), "newly inserted k3 must remain");

        // Tighter effective budget refuses oversized entry and trims existing entries.
        assert!(!cache.insert_with_limit(k2.clone(), make_val(100), one_size));
        assert!(cache.used_bytes() <= one_size);
        assert_eq!(cache.stats().entries, 1);
    }

    #[test]
    fn key_isolation_across_generation_metric_k_and_filters() {
        let cache = VectorResultCache::new(1 << 20);
        let base = make_key(1, 10, 1.0, 10, vec![0, 1]);
        cache.insert(base.clone(), make_val(10));

        // Different generation misses.
        let other_gen = make_key(2, 10, 1.0, 10, vec![0, 1]);
        assert!(cache.get(&other_gen).is_none());

        // Different k misses.
        let other_k = make_key(1, 10, 1.0, 20, vec![0, 1]);
        assert!(cache.get(&other_k).is_none());

        // Different graph filter misses.
        let other_graph = make_key(1, 10, 1.0, 10, vec![0]);
        assert!(cache.get(&other_graph).is_none());

        // Different metric misses.
        let mut other_metric = base.clone();
        other_metric.metric = Metric::Euclidean;
        assert!(cache.get(&other_metric).is_none());

        // Different candidate subjects miss.
        let mut with_subs = base.clone();
        with_subs.filter = FilterSignature::new(vec![0, 1], Some(vec![100, 200]));
        assert!(cache.get(&with_subs).is_none());

        // Predicate invalidation removes only matching predicate.
        let other_pred = make_key(1, 20, 1.0, 10, vec![0, 1]);
        cache.insert(other_pred.clone(), make_val(5));
        cache.invalidate_pred(10);
        assert!(cache.get(&base).is_none());
        assert!(cache.get(&other_pred).is_some());
    }
}
