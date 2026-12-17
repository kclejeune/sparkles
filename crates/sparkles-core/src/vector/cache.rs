//! Per-generation, memory-bounded LRU result cache for repeated vector searches.
//!
//! Each `GenerationVectors` owns one [`VectorResultCache`], so switching to a new
//! generation automatically drops and invalidates every cached result from the old
//! generation. Within a generation, keys incorporate `(generation_uid, snapshot_version,
//! commit, pred, index_build_id, index_config_hash, live_revision, query_bits, metric, k,
//! mode, dedup, distinct_subject, filter_signature)` so delta commits, index rebuilds,
//! catch-up revisions (including skipped literals), and graph/subject filter differences
//! never serve stale hits. Triple-masked snapshots (`snap.mask.is_some()`) bypass this
//! shared cache so distinct triple-access visibility scopes never share cached hits.
//!
//! Each entry stores a single `Arc<VectorCacheKey>` shared between the hash table and
//! LRU slab, and `used_bytes()` includes both payload heap bytes and live container
//! capacity (`map.allocation_size()`, `nodes`, and `free`). Lookups via [`CacheKeyRef`]
//! perform zero heap allocations and pre-admit result copies before cloning.

use super::Metric;
use super::search::{Hit, SearchInfo};
use crate::error::Result;
use hashbrown::{Equivalent, HashMap};
use parking_lot::Mutex;
use rustc_hash::FxBuildHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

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

/// FNV-1a 64-bit hash of an `f32` slice by raw IEEE-754 bit pattern (identical to
/// [`hash_u32_slice`] over `f32::to_bits()`).
#[inline]
pub fn hash_f32_bits(xs: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in xs {
        for b in x.to_bits().to_le_bytes() {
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

#[inline]
fn compute_filter_hash(accepted_graphs: &[u64], subjects: Option<&[u64]>) -> u64 {
    let mut h = hash_u64_slice(accepted_graphs);
    h ^= 0x9e37_79b9_7f4a_7c15;
    if let Some(s) = subjects {
        h = h.wrapping_mul(0x0100_0000_01b3) ^ 1;
        h ^= hash_u64_slice(s);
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
        let hash = compute_filter_hash(&accepted_graphs, subjects.as_deref());
        FilterSignature {
            accepted_graphs,
            subjects,
            hash,
        }
    }

    fn heap_bytes(&self) -> u64 {
        let g = (self.accepted_graphs.capacity() as u64).saturating_mul(size_of::<u64>() as u64);
        let s = self.subjects.as_ref().map_or(0, |v| {
            (v.capacity() as u64).saturating_mul(size_of::<u64>() as u64)
        });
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
    pub live_revision: u64,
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
        live_revision: u64,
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
            live_revision,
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
        self.live_revision.hash(state);
        self.query_hash.hash(state);
        self.query_bits.len().hash(state);
        self.metric.hash(state);
        self.k.hash(state);
        self.exact.hash(state);
        self.ef.hash(state);
        self.dedup.hash(state);
        self.distinct_subject.hash(state);
        self.filter.hash.hash(state);
    }
}

/// Zero-allocation borrowed lookup key equivalent to `Arc<VectorCacheKey>`.
pub(crate) struct CacheKeyRef<'a> {
    pub generation_uid: u64,
    pub snapshot_version: u64,
    pub commit: u64,
    pub pred: u64,
    pub index_build_id: u64,
    pub index_config_hash: u64,
    pub live_revision: u64,
    pub query_hash: u64,
    pub query: &'a [f32],
    pub metric: Metric,
    pub k: usize,
    pub exact: bool,
    pub ef: Option<usize>,
    pub dedup: bool,
    pub distinct_subject: bool,
    pub accepted_graphs: &'a [u64],
    pub subjects: Option<&'a [u64]>,
    pub filter_hash: u64,
}

impl<'a> CacheKeyRef<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        generation_uid: u64,
        snapshot_version: u64,
        commit: u64,
        pred: u64,
        index_build_id: u64,
        index_config_hash: u64,
        live_revision: u64,
        query: &'a [f32],
        metric: Metric,
        k: usize,
        exact: bool,
        ef: Option<usize>,
        dedup: bool,
        distinct_subject: bool,
        accepted_graphs: &'a [u64],
        subjects: Option<&'a [u64]>,
    ) -> Self {
        let query_hash = hash_f32_bits(query);
        let filter_hash = compute_filter_hash(accepted_graphs, subjects);
        CacheKeyRef {
            generation_uid,
            snapshot_version,
            commit,
            pred,
            index_build_id,
            index_config_hash,
            live_revision,
            query_hash,
            query,
            metric,
            k,
            exact,
            ef,
            dedup,
            distinct_subject,
            accepted_graphs,
            subjects,
            filter_hash,
        }
    }

    /// Exact heap bytes an owned [`VectorCacheKey`] built from this ref will allocate.
    pub(crate) fn owned_heap_bytes(&self) -> u64 {
        let q = (self.query.len() as u64).saturating_mul(size_of::<u32>() as u64);
        let g = (self.accepted_graphs.len() as u64).saturating_mul(size_of::<u64>() as u64);
        let s = self.subjects.map_or(0, |v| {
            (v.len() as u64).saturating_mul(size_of::<u64>() as u64)
        });
        q.saturating_add(g).saturating_add(s)
    }

    /// Materialize an owned [`VectorCacheKey`] (called only after admission succeeds).
    pub(crate) fn to_owned_key(&self) -> VectorCacheKey {
        VectorCacheKey {
            generation_uid: self.generation_uid,
            snapshot_version: self.snapshot_version,
            commit: self.commit,
            pred: self.pred,
            index_build_id: self.index_build_id,
            index_config_hash: self.index_config_hash,
            live_revision: self.live_revision,
            query_hash: self.query_hash,
            query_bits: self.query.iter().map(|x| x.to_bits()).collect(),
            metric: self.metric,
            k: self.k,
            exact: self.exact,
            ef: self.ef,
            dedup: self.dedup,
            distinct_subject: self.distinct_subject,
            filter: FilterSignature {
                accepted_graphs: self.accepted_graphs.to_vec(),
                subjects: self.subjects.map(|s| s.to_vec()),
                hash: self.filter_hash,
            },
        }
    }
}

impl Hash for CacheKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.generation_uid.hash(state);
        self.snapshot_version.hash(state);
        self.commit.hash(state);
        self.pred.hash(state);
        self.index_build_id.hash(state);
        self.index_config_hash.hash(state);
        self.live_revision.hash(state);
        self.query_hash.hash(state);
        self.query.len().hash(state);
        self.metric.hash(state);
        self.k.hash(state);
        self.exact.hash(state);
        self.ef.hash(state);
        self.dedup.hash(state);
        self.distinct_subject.hash(state);
        self.filter_hash.hash(state);
    }
}

impl Equivalent<Arc<VectorCacheKey>> for CacheKeyRef<'_> {
    fn equivalent(&self, other: &Arc<VectorCacheKey>) -> bool {
        self.generation_uid == other.generation_uid
            && self.snapshot_version == other.snapshot_version
            && self.commit == other.commit
            && self.pred == other.pred
            && self.index_build_id == other.index_build_id
            && self.index_config_hash == other.index_config_hash
            && self.live_revision == other.live_revision
            && self.query_hash == other.query_hash
            && self.metric == other.metric
            && self.k == other.k
            && self.exact == other.exact
            && self.ef == other.ef
            && self.dedup == other.dedup
            && self.distinct_subject == other.distinct_subject
            && self.filter_hash == other.filter.hash
            && self.accepted_graphs == other.filter.accepted_graphs.as_slice()
            && self.subjects == other.filter.subjects.as_deref()
            && self.query.len() == other.query_bits.len()
            && self
                .query
                .iter()
                .zip(&other.query_bits)
                .all(|(x, &b)| x.to_bits() == b)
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

    /// Bytes allocated when cloning this cached result for a caller.
    pub(crate) fn copy_bytes(&self) -> u64 {
        let h = (self.hits.len() as u64).saturating_mul(size_of::<Hit>() as u64);
        let idx = self.info.index.as_ref().map_or(0, |s| s.len() as u64);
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
    lease: Option<sparkles_budget::MemoryLease>,
    key: Arc<VectorCacheKey>,
    value: CachedResult,
    payload_bytes: u64,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Fixed heap bytes of one `Arc<VectorCacheKey>` allocation (control block + struct).
const ARC_KEY_BYTES: u64 = (2 * size_of::<usize>() + size_of::<VectorCacheKey>()) as u64;

/// Exact payload heap bytes of one entry (single `Arc<VectorCacheKey>` + `CachedResult`
/// heap buffers). Container capacity (`map`, `nodes`, `free`) is tracked separately by
/// [`Inner::container_bytes`].
fn payload_bytes(key: &VectorCacheKey, value: &CachedResult) -> u64 {
    ARC_KEY_BYTES
        .saturating_add(key.heap_bytes())
        .saturating_add(value.heap_bytes())
}

/// Estimated minimum total bytes an entry requires (payload + 1 slab slot + 1 map bucket).
pub(crate) fn min_entry_bytes(key_heap_bytes: u64, value_heap_bytes: u64) -> u64 {
    ARC_KEY_BYTES
        .saturating_add(key_heap_bytes)
        .saturating_add(value_heap_bytes)
        .saturating_add(size_of::<Option<Node>>() as u64)
        .saturating_add(size_of::<(Arc<VectorCacheKey>, usize)>() as u64)
}

struct Inner {
    map: HashMap<Arc<VectorCacheKey>, usize, FxBuildHasher>,
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    /// Most-recently-used slot.
    head: Option<usize>,
    /// Least-recently-used slot.
    tail: Option<usize>,
    /// Sum of `Node::payload_bytes` across all live entries.
    payload_bytes: u64,
    max_bytes: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Inner {
    fn new(max_bytes: u64) -> Self {
        Inner {
            map: HashMap::with_hasher(FxBuildHasher),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            payload_bytes: 0,
            max_bytes,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// Exact retained heap capacity of `map`, `nodes`, and `free`.
    fn container_bytes(&self) -> u64 {
        let map_b = self.map.allocation_size() as u64;
        let nodes_b =
            (self.nodes.capacity() as u64).saturating_mul(size_of::<Option<Node>>() as u64);
        let free_b = (self.free.capacity() as u64).saturating_mul(size_of::<usize>() as u64);
        map_b.saturating_add(nodes_b).saturating_add(free_b)
    }

    /// Total resident heap bytes (payloads + live container capacities).
    fn resident_bytes(&self) -> u64 {
        self.payload_bytes.saturating_add(self.container_bytes())
    }

    /// Release retained container capacity when empty or heavily underutilized.
    fn maybe_reclaim_containers(&mut self) {
        if self.map.is_empty() {
            self.map = HashMap::with_hasher(FxBuildHasher);
            self.nodes = Vec::new();
            self.free = Vec::new();
            self.head = None;
            self.tail = None;
            self.payload_bytes = 0;
            return;
        }
        // Compact slab and shrink containers when > 75% of slots are vacant.
        if self.nodes.capacity() > 16 && self.map.len().saturating_mul(4) < self.nodes.capacity() {
            self.compact_containers();
        }
    }

    /// Rebuild `nodes`, `free`, and `map` tightly in MRU->LRU order to release retained
    /// capacity after large evictions or budget drops.
    fn compact_containers(&mut self) {
        let len = self.map.len();
        if len == 0 {
            self.maybe_reclaim_containers();
            return;
        }
        let mut new_nodes: Vec<Option<Node>> = Vec::with_capacity(len);
        let mut new_map: HashMap<Arc<VectorCacheKey>, usize, FxBuildHasher> =
            HashMap::with_capacity_and_hasher(len, FxBuildHasher);
        let mut cur = self.head;
        while let Some(old_idx) = cur {
            let mut node = self.nodes[old_idx].take().expect("live node");
            cur = node.next;
            let new_idx = new_nodes.len();
            node.prev = new_idx.checked_sub(1);
            node.next = (new_idx + 1 < len).then_some(new_idx + 1);
            new_map.insert(node.key.clone(), new_idx);
            new_nodes.push(Some(node));
        }
        new_nodes.shrink_to_fit();
        new_map.shrink_to_fit();
        self.nodes = new_nodes;
        self.map = new_map;
        self.free = Vec::new();
        self.head = Some(0);
        self.tail = Some(len - 1);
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

    fn remove_slot_raw(&mut self, idx: usize) -> Option<Node> {
        self.detach(idx);
        let node = self.nodes[idx].take()?;
        self.map.remove(&node.key);
        self.payload_bytes = self.payload_bytes.saturating_sub(node.payload_bytes);
        Some(node)
    }

    fn remove_slot(&mut self, idx: usize) -> Option<Node> {
        let node = self.remove_slot_raw(idx)?;
        self.free.push(idx);
        Some(node)
    }

    fn evict_lru_to(&mut self, target_bytes: u64) {
        if target_bytes == 0 {
            let evicted = self.map.len() as u64;
            self.evictions += evicted;
            self.clear();
            return;
        }
        if self.free.is_empty() && self.free.capacity() > 0 {
            self.free = Vec::new();
        }
        while self.resident_bytes() > target_bytes {
            let Some(tail) = self.tail else {
                break;
            };
            if self.remove_slot(tail).is_some() {
                self.evictions += 1;
            }
            if self.map.is_empty() {
                self.maybe_reclaim_containers();
                break;
            }
        }
        if self.resident_bytes() > target_bytes && !self.map.is_empty() {
            self.compact_containers();
            while self.resident_bytes() > target_bytes {
                let Some(tail) = self.tail else {
                    break;
                };
                if self.remove_slot(tail).is_some() {
                    self.evictions += 1;
                }
                self.compact_containers();
                if self.map.is_empty() {
                    break;
                }
            }
        } else {
            self.maybe_reclaim_containers();
        }
    }

    fn clear(&mut self) {
        self.map = HashMap::with_hasher(FxBuildHasher);
        self.nodes = Vec::new();
        self.free = Vec::new();
        self.head = None;
        self.tail = None;
        self.payload_bytes = 0;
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

    /// Zero-allocation borrowed lookup with pre-admission and cancellation check before
    /// cloning the cached result. If the entry is replaced with a larger payload while
    /// the lock is dropped for `check`/`admit`, retries admission under the updated size
    /// before cloning so a caller never clones more bytes than it admitted.
    pub(crate) fn get_ref_with_admit(
        &self,
        key: &CacheKeyRef<'_>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<CachedResult>> {
        let mut admitted: Option<u64> = None;
        loop {
            let needed = {
                let mut inner = self.inner.lock();
                if inner.max_bytes == 0 {
                    inner.misses += 1;
                    None
                } else if let Some(&idx) = inner.map.get(key) {
                    if let Some(copy_bytes) =
                        inner.nodes[idx].as_ref().map(|n| n.value.copy_bytes())
                    {
                        if admitted.is_some_and(|a| copy_bytes <= a) {
                            inner.detach(idx);
                            inner.push_front(idx);
                            inner.hits += 1;
                            return Ok(inner.nodes[idx].as_ref().map(|n| n.value.clone()));
                        }
                        Some(copy_bytes)
                    } else {
                        inner.misses += 1;
                        None
                    }
                } else {
                    inner.misses += 1;
                    None
                }
            };
            let Some(copy_bytes) = needed else {
                if admitted.is_some() {
                    admit(0)?;
                }
                return Ok(None);
            };
            // Check cancellation and admit the cloned hit/index buffers BEFORE cloning.
            check()?;
            admit(copy_bytes)?;
            admitted = Some(copy_bytes);
        }
    }

    /// Fast pre-check before allocating an owned key and cloning `(hits, info)` for cache
    /// insertion.
    pub(crate) fn can_fit_entry_bytes(
        &self,
        key_heap_bytes: u64,
        value_heap_bytes: u64,
        effective_budget: u64,
    ) -> bool {
        let inner = self.inner.lock();
        let limit = inner.max_bytes.min(effective_budget);
        limit > 0 && min_entry_bytes(key_heap_bytes, value_heap_bytes) <= limit
    }

    /// Insert `(key, value)` while strictly enforcing `resident_bytes() <= min(max_bytes,
    /// effective_budget)`. Entries that cannot fit (including container overhead) are
    /// rejected without exceeding the limit.
    pub fn insert_with_limit(
        &self,
        key: VectorCacheKey,
        value: CachedResult,
        effective_budget: u64,
    ) -> bool {
        self.insert_retained(key, value, effective_budget, &Default::default())
    }

    pub(crate) fn insert_retained(
        &self,
        key: VectorCacheKey,
        value: CachedResult,
        effective_budget: u64,
        retained: &crate::store::caches::Retained,
    ) -> bool {
        let Ok(lease) = retained.reserve(min_entry_bytes(key.heap_bytes(), value.heap_bytes()))
        else {
            return false;
        };
        let mut inner = self.inner.lock();
        let limit = inner.max_bytes.min(effective_budget);
        if limit == 0 {
            inner.evict_lru_to(0);
            return false;
        }
        let p_bytes = payload_bytes(&key, &value);
        if min_entry_bytes(key.heap_bytes(), value.heap_bytes()) > limit {
            if inner.resident_bytes() > limit {
                inner.evict_lru_to(limit);
            }
            return false;
        }
        if let Some(&idx) = inner.map.get(&key) {
            // Retain the existing `Arc<VectorCacheKey>` and charge its exact heap capacity.
            inner.detach(idx);
            let new_payload = {
                let n = inner.nodes[idx].as_ref().expect("live node");
                payload_bytes(&n.key, &value)
            };
            let old_payload = inner.nodes[idx].as_ref().expect("live node").payload_bytes;
            inner.payload_bytes = inner
                .payload_bytes
                .saturating_sub(old_payload)
                .saturating_add(new_payload);
            if let Some(n) = inner.nodes[idx].as_mut() {
                n.lease = lease;
                n.value = value;
                n.payload_bytes = new_payload;
            }
            inner.push_front(idx);
            if inner.resident_bytes() > limit {
                inner.evict_lru_to(limit);
            }
            return inner.map.contains_key(&key);
        }
        // Reuse an existing free slot first; if none exists and eviction is needed, reuse
        // the first evicted LRU slot directly without allocating `inner.free`.
        let mut reused_slot = inner.free.pop();
        if inner.free.is_empty() && inner.free.capacity() > 0 {
            inner.free = Vec::new();
        }
        let need = p_bytes.saturating_add(
            if reused_slot.is_none() && inner.nodes.len() == inner.nodes.capacity() {
                size_of::<Option<Node>>() as u64
            } else {
                0
            },
        );
        let target = limit.saturating_sub(need);
        if reused_slot.is_none()
            && inner.resident_bytes() > target
            && let Some(tail) = inner.tail
            && inner.remove_slot_raw(tail).is_some()
        {
            inner.evictions += 1;
            reused_slot = Some(tail);
        }
        // Recompute target now that `reused_slot` may avoid growing `nodes`.
        let need = p_bytes.saturating_add(
            if reused_slot.is_none() && inner.nodes.len() == inner.nodes.capacity() {
                size_of::<Option<Node>>() as u64
            } else {
                0
            },
        );
        inner.evict_lru_to(limit.saturating_sub(need));
        // `evict_lru_to` may compact or clear `inner.nodes`, invalidating a held slot index.
        if let Some(slot) = reused_slot
            && (slot >= inner.nodes.len() || inner.nodes[slot].is_some())
        {
            reused_slot = None;
        }
        if inner.resident_bytes().saturating_add(p_bytes) > limit {
            if let Some(slot) = reused_slot {
                inner.free.push(slot);
                inner.maybe_reclaim_containers();
            }
            return false;
        }
        let arc_key = Arc::new(key);
        let idx = if let Some(slot) = reused_slot {
            inner.nodes[slot] = Some(Node {
                lease,
                key: arc_key.clone(),
                value,
                payload_bytes: p_bytes,
                prev: None,
                next: None,
            });
            slot
        } else {
            let slot = inner.nodes.len();
            inner.nodes.push(Some(Node {
                lease,
                key: arc_key.clone(),
                value,
                payload_bytes: p_bytes,
                prev: None,
                next: None,
            }));
            slot
        };
        inner.map.insert(arc_key.clone(), idx);
        inner.payload_bytes = inner.payload_bytes.saturating_add(p_bytes);
        inner.push_front(idx);
        // Enforce strict bound including actual post-insert container allocations.
        if inner.resident_bytes() > limit {
            inner.evict_lru_to(limit);
        }
        inner.map.contains_key(&arc_key)
    }

    /// Insert `(key, value)` bounded by this cache's `max_bytes`.
    pub fn insert(&self, key: VectorCacheKey, value: CachedResult) -> bool {
        self.insert_with_limit(key, value, u64::MAX)
    }

    /// Evict LRU entries (and compact/release containers) until `used_bytes() <= target`.
    pub fn trim_to(&self, target_bytes: u64) {
        let mut inner = self.inner.lock();
        if inner.resident_bytes() > target_bytes {
            inner.evict_lru_to(target_bytes);
        }
    }

    /// Set the cache's maximum byte budget, immediately evicting and reclaiming capacity.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        let mut inner = self.inner.lock();
        inner.max_bytes = max_bytes;
        if inner.resident_bytes() > max_bytes {
            inner.evict_lru_to(max_bytes);
        }
    }

    /// Remove every entry for predicate `pred` and reclaim retained capacity if empty.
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
        inner.maybe_reclaim_containers();
    }

    /// Clear all cached entries and release container capacity (preserving hit/miss/eviction
    /// counters).
    pub fn clear(&self) {
        self.inner.lock().clear();
    }

    /// Total resident heap bytes held by cached payloads and live container capacities.
    pub fn used_bytes(&self) -> u64 {
        self.inner.lock().resident_bytes()
    }

    /// Snapshot of cache counters and byte usage.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            hits: inner.hits,
            misses: inner.misses,
            evictions: inner.evictions,
            entries: inner.map.len(),
            used_bytes: inner.resident_bytes(),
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
    fn lru_hit_miss_eviction_and_strict_resident_memory_bound() {
        let k1 = make_key(1, 10, 1.0, 5, vec![0]);
        let k2 = make_key(1, 10, 2.0, 5, vec![0]);
        let k3 = make_key(1, 10, 3.0, 5, vec![0]);
        let v = make_val(5);

        // Measure actual resident bytes with 2 entries, then set exact cap for 2 entries.
        let probe = VectorResultCache::new(1 << 20);
        assert!(probe.insert(k1.clone(), v.clone()));
        assert!(probe.insert(k2.clone(), v.clone()));
        let two_entry_cap = probe.used_bytes();

        let cache = VectorResultCache::new(two_entry_cap);
        assert!(cache.get(&k1).is_none());
        assert!(cache.insert(k1.clone(), v.clone()));
        assert!(cache.insert(k2.clone(), v.clone()));
        assert_eq!(cache.stats().entries, 2);
        assert!(cache.used_bytes() <= two_entry_cap);

        // Touch k1 so k2 becomes LRU.
        assert!(cache.get(&k1).is_some());
        assert!(cache.insert(k3.clone(), v.clone()));
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().evictions, 1);
        assert!(cache.used_bytes() <= two_entry_cap);
        assert!(cache.get(&k2).is_none(), "LRU k2 must be evicted");
        assert!(cache.get(&k1).is_some(), "MRU k1 must remain");
        assert!(cache.get(&k3).is_some(), "newly inserted k3 must remain");

        // Replacement charges retained key + new value accurately and keeps bound.
        assert!(cache.insert(k1.clone(), make_val(4)));
        assert!(cache.used_bytes() <= two_entry_cap);

        // Budget reduction to 0 evicts everything AND reclaims container capacity to 0.
        cache.set_max_bytes(0);
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn large_max_dim_keys_and_clear_reclaim_all_resident_bytes() {
        // Maximum-dimensional query (16,384 f32 = 64 KiB query bits per key).
        let q_big = vec![1.0f32; super::super::MAX_DIM];
        let big_k = VectorCacheKey::new(
            1,
            1,
            1,
            10,
            1,
            42,
            0,
            &q_big,
            Metric::Cosine,
            5,
            false,
            Some(32),
            false,
            false,
            FilterSignature::new(vec![0], None),
        );
        let cache = VectorResultCache::new(128 << 10);
        assert!(cache.insert(big_k.clone(), make_val(5)));
        let resident = cache.used_bytes();
        // Must account for full 64 KiB key payload + containers, and stay <= 128 KiB.
        assert!(resident >= 64 << 10, "resident={resident}");
        assert!(resident <= 128 << 10, "resident={resident}");

        // A second 64 KiB key must evict the first rather than exceeding 128 KiB.
        let mut q_big2 = q_big;
        q_big2[0] = 2.0;
        let big_k2 = VectorCacheKey::new(
            1,
            1,
            1,
            10,
            1,
            42,
            0,
            &q_big2,
            Metric::Cosine,
            5,
            false,
            Some(32),
            false,
            false,
            FilterSignature::new(vec![0], None),
        );
        assert!(cache.insert(big_k2.clone(), make_val(5)));
        assert!(cache.used_bytes() <= 128 << 10);
        assert_eq!(cache.stats().entries, 1);

        // `clear()` releases map, slab, and free-list allocations back to 0 bytes.
        cache.clear();
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.stats().entries, 0);
    }

    #[test]
    fn key_isolation_across_generation_metric_k_revision_and_filters() {
        let cache = VectorResultCache::new(1 << 20);
        let base = make_key(1, 10, 1.0, 10, vec![0, 1]);
        cache.insert(base.clone(), make_val(10));

        // Borrowed zero-alloc lookup hits the exact same entry.
        let q = [1.0f32, 0.5, -0.25, 1.0];
        let g = [0u64, 1];
        let kref = CacheKeyRef::new(
            1,
            1,
            1,
            10,
            1,
            42,
            0,
            &q,
            Metric::Cosine,
            10,
            false,
            Some(64),
            false,
            false,
            &g,
            None,
        );
        let mut admitted = 0u64;
        let hit = cache
            .get_ref_with_admit(&kref, &|| Ok(()), &mut |b| {
                admitted = b;
                Ok(())
            })
            .unwrap();
        assert!(hit.is_some());
        assert_eq!(admitted, (10 * size_of::<Hit>()) as u64);

        // Different generation misses.
        let other_gen = make_key(2, 10, 1.0, 10, vec![0, 1]);
        assert!(cache.get(&other_gen).is_none());

        // Different live revision misses.
        let mut other_rev = base.clone();
        other_rev.live_revision = 1;
        assert!(cache.get(&other_rev).is_none());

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

    #[test]
    fn get_ref_with_admit_rechecks_size_when_entry_is_replaced_between_locks() {
        let cache = VectorResultCache::new(1 << 20);
        let key = make_key(1, 10, 1.0, 100, vec![0]);
        assert!(cache.insert(key.clone(), make_val(1)));

        let q = [1.0f32, 0.5, -0.25, 1.0];
        let g = [0u64];
        let kref = CacheKeyRef::new(
            1,
            1,
            1,
            10,
            1,
            42,
            0,
            &q,
            Metric::Cosine,
            100,
            false,
            Some(64),
            false,
            false,
            &g,
            None,
        );

        // 1) Replace the 1-hit value with a 100-hit value during the first `check()`
        //    callback under a tight limit (200 B: fits 1 hit = 32 B, rejects 100 hits = 3200 B).
        //    `get_ref_with_admit` must detect growth on the second lock, re-admit, and fail
        //    with `BudgetExceeded` WITHOUT cloning the 100-hit value.
        let replaced = std::cell::Cell::new(false);
        let mut seen_admits = Vec::new();
        let err = cache.get_ref_with_admit(
            &kref,
            &|| {
                if !replaced.replace(true) {
                    assert!(cache.insert(key.clone(), make_val(100)));
                }
                Ok(())
            },
            &mut |b| {
                seen_admits.push(b);
                if b > 200 {
                    Err(crate::error::Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: 200,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            },
        );
        assert!(
            matches!(err, Err(crate::error::Error::BudgetExceeded(_))),
            "growing replacement must be rejected before cloning"
        );
        assert_eq!(
            seen_admits,
            vec![size_of::<Hit>() as u64, (100 * size_of::<Hit>()) as u64],
            "must admit initial 1-hit size, then re-admit 100-hit size after replacement"
        );

        // 2) Under a generous budget, replacing 1-hit with 100-hit retries admission and
        //    returns the 100-hit result after admitting all 100 hits.
        assert!(cache.insert(key.clone(), make_val(1)));
        let replaced2 = std::cell::Cell::new(false);
        let mut seen_admits2 = Vec::new();
        let got = cache
            .get_ref_with_admit(
                &kref,
                &|| {
                    if !replaced2.replace(true) {
                        assert!(cache.insert(key.clone(), make_val(100)));
                    }
                    Ok(())
                },
                &mut |b| {
                    seen_admits2.push(b);
                    Ok(())
                },
            )
            .unwrap()
            .expect("must hit after re-admission");
        assert_eq!(got.hits.len(), 100);
        assert_eq!(
            seen_admits2,
            vec![size_of::<Hit>() as u64, (100 * size_of::<Hit>()) as u64]
        );
    }
}
