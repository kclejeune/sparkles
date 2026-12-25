//! Packed vectors of a generation: the implicit partitions packed on a predicate's first
//! search, and the configured indexes built in the background ([`build_index`]).

use super::bq::BqTable;
use super::cache::{CacheStats, CachedResult, VectorCacheKey, VectorResultCache};
use super::config::{Quantization, VectorIndexConfig, VectorSkipped};
use super::hnsw::{self, Graph};
use super::persist::{
    self, FILE_VERSION_V1, FILE_VERSION_V2, FILE_VERSION_V3, Identity, Mapped, Out, Problem, Slice,
};
use super::pq::PqTable;
use super::quant::{
    F16Table, QUANT_TAG_BQ, QUANT_TAG_F16, QUANT_TAG_PQ, QuantBuild, QuantTable, Sq8Build, Sq8Table,
};
use super::{Metric, from_key, graph_dist, norm};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::Perm;
use crate::store::Snapshot;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BUILD_ID: AtomicU64 = AtomicU64::new(1);

fn next_build_id() -> u64 {
    NEXT_BUILD_ID.fetch_add(1, Ordering::Relaxed)
}

/// Packed vectors of one dimension: rows in PSO order, so the rows of one subject are
/// adjacent, and so are those of one (subject, vector) pair in several graphs.
#[derive(Default)]
pub struct Segment {
    pub dim: usize,
    /// (s, o, g) per row
    pub ids: Slice<[u64; 3]>,
    pub norms: Slice<f32>,
    /// row-major, `dim` values per row
    pub data: Slice<f32>,
    /// sorted unique graph ids present in `ids`, for exact graph-filter caching
    pub graphs: Vec<u64>,
}

impl Segment {
    pub fn rows(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn row(&self, i: usize) -> &[f32] {
        &self.data[i * self.dim..(i + 1) * self.dim]
    }

    pub fn bytes(&self) -> u64 {
        if self.ids.is_mapped() {
            (self.data.len() * 4 + self.norms.len() * 4 + self.ids.len() * 24) as u64
        } else {
            self.data.heap_bytes() + self.norms.heap_bytes() + self.ids.heap_bytes()
        }
    }

    /// The end of the run of rows from `start` with its (subject, vector) pair.
    #[inline]
    pub fn run_end(&self, start: usize) -> usize {
        let [s, o, _] = self.ids[start];
        let mut e = start + 1;
        while e < self.ids.len() && self.ids[e][0] == s && self.ids[e][1] == o {
            e += 1;
        }
        e
    }

    /// The rows of subject `s`.
    pub fn subject_rows(&self, s: u64) -> std::ops::Range<usize> {
        let lo = self.ids.partition_point(|r| r[0] < s);
        let hi = lo + self.ids[lo..].partition_point(|r| r[0] == s);
        lo..hi
    }
}

/// The base-index vectors of one predicate, by dimension (an implicit partition).
pub struct PredicateVectors {
    pub by_dim: FxHashMap<usize, Segment>,
    /// literals of the vector datatype that are not valid vectors
    pub malformed: u64,
    pub bytes: u64,
}

/// One packed predicate, for status reports.
pub struct PackedStatus {
    pub predicate: u64,
    pub bytes: u64,
    pub malformed: u64,
    /// (dimension, rows): a vector in several graphs counts once per graph
    pub dims: Vec<(usize, usize)>,
}

/// A configured index as built for one generation.
pub struct Built {
    /// unique monotonic identifier of this built instance (prevents cache ABA)
    pub(crate) build_id: u64,
    pub name: String,
    pub config: VectorIndexConfig,
    /// the predicate's id in the generation (`None`: not in it, so no rows)
    pub pred: Option<u64>,
    pub segment: Arc<Segment>,
    /// the HNSW graph over the nodes (`None`: none configured, or still being built)
    pub graph: Option<Arc<Graph>>,
    /// the first row of each graph node's (subject, vector) run
    pub node_rows: Arc<Slice<u32>>,
    /// rows per graph id, for the selectivity of a graph filter
    pub graph_rows: Arc<Vec<(u64, u64)>>,
    pub skipped: VectorSkipped,
    pub built_ms: f64,
    /// read from a file written before
    pub opened: bool,
    /// Total bytes on disk, including the cold v3 companion.
    pub file_bytes: u64,
    /// The mapped graph and codes charged to the hot index budget.
    hot_bytes: u64,
    /// the segment is usable and the graph is still being built
    pub hnsw_pending: bool,
    /// the nodes inserted into the graph since the build ([`super::live`])
    pub live: Arc<super::live::Live>,
    /// the graph was carried over from the previous generation's build
    pub carried: bool,
    /// graph membership of the frozen nodes per graph scope, reused across filtered
    /// searches of every snapshot of the generation ([`MembershipCache`])
    pub(crate) membership: MembershipCache,
    /// Metadata-only replacements and partial publications share credit.
    /// Drop the last lease after the graph and its heap tables.
    pub(crate) lease: Arc<Mutex<Option<sparkles_budget::MemoryLease>>>,
}

/// Graph scopes a build keeps frozen-node membership for, most recently used last.
pub(crate) const MAX_MEMBERSHIP_SCOPES: usize = 4;

/// Base graphs above which a graph scope is not cached: its key would grow with the
/// number of graphs and each lookup compares it whole.
pub(crate) const MAX_MEMBERSHIP_GRAPHS: usize = 4096;

/// Which frozen nodes of a build hold a base row in an accepted graph, for one graph
/// scope. It ignores the deletions of any snapshot, so it depends only on the build
/// (its segment and node map are immutable) and the scope, and every snapshot of the
/// generation can reuse it. A search copies the mask and applies its own snapshot's
/// deletions and live nodes on top.
pub(crate) struct FrozenMembership {
    pub(crate) lease: Option<sparkles_budget::MemoryLease>,
    /// the scope: bit `i` is set when the graph of `Built::graph_rows[i]` is accepted
    pub(crate) scope: Box<[u64]>,
    /// bit `x` is set when frozen node `x` has a base row in an accepted graph
    pub(crate) mask: hnsw::NodeMask,
    /// base rows in accepted graphs, over all frozen nodes
    pub(crate) rows: u64,
}

impl FrozenMembership {
    /// Heap and inline bytes this entry retains.
    pub(crate) fn bytes(&self) -> u64 {
        self.mask
            .heap_bytes()
            .saturating_add((self.scope.len() as u64).saturating_mul(8))
            .saturating_add(size_of::<Self>() as u64)
    }
}

/// Counters of a [`MembershipCache`], for tests.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MembershipStats {
    /// searches that reused a cached scope
    pub(crate) hits: u64,
    /// frozen memberships built because the scope was not cached
    pub(crate) builds: u64,
    /// memberships the generation budget refused to keep
    pub(crate) refused: u64,
    /// scopes held now
    pub(crate) entries: usize,
    /// bytes held now
    pub(crate) bytes: u64,
}

/// A small LRU of [`FrozenMembership`] by graph scope. Its bytes count toward the
/// build's [`Built::bytes`], entries are admitted under the generation budget
/// ([`GenerationVectors::keep_membership`]), and the generation drops them when it needs
/// the room. The mutex is a leaf lock: nothing else is acquired while it is held.
#[derive(Default)]
pub(crate) struct MembershipCache {
    entries: Mutex<Vec<Arc<FrozenMembership>>>,
    bytes: AtomicU64,
    hits: AtomicU64,
    builds: AtomicU64,
    refused: AtomicU64,
}

impl MembershipCache {
    /// The cached membership of `scope`, marked most recently used.
    pub(crate) fn get(&self, scope: &[u64]) -> Option<Arc<FrozenMembership>> {
        let mut e = self.entries.lock();
        let i = e.iter().position(|m| &*m.scope == scope)?;
        let m = e.remove(i);
        e.push(m.clone());
        drop(e);
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(m)
    }

    /// Record that a search built a membership because its scope was not cached.
    pub(crate) fn note_build(&self) {
        self.builds.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Acquire)
    }

    pub(crate) fn clear(&self) {
        let mut e = self.entries.lock();
        e.clear();
        self.bytes.store(0, Ordering::Release);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn stats(&self) -> MembershipStats {
        let e = self.entries.lock();
        MembershipStats {
            hits: self.hits.load(Ordering::Relaxed),
            builds: self.builds.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            entries: e.len(),
            bytes: self.bytes(),
        }
    }

    /// Insert `m` (replacing an entry of the same scope) and drop the least recently used
    /// entries beyond [`MAX_MEMBERSHIP_SCOPES`] or beyond `room` bytes. Returns false,
    /// keeping nothing new, when `m` alone exceeds `room`.
    fn insert_within(&self, m: Arc<FrozenMembership>, room: u64) -> bool {
        let need = m.bytes();
        if need > room {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let mut e = self.entries.lock();
        e.retain(|x| x.scope != m.scope);
        e.push(m);
        let mut total: u64 = e.iter().map(|x| x.bytes()).sum();
        while e.len() > MAX_MEMBERSHIP_SCOPES || total > room {
            let old = e.remove(0);
            total = total.saturating_sub(old.bytes());
        }
        self.bytes.store(total, Ordering::Release);
        true
    }
}

impl Built {
    /// Heap bytes retained by the per-graph metadata vectors (`graph_rows` and
    /// `segment.graphs`).
    fn graph_meta_bytes(&self) -> u64 {
        (self.graph_rows.capacity() as u64)
            .saturating_mul(size_of::<(u64, u64)>() as u64)
            .saturating_add(
                (self.segment.graphs.capacity() as u64).saturating_mul(size_of::<u64>() as u64),
            )
    }

    /// Heap and hot mapped bytes. Version 3 reads cold raw rows through
    /// the OS page cache. Their file size is outside this hot index budget.
    /// For mapped `.spkv` files, count the full hot file size plus any
    /// separately heap-allocated quantization table (such as SQ8 on v1 or a BQ table's SQ8
    /// rescore table on v2) and retained per-graph metadata vectors; for in-memory builds,
    /// the segment, graph, and node-row map; plus the live layer of nodes inserted since
    /// the build. Takes the live layer's read lock.
    pub fn bytes(&self) -> u64 {
        let resident = if self.mapped() {
            let extra_quant = self
                .graph
                .as_ref()
                .and_then(|g| g.quant.as_deref())
                .map_or(0, QuantTable::heap_bytes);
            self.hot_bytes
                .saturating_add(extra_quant)
                .saturating_add(self.graph_meta_bytes())
        } else {
            self.segment
                .bytes()
                .saturating_add(self.graph.as_ref().map_or(0, |g| g.bytes()))
                .saturating_add(self.node_rows.heap_bytes())
                .saturating_add(self.graph_meta_bytes())
        };
        resident
            .saturating_add(self.live.read().bytes())
            .saturating_add(self.membership.bytes())
    }

    pub fn mapped(&self) -> bool {
        self.segment.ids.is_mapped()
    }

    /// Rows whose graph `graph` accepts (an upper bound once deletions are subtracted).
    pub fn rows_in(&self, graph: &dyn Fn(u64) -> bool) -> u64 {
        self.graph_rows
            .iter()
            .filter(|(g, _)| graph(*g))
            .map(|(_, n)| n)
            .sum()
    }
}

/// Per-generation vector state.
#[derive(Default)]
pub struct GenerationVectors {
    by_pred: Mutex<FxHashMap<u64, Arc<PredicateVectors>>>,
    /// configured indexes built (or being built) for this generation, by name
    built: RwLock<BTreeMap<String, Arc<Built>>>,
    /// the dataset's configured indexes (the store keeps it current)
    configured: RwLock<Arc<BTreeMap<String, VectorIndexConfig>>>,
    /// parsed vectors of the delta's literals, by id (ids are stable in a generation)
    overlay: Mutex<OverlayCache>,
    /// the generation was replaced: its index files are written no more
    retired: Mutex<bool>,
    /// indexes whose carry from the previous generation was declined for this one, so
    /// a later build of the generation does not map the old nodes again
    declined: Mutex<rustc_hash::FxHashSet<String>>,
    /// the store's embedding state (environment and cache), for searches with text
    embedder: RwLock<Option<std::sync::Weak<super::embed::Embedder>>>,
    /// per-generation memory-bounded LRU cache for repeated vector search results
    result_cache: VectorResultCache,
    /// serializes generation memory reservations and cache commits so concurrent cache
    /// fills cannot observe stale headroom across predicate packing, index installs, or
    /// live-layer growth. Always acquired outermost (never while holding `live` or cache).
    budget_mu: Mutex<()>,
    /// bytes reserved for in-flight live-layer growth batches so concurrent cache commits
    /// cannot consume headroom already claimed by catch-up.
    reserved_bytes: Arc<AtomicU64>,
}

/// RAII reservation of generation memory headroom for an in-flight live-layer growth batch.
pub(crate) struct GrowthReservation<'a> {
    gv: &'a GenerationVectors,
    pub(super) bytes: u64,
    released: bool,
}

/// When a writer replaces a pinned live graph the last reader retires both
/// its retained-pool credit and its reservation in this generation.
pub(super) struct RetiredGraph {
    reserved: Arc<AtomicU64>,
    bytes: u64,
    _lease: Option<sparkles_budget::MemoryLease>,
}

impl Drop for RetiredGraph {
    fn drop(&mut self) {
        self.reserved.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

impl<'a> GrowthReservation<'a> {
    pub(super) fn retire(mut self, lease: Option<sparkles_budget::MemoryLease>) -> RetiredGraph {
        self.released = true;
        RetiredGraph {
            reserved: self.gv.reserved_bytes.clone(),
            bytes: self.bytes,
            _lease: lease,
        }
    }

    /// Release the reservation atomically under `budget_mu` and trim the result cache if
    /// actual post-growth bytes exceed `budget`.
    pub(crate) fn finish(mut self, budget: u64) {
        let _guard = self.gv.budget_mu.lock();
        if !self.released {
            self.gv
                .reserved_bytes
                .fetch_sub(self.bytes, Ordering::AcqRel);
            self.released = true;
        }
        self.gv.trim_result_cache_locked(budget, 0);
    }
}

impl Drop for GrowthReservation<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.gv
                .reserved_bytes
                .fetch_sub(self.bytes, Ordering::AcqRel);
            self.released = true;
        }
    }
}

/// Parsed delta vectors by literal id, and their bytes.
type OverlayCache = (
    FxHashMap<u64, Option<Arc<[f32]>>>,
    u64,
    Option<sparkles_budget::MemoryLease>,
);

/// Rows of one dimension being packed: ids, norms and values.
type Packing = (Vec<[u64; 3]>, Vec<f32>, Vec<f32>);

/// Bytes of parsed delta vectors a generation keeps before it starts over.
const OVERLAY_CACHE_BYTES: u64 = 64 << 20;

impl GenerationVectors {
    /// The predicates packed so far (on their first search), by predicate id.
    pub fn status(&self) -> Vec<PackedStatus> {
        let mut out: Vec<PackedStatus> = self
            .by_pred
            .lock()
            .iter()
            .map(|(&p, v)| {
                let mut dims: Vec<(usize, usize)> =
                    v.by_dim.values().map(|s| (s.dim, s.rows())).collect();
                dims.sort_unstable();
                PackedStatus {
                    predicate: p,
                    bytes: v.bytes,
                    malformed: v.malformed,
                    dims,
                }
            })
            .collect();
        out.sort_unstable_by_key(|s| s.predicate);
        out
    }

    /// Bytes of packed vectors, graphs, and active growth reservations (mapped files
    /// count as resident), excluding the evictable per-generation result cache.
    pub(crate) fn index_used_bytes(&self) -> u64 {
        self.installed_bytes()
            .saturating_add(self.reserved_bytes.load(Ordering::Acquire))
    }

    /// Steady-state size for reporting a stopped catch-up. Admission must
    /// use `index_used_bytes` to include in-flight growth and retired pins.
    pub(super) fn installed_bytes(&self) -> u64 {
        self.by_pred
            .lock()
            .values()
            .map(|p| p.bytes)
            .sum::<u64>()
            .saturating_add(self.built.read().values().map(|b| b.bytes()).sum::<u64>())
    }

    /// Bytes of packed vectors, graphs and cached search results (mapped files count as
    /// resident).
    pub fn used_bytes(&self) -> u64 {
        self.index_used_bytes()
            .saturating_add(self.result_cache.used_bytes())
    }

    /// Evict result-cache entries so `index_used_bytes() + needed_extra + cache <= budget`.
    /// Caller must hold `self.budget_mu`.
    /// Frozen-node membership caches ([`MembershipCache`]) count in `index_used_bytes()`
    /// but are evictable too: when trimming the result cache leaves too little room they
    /// are dropped, then the result cache is trimmed again.
    fn trim_result_cache_locked(&self, budget: u64, needed_extra: u64) {
        let target = budget.saturating_sub(self.index_used_bytes().saturating_add(needed_extra));
        self.result_cache.trim_to(target);
        let over = self
            .index_used_bytes()
            .saturating_add(needed_extra)
            .saturating_add(self.result_cache.used_bytes())
            > budget;
        if over && self.drop_memberships() {
            let target =
                budget.saturating_sub(self.index_used_bytes().saturating_add(needed_extra));
            self.result_cache.trim_to(target);
        }
    }

    /// Drop every build's cached frozen-node membership; true if any bytes were freed.
    fn drop_memberships(&self) -> bool {
        let mut freed = false;
        for b in self.built.read().values() {
            if b.membership.bytes() > 0 {
                b.membership.clear();
                freed = true;
            }
        }
        freed
    }

    /// Keep frozen-node membership `m` of build `b` within `budget`, evicting result-cache
    /// entries for it if needed (membership is reused by every snapshot of the generation
    /// and costs a pass over the build to make, so it ranks above a cached result). Does
    /// nothing when `b` is no longer the installed build of its index. Returns whether
    /// `m` was kept.
    ///
    /// The caller must not hold `b.live`'s lock: this takes `budget_mu`, which is always
    /// acquired outermost.
    pub(crate) fn keep_membership(
        &self,
        b: &Arc<Built>,
        m: Arc<FrozenMembership>,
        budget: u64,
    ) -> bool {
        let _guard = self.budget_mu.lock();
        let installed = self
            .built
            .read()
            .get(&b.name)
            .is_some_and(|cur| Arc::ptr_eq(cur, b));
        if !installed {
            return false;
        }
        let need = m.bytes();
        let held = b.membership.bytes();
        // The room for the build's membership cache is what the budget leaves beside
        // everything else once evictable results make way; older scopes of the build are
        // dropped (least recently used first) when the room cannot hold them all.
        let others = self.index_used_bytes().saturating_sub(held);
        if others.saturating_add(need) <= budget {
            self.result_cache
                .trim_to(budget.saturating_sub(others.saturating_add(held.saturating_add(need))));
        }
        let room = budget
            .saturating_sub(others)
            .saturating_sub(self.result_cache.used_bytes());
        b.membership.insert_within(m, room)
    }

    /// Atomically trim evictable result-cache entries and reserve headroom under
    /// `budget_mu` for an in-flight live-layer growth batch. `choose_bytes` receives the
    /// exact remaining byte headroom `room` after cache eviction and returns the exact
    /// number of bytes to reserve (`<= room`) until [`GrowthReservation::finish`] runs.
    pub(crate) fn reserve_live_growth(
        &self,
        budget: u64,
        max_bytes: u64,
        choose_bytes: impl FnOnce(u64) -> u64,
    ) -> GrowthReservation<'_> {
        let _guard = self.budget_mu.lock();
        self.trim_result_cache_locked(budget, max_bytes);
        let room = budget.saturating_sub(self.used_bytes());
        let reserved = choose_bytes(room).min(room);
        if reserved > 0 {
            self.reserved_bytes.fetch_add(reserved, Ordering::AcqRel);
        }
        GrowthReservation {
            gv: self,
            bytes: reserved,
            released: false,
        }
    }

    /// Commit a search result into the generation cache while computing the live
    /// headroom atomically under `budget_mu`, preventing concurrent generation growth
    /// from racing with cache insertion.
    pub(crate) fn insert_cached_result(
        &self,
        snap: &Snapshot,
        key: VectorCacheKey,
        value: CachedResult,
        budget: u64,
    ) -> bool {
        let _guard = self.budget_mu.lock();
        let effective_budget = budget.saturating_sub(self.index_used_bytes());
        self.result_cache
            .insert_retained(key, value, effective_budget, &snap.cache.retained)
    }

    /// Bytes in use apart from index `name`, the implicit partition of `pred` (which a
    /// build of that index replaces), and the evictable result cache. Includes active
    /// live-layer growth reservations.
    fn used_bytes_without(&self, name: &str, pred: Option<u64>) -> u64 {
        self.by_pred
            .lock()
            .iter()
            .filter(|(p, _)| Some(**p) != pred)
            .map(|(_, v)| v.bytes)
            .sum::<u64>()
            .saturating_add(
                self.built
                    .read()
                    .iter()
                    .filter(|(n, _)| n.as_str() != name)
                    .map(|(_, b)| b.bytes())
                    .sum::<u64>(),
            )
            .saturating_add(self.reserved_bytes.load(Ordering::Acquire))
    }

    /// Record that carrying index `name` over to this generation was declined.
    fn decline_carry(&self, name: &str) {
        self.declined.lock().insert(name.to_string());
    }

    /// Whether carrying index `name` over to this generation was declined.
    fn carry_declined(&self, name: &str) -> bool {
        self.declined.lock().contains(name)
    }

    pub fn set_configured(&self, c: Arc<BTreeMap<String, VectorIndexConfig>>) {
        *self.configured.write() = c;
        self.result_cache.clear();
    }

    /// Access this generation's bounded vector result cache.
    pub fn result_cache(&self) -> &VectorResultCache {
        &self.result_cache
    }

    /// Snapshot of this generation's vector result cache statistics.
    pub fn result_cache_stats(&self) -> CacheStats {
        self.result_cache.stats()
    }

    /// Set the byte budget of this generation's vector result cache.
    pub fn set_result_cache_budget(&self, max_bytes: u64) {
        self.result_cache.set_max_bytes(max_bytes);
    }

    /// Clear all cached vector search results for this generation.
    pub fn clear_result_cache(&self) {
        self.result_cache.clear();
    }

    pub fn configured(&self) -> Arc<BTreeMap<String, VectorIndexConfig>> {
        self.configured.read().clone()
    }

    pub(crate) fn set_embedder(&self, e: &Arc<super::embed::Embedder>) {
        *self.embedder.write() = Some(Arc::downgrade(e));
    }

    /// The store's embedding state, while the store is open.
    pub(crate) fn embedder(&self) -> Option<Arc<super::embed::Embedder>> {
        self.embedder.read().as_ref().and_then(|w| w.upgrade())
    }

    /// The configured index of predicate `pred` (an id of `snap`), if any.
    pub fn configured_for(
        &self,
        snap: &Snapshot,
        pred: u64,
    ) -> Option<(String, VectorIndexConfig)> {
        let c = self.configured();
        c.iter()
            .find(|(_, c)| snap.lookup_iri(&c.predicate).map(|i| i.0) == Some(pred))
            .map(|(n, c)| (n.clone(), c.clone()))
    }

    /// Parallel searches must not race to pack the same cold predicate.
    pub(crate) fn ready_for_batch(&self, p: u64) -> bool {
        if self.by_pred.lock().contains_key(&p) {
            return true;
        }
        self.built.read().values().any(|b| b.pred == Some(p))
    }

    /// Index `name` as built for this generation.
    pub fn built(&self, name: &str) -> Option<Arc<Built>> {
        self.built.read().get(name).cloned()
    }

    /// Install a build of an index within the global vector memory budget (replacing the
    /// previous one and the implicit partition of its predicate). Revalidates the budget
    /// atomically under `budget_mu` against concurrent predicate packing, other builds,
    /// and live-layer growth reservations.
    pub(crate) fn install(&self, b: Arc<Built>) -> std::result::Result<(), String> {
        self.install_within_budget(b, super::budget())
    }

    /// Install a build of an index within `budget`, revalidating atomically under
    /// `budget_mu`.
    pub(crate) fn install_within_budget(
        &self,
        b: Arc<Built>,
        budget: u64,
    ) -> std::result::Result<(), String> {
        let _guard = self.budget_mu.lock();
        let used = self.used_bytes_without(&b.name, b.pred);
        let need = b.bytes();
        if used.saturating_add(need) > budget {
            return Err(format!(
                "index {} needs {need} bytes; {} of {budget} bytes are free (--vector-memory-mb)",
                b.name,
                budget.saturating_sub(used),
            ));
        }
        if let Some(p) = b.pred {
            self.by_pred.lock().remove(&p);
            self.result_cache.invalidate_pred(p);
        } else {
            self.result_cache.clear();
        }
        let replaced = self.built.write().insert(b.name.clone(), b);
        self.trim_result_cache_locked(budget, 0);
        drop(_guard);
        drop(replaced);
        Ok(())
    }

    /// Replace an already-installed build with a metadata-only reconfiguration (sharing
    /// the same segment, graph, and live layer with zero additional memory).
    pub(crate) fn install_reconfigured(&self, b: Arc<Built>) {
        let _guard = self.budget_mu.lock();
        if let Some(p) = b.pred {
            self.by_pred.lock().remove(&p);
            self.result_cache.invalidate_pred(p);
        } else {
            self.result_cache.clear();
        }
        let replaced = self.built.write().insert(b.name.clone(), b);
        self.trim_result_cache_locked(super::budget(), 0);
        drop(_guard);
        drop(replaced);
    }

    /// The names of the indexes built (or being built) for this generation.
    pub(crate) fn built_names(&self) -> Vec<String> {
        self.built.read().keys().cloned().collect()
    }

    pub(crate) fn remove_built(&self, name: &str) -> Option<Arc<Built>> {
        let removed = self.built.write().remove(name);
        if let Some(ref b) = removed {
            if let Some(p) = b.pred {
                self.result_cache.invalidate_pred(p);
            } else {
                self.result_cache.clear();
            }
        }
        removed
    }

    /// Mark the generation replaced: no index file is written for it any more.
    pub(crate) fn retire(&self) {
        *self.retired.lock() = true;
    }

    /// Run `f` (a write or removal of the generation's files) unless it was replaced.
    pub(crate) fn with_files<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let retired = self.retired.lock();
        (!*retired).then(f)
    }

    /// The vector of a delta literal (`None`: not a well-typed vector), parsed once per
    /// generation.
    pub(crate) fn overlay_vector(&self, snap: &Snapshot, o: u64) -> Option<Arc<[f32]>> {
        if let Some(v) = self.overlay.lock().0.get(&o) {
            return v.clone();
        }
        let v: Option<Arc<[f32]>> = snap.key(Id(o)).and_then(|k| from_key(&k)).map(Arc::from);
        let mut c = self.overlay.lock();
        if let Some(existing) = c.0.get(&o) {
            return existing.clone();
        }
        // Charge the padded Arc independently of any live graph retaining
        // it. Table replacement needs both sets of buckets until insertion.
        use sparkles_budget::sizes::{table_bytes_for, table_grown};
        let table = table_bytes_for::<(u64, Option<Arc<[f32]>>)>;
        let add = v
            .as_ref()
            .map_or(0, |v| super::live::shared_bytes(v.len()) as u64);
        let target = |c: &OverlayCache| {
            let cap = c.0.capacity();
            let next = table_grown(cap, c.0.len(), 1);
            let old = table(cap) as u64;
            (
                c.1 - old + table(next) as u64 + add,
                if next != cap { old } else { 0 },
            )
        };
        let (mut bytes, mut overlap) = target(&c);
        if bytes > OVERLAY_CACHE_BYTES {
            *c = OverlayCache::default();
            (bytes, overlap) = target(&c);
        }
        if bytes > OVERLAY_CACHE_BYTES
            || snap
                .cache
                .retained
                .resize(&mut c.2, bytes + overlap)
                .is_err()
        {
            return v;
        }
        c.0.insert(o, v.clone());
        c.1 = bytes;
        if overlap != 0 {
            let _ = snap.cache.retained.resize(&mut c.2, bytes);
        }
        v
    }

    #[cfg(test)]
    pub(super) fn evict_overlay(&self) {
        *self.overlay.lock() = OverlayCache::default();
    }

    /// The base vectors of predicate `p` in `snap`'s generation, built on first use
    /// within the memory budget.
    pub fn predicate(&self, snap: &Snapshot, p: u64, budget: u64) -> Result<Arc<PredicateVectors>> {
        self.predicate_checked(snap, p, budget, &|| Ok(()))
    }

    pub(super) fn predicate_checked(
        &self,
        snap: &Snapshot,
        p: u64,
        budget: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Arc<PredicateVectors>> {
        if let Some(v) = self.by_pred.lock().get(&p) {
            return Ok(v.clone());
        }
        let mut packed = pack(snap, p, None, &|_| {}, check, None, budget)?;
        let bytes: u64 = packed
            .by_dim
            .values()
            .map(|s| s.bytes() + s.graphs.capacity() as u64 * 8)
            .sum();
        let _guard = self.budget_mu.lock();
        if let Some(v) = self.by_pred.lock().get(&p) {
            return Ok(v.clone());
        }
        self.trim_result_cache_locked(budget, bytes);
        let used = self.used_bytes();
        if used.saturating_add(bytes) > budget {
            // the packed vectors of every predicate share one budget
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: budget,
                requested: used.saturating_add(bytes),
            }));
        }
        snap.cache.retained.resize(&mut packed.lease, bytes)?;
        if let Some(lease) = packed.lease.map(Arc::new) {
            for segment in packed.by_dim.values_mut() {
                segment.ids.retain(&lease);
                segment.norms.retain(&lease);
                segment.data.retain(&lease);
            }
        }
        let pv = Arc::new(PredicateVectors {
            by_dim: packed.by_dim,
            malformed: packed.malformed,
            bytes,
        });
        self.by_pred.lock().insert(p, pv.clone());
        Ok(pv)
    }
}

/// What [`pack`] found: segments by dimension and the skipped rows.
struct Packed {
    // Configured carry only. A mapped segment must retain its entire
    // file's admission and is never detached from its original build.
    reused: Option<Arc<Segment>>,
    lease: Option<sparkles_budget::MemoryLease>,
    by_dim: FxHashMap<usize, Segment>,
    /// literals (implicit partitions) or rows (configured indexes) of the datatype that
    /// are not valid vectors
    malformed: u64,
    wrong_dim: u64,
}

/// Literals parsed per batch while packing.
const PARSE_BATCH: usize = 1 << 15;

/// Limit the decoded f32 payload of a batch to 2 MiB at the expected
/// dimension. A separate lease covers actual lexical and decode sizes.
fn parse_rows(only: Option<usize>) -> usize {
    ((2 << 20) / size_of::<f32>() / only.unwrap_or(2048).max(1)).clamp(1, PARSE_BATCH)
}

/// The dimension of the vectors that `predicate` has as objects in `snap`: that of the
/// first valid vector literal among the predicate's first [`FIRST_DIMENSION_ROWS`] live
/// rows, or `None` when there is none. The scan merges the base index with the delta,
/// so vectors inserted since the last compaction count and deleted ones do not. A new
/// index configuration without a `dimension` takes it from here.
pub(crate) fn first_dimension(snap: &Snapshot, predicate: &str) -> Result<Option<usize>> {
    let Some(p) = snap.lookup_iri(predicate) else {
        return Ok(None);
    };
    let (mut rows, mut found) = (0usize, None);
    let mut checked = rustc_hash::FxHashSet::<u64>::default();
    // whether to read on after the row with object `o`
    let mut visit = |o: u64| {
        rows += 1;
        if checked.insert(o)
            && let Some(key) = snap.key(Id(o))
            && super::is_vector_key(&key)
            && let Some(v) = from_key(&key)
        {
            found = Some(v.len());
            return false;
        }
        rows < FIRST_DIMENSION_ROWS
    };
    snap.scan(Perm::Pso, &[p.0], |c| {
        Ok(match c {
            crate::store::Chunk::Block(b, lo, hi) => (lo..hi).all(|i| visit(b.key(i)[2])),
            crate::store::Chunk::Row(k) => visit(k[2]),
        })
    })?;
    Ok(found)
}

/// The live rows of a predicate that [`first_dimension`] reads at most.
const FIRST_DIMENSION_ROWS: usize = 4096;

/// Pack the base rows of predicate `p`: every dimension, or only `only`. The rows whose
/// pair the previous generation's index `known` holds take their vector from it instead
/// of parsing the literal again.
fn pack(
    snap: &Snapshot,
    p: u64,
    only: Option<usize>,
    progress: &dyn Fn(f32),
    check: &dyn Fn() -> Result<()>,
    known: Option<&Old<'_>>,
    budget: u64,
) -> Result<Packed> {
    use rayon::prelude::*;
    let base = snap.perm(Perm::Pso);
    let rows = base.count(&snap.cache, &[p])?;
    let retained = &snap.cache.retained;
    let overflow = || {
        Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Memory,
            limit: budget,
            requested: u64::MAX,
        })
    };
    let total = usize::try_from(rows).map_err(|_| overflow())?;
    let batch_rows = parse_rows(only).min(total.max(1));
    // Keys, old-node lookup, vocabulary ids, raw and parsed headers,
    // and a temporary parallel parse result for each position.
    let _batch = retained.reserve((batch_rows as u64).checked_mul(192).ok_or_else(overflow)?)?;
    // An unmetered retained pool can reserve a full predicate directly
    // when it fits the configured budget. Otherwise count accepted rows
    // first, so rejected literals cannot displace an admissible build.
    let single = only.is_none_or(|dim| {
        !retained.bound()
            && (dim as u64)
                .saturating_mul(4)
                .saturating_add(36)
                .saturating_mul(rows)
                <= budget.min(256 << 20)
    });
    type Append<'a> = dyn FnMut([u64; 3], &[f32], f32) -> Result<()> + 'a;
    let scan = |counting: bool, append: &mut Append<'_>| -> Result<(u64, u64)> {
        let mut keys = Vec::with_capacity(batch_rows);
        /// What a literal is to the packing.
        enum Lit {
            Vector(Vec<f32>),
            /// a vector of another dimension than the configured one
            Wrong,
            /// of the vector datatype, but not a valid vector
            Malformed,
        }
        let (mut malformed_rows, mut wrong_dim) = (0u64, 0u64);
        let mut malformed_lits: rustc_hash::FxHashSet<u64> = Default::default();
        let mut malformed_credit = None;
        let mut done = 0;
        let mut flush = |batch: &[[u64; 3]]| -> Result<()> {
            check()?;
            // the previous index's node of each row, if it has one
            let olds: Vec<Option<u32>> = batch
                .iter()
                .map(|k| known.and_then(|o| o.find(k[0], k[1])))
                .collect();
            let mut objs: Vec<u64> = batch
                .iter()
                .zip(&olds)
                .filter(|(_, old)| old.is_none())
                .map(|(k, _)| k[1])
                .filter(|&o| Id(o).tag() == Tag::Vocab)
                .collect();
            objs.sort_unstable();
            objs.dedup();
            let payloads: Vec<u64> = objs
                .iter()
                .map(|&o| snap.generation.vocab.rank_or_end(Id(o)).0)
                .collect();
            let mut raw = Vec::with_capacity(objs.len());
            let mut parsed = Vec::with_capacity(objs.len());
            let mut decode = None;
            let mut payload = None;
            let mut payload_bytes = 0u64;
            // A wrong dimension or a very long lexical form can defeat the
            // expected row width. Flush raw literals in byte-limited groups,
            // retaining only the valid decoded vectors for the PSO merge.
            let mut parse_group = |group: &mut Vec<(u64, Vec<u8>)>| -> Result<u64> {
                check()?;
                let decoded: Vec<_> = group
                    .par_iter()
                    .map(|(pl, key)| {
                        let lit = match from_key(key) {
                            None => Lit::Malformed,
                            Some(v) if only.is_some_and(|d| v.len() != d) => Lit::Wrong,
                            Some(v) => Lit::Vector(v),
                        };
                        (
                            snap.generation
                                .vocab
                                .id_for_rank(crate::vocab::VocabRank(*pl))
                                .0,
                            lit,
                        )
                    })
                    .collect();
                group.clear();
                let mut held = 0u64;
                for row in decoded {
                    if let Lit::Vector(v) = &row.1 {
                        held = held
                            .checked_add((v.capacity() * size_of::<f32>()) as u64)
                            .ok_or_else(overflow)?;
                    }
                    parsed.push(row);
                }
                Ok(held)
            };
            let mut group_bytes = 0u64;
            snap.generation.vocab.get_sorted_checked(
                &payloads,
                |bytes| retained.resize(&mut decode, bytes as u64),
                |pl, key| -> Result<()> {
                    check()?;
                    if super::is_vector_key(key) {
                        // Both literal formats reject lexical forms over 1 MiB.
                        let key = if key.len() > (1 << 20) + 64 {
                            &[][..]
                        } else {
                            key
                        };
                        // Include the lexical copy, parse growth and base64 scratch.
                        let extra = (key.len() as u64).checked_mul(8).ok_or_else(overflow)?;
                        group_bytes = group_bytes.checked_add(extra).ok_or_else(overflow)?;
                        retained.resize(
                            &mut payload,
                            payload_bytes
                                .checked_add(group_bytes)
                                .ok_or_else(overflow)?,
                        )?;
                        raw.push((pl, key.to_vec()));
                        if group_bytes >= 16 << 20 {
                            payload_bytes = payload_bytes
                                .checked_add(parse_group(&mut raw)?)
                                .ok_or_else(overflow)?;
                            group_bytes = 0;
                            retained.resize(&mut payload, payload_bytes)?;
                        }
                    }
                    Ok(())
                },
            )?;
            drop(decode);
            if !raw.is_empty() {
                payload_bytes = payload_bytes
                    .checked_add(parse_group(&mut raw)?)
                    .ok_or_else(overflow)?;
                retained.resize(&mut payload, payload_bytes)?;
            }
            drop(raw);
            for (i, (k, old)) in batch.iter().zip(&olds).enumerate() {
                if i % 256 == 0 {
                    check()?;
                }
                if let (Some(o), Some(x)) = (known, old) {
                    let (v, n) = o.vector(*x);
                    append(*k, v, n)?;
                    continue;
                }
                match parsed
                    .binary_search_by_key(&k[1], |(id, _)| *id)
                    .ok()
                    .map(|i| &parsed[i].1)
                {
                    Some(Lit::Vector(v)) => {
                        append(*k, v, if counting { 0.0 } else { norm(v) })?;
                    }
                    Some(Lit::Wrong) => wrong_dim += 1,
                    Some(Lit::Malformed) => {
                        malformed_rows += 1;
                        if only.is_none() && !malformed_lits.contains(&k[1]) {
                            use sparkles_budget::sizes::{table_bytes_for, table_grown};
                            let cap = malformed_lits.capacity();
                            let next = table_grown(cap, malformed_lits.len(), 1);
                            if next != cap {
                                retained.resize(
                                    &mut malformed_credit,
                                    table_bytes_for::<u64>(cap)
                                        .checked_add(table_bytes_for::<u64>(next))
                                        .ok_or_else(overflow)?
                                        as u64,
                                )?;
                                malformed_lits.reserve(1);
                                retained.resize(
                                    &mut malformed_credit,
                                    table_bytes_for::<u64>(next) as u64,
                                )?;
                            }
                            malformed_lits.insert(k[1]);
                        }
                    }
                    None => {}
                }
            }
            done += batch.len();
            let fraction = done as f32 / total.max(1) as f32;
            progress(if single {
                fraction
            } else if counting {
                fraction * 0.5
            } else {
                0.5 + fraction * 0.5
            });
            Ok(())
        };
        base.for_each_range(&snap.cache, &[p], |block, start, end| {
            for i in start..end {
                if i % 1024 == 0 {
                    check()?;
                }
                let [_, s, o, g] = block.key(i);
                keys.push([s, o, g]);
                if keys.len() == batch_rows {
                    flush(&keys)?;
                    keys.clear();
                }
            }
            Ok(())
        })?;
        if !keys.is_empty() {
            flush(&keys)?;
        }
        let malformed_lits = malformed_lits.len() as u64;
        Ok((
            if only.is_some() {
                malformed_rows
            } else {
                malformed_lits
            },
            wrong_dim,
        ))
    };
    let matching = if single {
        only.map(|_| total)
    } else if let Some(dim) = only {
        let mut count = 0usize;
        // The bounded pack already counts rows before allocating. Reuse
        // an unchanged owned segment only if every new PSO key (including
        // graph) matches and translation selected that exact frozen row.
        // Equal numeric term IDs alone prove nothing across generations.
        let mut reusable = known
            .map(|o| &o.built.segment)
            .filter(|seg| !seg.ids.is_mapped() && seg.dim == dim && seg.rows() != 0);
        let (malformed, wrong_dim) = scan(true, &mut |key, v, _| {
            if let Some(seg) = reusable
                && (seg.ids.get(count) != Some(&key) || !std::ptr::eq(seg.row(count), v))
            {
                reusable = None;
            }
            count = count.checked_add(1).ok_or_else(overflow)?;
            Ok(())
        })?;
        let bytes = (dim as u64)
            .checked_mul(4)
            .and_then(|n| n.checked_add(28))
            .and_then(|n| n.checked_mul(count as u64))
            .ok_or_else(overflow)?;
        if bytes > budget {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: budget,
                requested: bytes,
            }));
        }
        if let Some(seg) = reusable.filter(|seg| seg.rows() == count) {
            check()?;
            // Each generation owns its full credit. An old reader can
            // outlive retirement of either build, in either order.
            let held = seg.bytes().saturating_add(seg.graphs.capacity() as u64 * 8);
            let lease = retained.reserve(held)?;
            progress(1.);
            return Ok(Packed {
                reused: Some(seg.clone()),
                lease,
                by_dim: FxHashMap::default(),
                malformed,
                wrong_dim,
            });
        }
        Some(count)
    } else {
        None
    };
    let mut need = 0u64;
    let mut mandatory = 0u64;
    let mut lease = retained.reserve(0)?;
    let mut by_dim: FxHashMap<usize, Packing> = FxHashMap::default();
    // Configured builds reserve a proven upper bound. Implicit
    // multi-dimension packing grows each partition as it discovers it.
    let mut append = |k: [u64; 3], v: &[f32], norm: f32| -> Result<()> {
        let dim = v.len();
        mandatory = mandatory
            .checked_add(28 + std::mem::size_of_val(v) as u64)
            .ok_or_else(overflow)?;
        if mandatory > budget {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: budget,
                requested: mandatory,
            }));
        }
        let (ids, norms, data) = by_dim.entry(dim).or_default();
        if ids.len() == ids.capacity() {
            let old = ids.capacity();
            let next = matching.unwrap_or_else(|| old.saturating_mul(2).max(4).min(total));
            let row = (dim as u64)
                .checked_mul(4)
                .and_then(|n| n.checked_add(36))
                .ok_or_else(overflow)?;
            let peak = need
                .checked_add(row.checked_mul(next as u64).ok_or_else(overflow)?)
                .ok_or_else(overflow)?;
            let new = peak - row * old as u64;
            retained.resize(&mut lease, peak)?;
            ids.try_reserve_exact(next - old).map_err(|_| overflow())?;
            norms
                .try_reserve_exact(next - old)
                .map_err(|_| overflow())?;
            data.try_reserve_exact((next - old).checked_mul(dim).ok_or_else(overflow)?)
                .map_err(|_| overflow())?;
            need = new;
            retained.resize(&mut lease, need)?;
        }
        ids.push(k);
        norms.push(norm);
        data.extend_from_slice(v);
        Ok(())
    };
    let (malformed, wrong_dim) = scan(false, &mut append)?;
    Ok(Packed {
        reused: None,
        lease,
        by_dim: by_dim
            .into_iter()
            .map(|(d, (mut ids, mut norms, mut data))| -> Result<_> {
                check()?;
                // Settle retained credit on the compact arrays.
                ids.shrink_to_fit();
                norms.shrink_to_fit();
                data.shrink_to_fit();
                let mut graphs: Vec<u64> = ids.iter().map(|r| r[2]).collect();
                let mut steps = 0usize;
                sparkles_budget::sort_checked(&mut graphs, || {
                    steps += 1;
                    if steps.is_multiple_of(1024) {
                        check()
                    } else {
                        Ok(())
                    }
                })?;
                graphs.dedup();
                graphs.shrink_to_fit();
                Ok((
                    d,
                    Segment {
                        dim: d,
                        ids: Slice::Owned(ids),
                        norms: Slice::Owned(norms),
                        data: Slice::Owned(data),
                        graphs,
                    },
                ))
            })
            .collect::<Result<_>>()?,
        malformed,
        wrong_dim,
    })
}

/// The nodes of a graph over `seg`: the first row of each (subject, vector) run, except
/// rows a metric cannot score (zero norms under cosine).
fn nodes_of(seg: &Segment, metric: Metric, cancel: &dyn Fn() -> bool) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(seg.rows());
    for (i, &[s, o, _]) in seg.ids.iter().enumerate() {
        if i % 1024 == 1023 && cancel() {
            return None;
        }
        if i != 0 && seg.ids[i - 1][..2] == [s, o] {
            continue;
        }
        if !(metric == Metric::Cosine && seg.norms[i] == 0.0) {
            out.push(i as u32);
        }
    }
    out.shrink_to_fit();
    Some(out)
}

struct SegSpace<'a> {
    seg: &'a Segment,
    nodes: &'a [u32],
    metric: Metric,
}

impl hnsw::Space for SegSpace<'_> {
    fn len(&self) -> usize {
        self.nodes.len()
    }
    fn dist(&self, a: u32, b: u32) -> f32 {
        let (ra, rb) = (
            self.nodes[a as usize] as usize,
            self.nodes[b as usize] as usize,
        );
        graph_dist(
            self.metric,
            self.seg.row(ra),
            self.seg.norms[ra],
            self.seg.row(rb),
            self.seg.norms[rb],
        )
    }
}

/// Half-precision copies of the nodes' vectors in node order, which a graph build reads
/// instead of the segment's `f32` rows. The build is limited by memory bandwidth (a
/// node's insertion reads a few thousand rows spread over the whole segment), so half
/// the bytes per row makes it faster, and node order drops the step from node to row.
/// Under cosine the copies are of the unit vectors, so the distance is `1 − dot`. The
/// graph's distances round differently from the `f32` ones, which can only change which
/// links it keeps. Searches still read the `f32` rows, and scores never come from here.
///
/// The copy takes 2 bytes per dimension per node for as long as the build runs (768 MB
/// at 1M × 384), on top of the segment.
pub(crate) struct HalfSpace {
    dim: usize,
    metric: Metric,
    data: Vec<u16>,
}

impl HalfSpace {
    /// Maximum tolerated `max_abs / span` ratio across active dimensions for non-Cosine
    /// binary16 builds. Above 64, more than 6 of binary16's 10 mantissa bits are consumed
    /// by a common offset (leaving ≤ 16 quantization levels across the cluster spread),
    /// so building over `f32` avoids recall collapse.
    const MAX_OFFSET_RATIO: f32 = 64.0;

    /// Check whether non-Cosine data suffers severe common-offset precision loss in
    /// binary16 across a deterministic sample of up to 512 rows.
    pub(crate) fn has_severe_offset(seg: &Segment, rows: &[u32]) -> bool {
        let dim = seg.dim;
        let n = rows.len();
        if dim == 0 || n < 2 {
            return false;
        }
        let sample = n.min(512);
        let mut mins = vec![f32::INFINITY; dim];
        let mut maxs = vec![f32::NEG_INFINITY; dim];
        for s in 0..sample {
            let idx = (s as u64 * n as u64 / sample as u64) as usize;
            let row = seg.row(rows[idx] as usize);
            for (d, &x) in row.iter().enumerate() {
                if x < mins[d] {
                    mins[d] = x;
                }
                if x > maxs[d] {
                    maxs[d] = x;
                }
            }
        }
        let mut active = 0usize;
        let mut degraded = 0usize;
        for d in 0..dim {
            let span = maxs[d] - mins[d];
            if span > 0.0 && span.is_finite() {
                active += 1;
                let max_abs = mins[d].abs().max(maxs[d].abs());
                if max_abs > Self::MAX_OFFSET_RATIO * span {
                    degraded += 1;
                }
            }
        }
        active > 0 && degraded.saturating_mul(2) >= active
    }

    /// The copies of `rows` of `seg` (`None`: the CPU has no fast half-precision path,
    /// a value is beyond binary16's range for dot or euclidean, or a large common offset
    /// would destroy binary16 relative precision).
    pub(crate) fn new(seg: &Segment, rows: &[u32], metric: Metric) -> Option<HalfSpace> {
        use rayon::prelude::*;
        let dim = seg.dim;
        if !super::fast::f16_fast() || dim == 0 {
            return None;
        }
        if metric != Metric::Cosine
            && (Self::has_severe_offset(seg, rows)
                || rows
                    .par_iter()
                    .any(|&r| seg.row(r as usize).iter().any(|x| x.abs() > 65_000.0)))
        {
            return None;
        }
        Some(Self::build_unchecked(seg, rows, metric))
    }

    /// Unconditional binary16 conversion (used internally and by recall measurement tests
    /// to quantify raw f16 recall on Euclidean and offset dot-product distributions).
    fn build_unchecked(seg: &Segment, rows: &[u32], metric: Metric) -> HalfSpace {
        use rayon::prelude::*;
        let dim = seg.dim;
        let mut data = vec![0u16; rows.len() * dim];
        data.par_chunks_mut(dim).zip(rows.par_iter()).for_each_init(
            || vec![0f32; dim],
            |buf, (out, &r)| {
                let row = seg.row(r as usize);
                if metric == Metric::Cosine {
                    let n = seg.norms[r as usize];
                    for (b, x) in buf.iter_mut().zip(row) {
                        *b = x / n;
                    }
                    super::fast::to_f16(buf, out);
                } else {
                    super::fast::to_f16(row, out);
                }
            },
        );
        HalfSpace { dim, metric, data }
    }

    #[cfg(test)]
    pub(crate) fn new_raw_for_test(seg: &Segment, rows: &[u32], metric: Metric) -> HalfSpace {
        Self::build_unchecked(seg, rows, metric)
    }

    #[inline]
    fn row(&self, x: u32) -> &[u16] {
        &self.data[x as usize * self.dim..(x as usize + 1) * self.dim]
    }
}

impl hnsw::Space for HalfSpace {
    fn len(&self) -> usize {
        self.data.len() / self.dim
    }

    fn dist(&self, a: u32, b: u32) -> f32 {
        let (x, y) = (self.row(a), self.row(b));
        let d = match self.metric {
            Metric::Cosine => 1.0 - super::fast::dot_f16(x, y),
            Metric::Dot => -super::fast::dot_f16(x, y),
            Metric::Euclidean => super::fast::l2sq_f16(x, y),
        };
        if d.is_nan() { f32::INFINITY } else { d }
    }

    #[inline]
    fn prefetch(&self, a: u32) {
        #[cfg(target_arch = "x86_64")]
        {
            let row = self.row(a);
            let p = row.as_ptr().cast::<i8>();
            let bytes = row.len() * 2;
            let mut o = 0;
            while o < bytes {
                // SAFETY: a prefetch is a hint; the address is inside the row.
                unsafe {
                    std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p.add(o))
                };
                o += 64;
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = a;
    }
}

/// The rows per graph of a segment.
fn graph_rows(seg: &Segment, cancel: &dyn Fn() -> bool) -> Option<Vec<(u64, u64)>> {
    let mut counts: Vec<_> = seg.graphs.iter().map(|&g| (g, 0)).collect();
    for (i, r) in seg.ids.iter().enumerate() {
        if i % 1024 == 1023 && cancel() {
            return None;
        }
        let at = seg.graphs.binary_search(&r[2]).expect("packed graph");
        counts[at].1 += 1;
    }
    Some(counts)
}

/// How a build reports and stops, and where its file goes.
pub(crate) struct BuildCtl<'a> {
    /// memory all packed vectors and graphs may use
    pub budget: u64,
    /// build progress, 0–1
    pub progress: &'a (dyn Fn(f32) + Sync),
    pub cancel: &'a (dyn Fn() -> bool + Sync),
    /// the generation's index directory and what its files must match (persistent
    /// stores)
    pub files: Option<(PathBuf, Identity)>,
    /// read the index from its file when it fits
    pub load: bool,
    /// write the index's file after a build
    pub write: bool,
    /// build the graph one node at a time (see [`hnsw::Params::sequential`])
    pub sequential: bool,
    /// the previous generation's build of the index, to carry over
    pub carry: Option<Carry>,
    /// only carry the graph over: when there is no usable carry, or it changed too much,
    /// end with [`Outcome::Cancelled`] instead of building the graph from scratch. A
    /// compaction sets it, so its thread never runs a full build, which the background
    /// build after the switch does instead.
    pub carry_only: bool,
}

/// The previous generation's build of an index, which the new generation's build reuses:
/// its vectors instead of parsing the literals again, and its graph's links.
pub(crate) struct Carry {
    pub old: Arc<Built>,
    /// a snapshot of the previous generation, which reads the old term ids' keys
    pub snap: Arc<Snapshot>,
}

/// The share of nodes that may differ between the previous graph and the new segment
/// for the graph to be carried over (dropped old nodes and new rows, over the new
/// nodes). Past it the graph is built again.
pub(crate) const CARRY_MAX_CHANGE: f64 = 0.3;

/// The previous generation's index as a carried build reads it.
pub(crate) struct Old<'a> {
    built: &'a Built,
    graph: &'a Graph,
    live: &'a super::live::LiveState,
    /// (new subject id, new object id, old node) of every old node whose terms the new
    /// generation has, sorted
    keys: Vec<(u64, u64, u32)>,
    retained: crate::store::caches::Retained,
    translation: Option<sparkles_budget::MemoryLease>,
}

impl<'a> Old<'a> {
    /// Map old node terms to the new generation under retained credit.
    fn new(
        c: &'a Carry,
        live: &'a super::live::LiveState,
        new: &Snapshot,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Old<'a>> {
        use rayon::prelude::*;
        let graph = c.old.graph.as_deref().ok_or(Error::Cancelled)?;
        let f = graph.nodes;
        let total = f
            .checked_add(live.nodes())
            .filter(|&n| n < u32::MAX as usize)
            .ok_or_else(|| Error::invalid("too many carried HNSW nodes"))?;
        let retained = new.cache.retained.clone();
        let translation =
            retained.reserve(crate::algo::memory::bytes::<(u64, u64, u32)>(total)?)?;
        let tr = |id: u64| -> Option<u64> {
            match Id(id).tag() {
                Tag::Vocab | Tag::Delta => c
                    .snap
                    .key(Id(id))
                    .and_then(|k| new.lookup_key(&k))
                    .map(|i| i.0),
                _ => Some(id),
            }
        };
        // Indexed collection writes a single admitted array. Filtering
        // during parallel collection would allocate per-worker chunks.
        let mut keys = Vec::with_capacity(total);
        let stopped = std::sync::atomic::AtomicBool::new(false);
        (0..total as u32)
            .into_par_iter()
            .map(|x| {
                if stopped.load(Ordering::Relaxed) || (x.is_multiple_of(4096) && cancel()) {
                    stopped.store(true, Ordering::Relaxed);
                    return (0, 0, NONE);
                }
                let (s, o) = if (x as usize) < f {
                    let [s, o, _] = c.old.segment.ids[c.old.node_rows[x as usize] as usize];
                    (s, o)
                } else {
                    live.key(x)
                };
                tr(s).zip(tr(o)).map_or((0, 0, NONE), |(s, o)| (s, o, x))
            })
            .collect_into_vec(&mut keys);
        if stopped.load(Ordering::Relaxed) || cancel() {
            return Err(Error::Cancelled);
        }
        keys.retain(|k| k.2 != NONE);
        keys.par_sort_unstable();
        Ok(Old {
            retained,
            translation,
            built: &c.old,
            graph,
            live,
            keys,
        })
    }

    /// The old node of the pair (s, o) of new ids.
    fn find(&self, s: u64, o: u64) -> Option<u32> {
        let i = self.keys.partition_point(|k| (k.0, k.1) < (s, o));
        self.keys
            .get(i)
            .filter(|k| (k.0, k.1) == (s, o))
            .map(|k| k.2)
    }

    /// The vector and norm of old node `x`.
    fn vector(&self, x: u32) -> (&[f32], f32) {
        if (x as usize) < self.graph.nodes {
            let r = self.built.node_rows[x as usize] as usize;
            (self.built.segment.row(r), self.built.segment.norms[r])
        } else {
            self.live.vector(x)
        }
    }

    fn nodes(&self) -> usize {
        self.graph.nodes + self.live.nodes()
    }

    fn level(&self, frozen: &[u8], x: u32) -> u8 {
        if (x as usize) < self.graph.nodes {
            frozen[x as usize]
        } else {
            self.live.level(x) as u8
        }
    }
}

/// Which old node each new node continues, which new node each old one became, and the
/// new nodes that continue none.
struct CarryMap {
    old_of_new: Vec<u32>,
    new_of_old: Vec<u32>,
    fresh: Vec<u32>,
    _credit: Option<sparkles_budget::MemoryLease>,
}

/// A node with no counterpart in a [`CarryMap`].
const NONE: u32 = u32::MAX;

/// Map the nodes of the new segment to `old`'s, or `None` when more than
/// [`CARRY_MAX_CHANGE`] of the nodes differ and the graph is built again instead.
fn carry_map(
    seg: &Segment,
    nodes: &[u32],
    old: &Old<'_>,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<CarryMap>> {
    let n = nodes.len();
    let slots = n
        .checked_mul(2)
        .and_then(|n| n.checked_add(old.nodes()))
        .ok_or_else(|| Error::invalid("carry map size overflow"))?;
    let credit = old
        .retained
        .reserve(crate::algo::memory::bytes::<u32>(slots)?)?;
    let mut fresh = Vec::with_capacity(n);
    let mut dropped = old.nodes();
    let mut old_of_new = vec![NONE; n];
    let mut new_of_old = vec![NONE; old.nodes()];
    for (j, &r) in nodes.iter().enumerate() {
        if j.is_multiple_of(1024) && cancel() {
            return Err(Error::Cancelled);
        }
        let [s, o, _] = seg.ids[r as usize];
        if let Some(x) = old.find(s, o)
            && new_of_old[x as usize] == NONE
        {
            old_of_new[j] = x;
            new_of_old[x as usize] = j as u32;
            dropped -= 1;
        } else {
            fresh.push(j as u32);
        }
    }
    if n == 0 || (fresh.len() + dropped) as f64 > CARRY_MAX_CHANGE * n as f64 {
        return Ok(None);
    }
    Ok(Some(CarryMap {
        old_of_new,
        new_of_old,
        fresh,
        _credit: credit,
    }))
}

/// Whether the previous generation's delta at `c.snap` changed so many of `c.old`'s
/// nodes that a carry would be declined, estimated from the delta alone before anything
/// is packed: the inserted rows the live layer `live` does not hold count as new nodes,
/// and the deleted rows as dropped ones. Rows of other dimensions or in several graphs
/// count too, so the estimate can only overstate the change.
fn carry_declined_early(c: &Carry, live: &super::live::LiveState) -> bool {
    let (Some(g), Some(p)) = (&c.old.graph, super::live::pred_in(&c.old, &c.snap)) else {
        return false;
    };
    let pi = Perm::Pso.index();
    let (lo, hi) = ([p, 0, 0, 0], [p, u64::MAX, u64::MAX, u64::MAX]);
    let dropped = c.snap.delta.del[pi].count_between(&lo, &hi);
    let fresh = c.snap.delta.ins[pi]
        .range(lo..=hi)
        .filter(|k| !live.seen(k[1], k[2]))
        .count();
    let n = (g.nodes + live.nodes() + fresh).saturating_sub(dropped);
    (fresh + dropped) as f64 > CARRY_MAX_CHANGE * n as f64
}

/// The graph over `nodes` of the new segment, carried over from `old`: each old node
/// whose pair is still a row becomes the node of that row with its level, and its links
/// map through. A node that lost neighbours (rows deleted since) has its links chosen
/// again by the heuristic from the surviving ones and the neighbours of the lost ones,
/// as Algorithm 4 repairs on insert. The new rows are then inserted. `map` comes from
/// [`carry_map`]. `Err(())` when cancelled.
fn carry_graph(
    nodes: &[u32],
    space: &dyn hnsw::Space,
    params: &hnsw::Params,
    old: &Old<'_>,
    map: CarryMap,
    ctl: &hnsw::Ctl<'_>,
    workers: &hnsw::Workers,
) -> std::result::Result<Graph, ()> {
    let n = nodes.len();
    let CarryMap {
        old_of_new,
        new_of_old,
        fresh,
        _credit,
    } = map;
    let frozen_levels = old.graph.levels();
    let levels: Vec<u8> = (0..n)
        .map(|j| match old_of_new[j] {
            NONE => hnsw::level_of(j as u32, params) as u8,
            x => old.level(&frozen_levels, x),
        })
        .collect();
    let b = hnsw::Builder::new(space, params, levels.clone());
    let view = super::live::View {
        graph: old.graph,
        live: old.live,
    };
    let map = |y: u32| Some(new_of_old[y as usize]).filter(|&m| m != NONE);
    workers
        .try_for_each(n, |_, i| {
            if i.is_multiple_of(64) && (ctl.cancel)() {
                return None;
            }
            let j = i as u32;
            let x = old_of_new[i];
            if x == NONE {
                return Some(());
            }
            let mut links = Vec::new();
            for l in 0..=levels[j as usize] as usize {
                links.clear();
                hnsw::Layers::links(&view, l, x, &mut links);
                let mapped: Vec<u32> = links.iter().filter_map(|&y| map(y)).collect();
                if mapped.len() == links.len() {
                    b.seed(l, j, &mapped);
                    continue;
                }
                // repair: the survivors and the lost neighbours' neighbours
                let mut cand: rustc_hash::FxHashSet<u32> = mapped.iter().copied().collect();
                let mut two = Vec::new();
                for &y in links.iter().filter(|&&y| map(y).is_none()) {
                    two.clear();
                    hnsw::Layers::links(&view, l, y, &mut two);
                    cand.extend(two.iter().filter_map(|&z| map(z)).filter(|&m| m != j));
                }
                let mut c: Vec<hnsw::Near> = cand
                    .into_iter()
                    .map(|m| hnsw::Near(space.dist(j, m), m))
                    .collect();
                c.sort_unstable();
                b.seed(l, j, &hnsw::select(space, &c, params.cap(l)));
            }
            Some(())
        })
        .ok_or(())?;
    let entry = hnsw::Layers::entry(&view)
        .and_then(|(e, _)| map(e))
        .or_else(|| {
            (0..n as u32)
                .filter(|&j| old_of_new[j as usize] != NONE)
                .max_by_key(|&j| (levels[j as usize], std::cmp::Reverse(j)))
        });
    if let Some(e) = entry {
        b.set_entry(e);
    }
    if !b.insert_all_with(&fresh, ctl, workers) {
        return Err(());
    }
    Ok(b.freeze())
}

/// How a build ended.
pub(crate) enum Outcome {
    Ready(Arc<Built>),
    /// the index would exceed the memory budget (the message says by how much)
    OverBudget(String),
    /// superseded by a newer build, a generation switch or a drop
    Cancelled,
}

/// The seed of every graph build (builds are reproducible).
pub(crate) const SEED: u64 = 0x5eed_5eed;

/// Build index `name` for `snap`'s generation from its base: read it from its file when
/// `ctl.load` and the file fits, else pack the predicate's vectors, publish them through
/// `partial` (searches can use the packed rows while the graph is built), build the
/// graph, and write the file.
pub(crate) fn build_index(
    snap: &Snapshot,
    name: &str,
    cfg: &VectorIndexConfig,
    ctl: &BuildCtl<'_>,
    partial: &dyn Fn(Arc<Built>),
) -> Result<Outcome> {
    let t0 = std::time::Instant::now();
    let pred = snap.lookup_iri(&cfg.predicate).map(|i| i.0);
    let gv = &snap.generation.vectors;
    let cancelled = || (ctl.cancel)();
    let mut publish = ctl.write;
    if let (Some((dir, ident)), true) = (&ctl.files, ctl.load) {
        let path = persist::file_of(dir, name);
        // Pin the exact inode we inspect. A concurrent publication may
        // retire its companion while the hot file is being validated.
        let mut loaded = Mapped::file(&path).and_then(|file| {
            let result = read_open_file(&path, &file, ident, name, cfg, pred);
            if result.is_err() && publish {
                publish = gv
                    .with_files(|| {
                        if cancelled() {
                            return false;
                        }
                        let (Ok(old), Ok(now)) = (
                            same_file::Handle::from_file(file),
                            same_file::Handle::from_path(&path),
                        ) else {
                            return false;
                        };
                        if old != now {
                            return false;
                        }
                        persist::remove(dir, Some(name));
                        true
                    })
                    .unwrap_or(false);
            }
            result
        });
        if ctl.write && !publish {
            if cancelled() {
                return Ok(Outcome::Cancelled);
            }
            // A still-current request can reuse the winner. If it is
            // incompatible, build in memory without replacing its files.
            loaded = read_file(&path, ident, name, cfg, pred);
        }
        match loaded {
            Ok(mut b) => {
                let used = gv.used_bytes_without(name, pred);
                let resident = b.bytes();
                if used.saturating_add(resident) > ctl.budget {
                    // Mapped `.spkv` files retain their full mmap across every slice; refuse
                    // the over-budget mapping outright instead of dropping `g.quant` while
                    // leaving its pages mapped.
                    drop(b);
                    return Ok(Outcome::OverBudget(format!(
                        "index {name} needs {resident} bytes; {} of {} bytes are free (--vector-memory-mb)",
                        ctl.budget.saturating_sub(used),
                        ctl.budget
                    )));
                }
                if let Err(e) =
                    attach_quant(&mut b, used, ctl.budget, ctl.cancel, &snap.cache.retained)
                {
                    return Ok(match e {
                        Error::Cancelled => Outcome::Cancelled,
                        e => Outcome::OverBudget(e.to_string()),
                    });
                }
                if cancelled() {
                    return Ok(Outcome::Cancelled);
                }
                let used_now = gv.used_bytes_without(name, pred);
                if used_now.saturating_add(b.bytes()) > ctl.budget {
                    drop_separate_heap_quant(&mut b);
                }
                if used_now.saturating_add(b.bytes()) > ctl.budget {
                    let resident = b.bytes();
                    drop(b);
                    return Ok(Outcome::OverBudget(format!(
                        "index {name} needs {resident} bytes; {} of {} bytes are free (--vector-memory-mb)",
                        ctl.budget.saturating_sub(used_now),
                        ctl.budget
                    )));
                }
                gv.result_cache().trim_to(
                    ctl.budget
                        .saturating_sub(used_now.saturating_add(b.bytes())),
                );
                if let Err(e) = snap.cache.retained.resize(&mut b.lease.lock(), b.bytes()) {
                    return Ok(Outcome::OverBudget(e.to_string()));
                }
                return Ok(Outcome::Ready(Arc::new(b)));
            }
            Err(Problem::Missing) => {}
            Err(p) => {
                tracing::warn!(
                    target: "sparkles::vector::index",
                    "vector index file {}: {p}; it is built again",
                    path.display()
                );
            }
        }
    }
    let hnsw_share = if cfg.hnsw.is_some() { 0.3 } else { 1.0 };
    // the previous generation's build, when its graph was built with these settings
    let carry = ctl.carry.as_ref().filter(|c| {
        c.old.graph.is_some()
            && !c.old.hnsw_pending
            && c.old.config.build_hash() == cfg.build_hash()
            && pred.is_some()
    });
    // a copy of its live layer, so the old generation's inserts go on meanwhile
    let old_live = carry.map(|c| c.old.live.read().clone());
    // a compaction that changed too much leaves the build to the background at once,
    // without mapping the old nodes or packing the vectors
    if ctl.carry_only
        && let (Some(c), Some(l)) = (carry, &old_live)
        && carry_declined_early(c, l)
    {
        return Ok(Outcome::Cancelled);
    }
    let mut old = match (carry, &old_live) {
        (Some(c), Some(l)) => match Old::new(c, l, snap, ctl.cancel) {
            Ok(o) => Some(o),
            Err(Error::Cancelled) => return Ok(Outcome::Cancelled),
            Err(e) => return Ok(Outcome::OverBudget(e.to_string())),
        },
        _ => None,
    };
    // nothing to carry over: the vectors would be packed only to be dropped
    if ctl.carry_only && (old.is_none() || cfg.hnsw.is_none()) {
        return Ok(Outcome::Cancelled);
    }
    let (segment, skipped, mut lease) = match pred {
        None => (
            Arc::new(Segment {
                dim: cfg.dimension,
                ..Default::default()
            }),
            VectorSkipped::default(),
            None,
        ),
        Some(p) => {
            let mut packed = match pack(
                snap,
                p,
                Some(cfg.dimension),
                &|f| (ctl.progress)(f * hnsw_share),
                &|| {
                    if cancelled() {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                old.as_ref(),
                ctl.budget,
            ) {
                Ok(x) => x,
                Err(Error::Cancelled) => return Ok(Outcome::Cancelled),
                Err(e @ Error::BudgetExceeded(_)) => return Ok(Outcome::OverBudget(e.to_string())),
                Err(e) => return Err(e),
            };
            let seg = packed.reused.unwrap_or_else(|| {
                Arc::new(packed.by_dim.remove(&cfg.dimension).unwrap_or(Segment {
                    dim: cfg.dimension,
                    ..Default::default()
                }))
            });
            let zero = seg.norms.iter().filter(|&&n| n == 0.0).count() as u64;
            (
                seg,
                VectorSkipped {
                    malformed: packed.malformed,
                    wrong_dimension: packed.wrong_dim,
                    zero_norm: zero,
                },
                packed.lease,
            )
        }
    };
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    let nodes = match cfg.hnsw {
        Some(_) => {
            if segment.rows() >= u32::MAX as usize {
                return Ok(Outcome::OverBudget(
                    "too many vector rows for HNSW node ids".into(),
                ));
            }
            let node_peak = segment
                .bytes()
                .saturating_add((segment.graphs.capacity() as u64).saturating_mul(8))
                .saturating_add((segment.rows() as u64).saturating_mul(8));
            if let Err(e) = snap.cache.retained.resize(&mut lease, node_peak) {
                return Ok(Outcome::OverBudget(e.to_string()));
            }
            let Some(rows) = nodes_of(&segment, cfg.metric, &cancelled) else {
                return Ok(Outcome::Cancelled);
            };
            rows
        }
        None => Vec::new(),
    };
    let graph_estimate = cfg.hnsw.map_or(0, |h| {
        nodes.len() as u64 * ((2 * h.m as u64 + 1) * 4 + 4) * 11 / 10
    });
    let need = segment.bytes()
        + graph_estimate
        + (segment.graphs.capacity() as u64 * 8)
        + (segment.graphs.len() as u64 * 16);
    let used = gv.used_bytes_without(name, pred);
    gv.result_cache()
        .trim_to(ctl.budget.saturating_sub(used.saturating_add(need)));
    if used.checked_add(need).is_none_or(|n| n > ctl.budget) {
        return Ok(Outcome::OverBudget(format!(
            "index {name} needs {need} bytes; {} of {} bytes are free (--vector-memory-mb)",
            ctl.budget.saturating_sub(used),
            ctl.budget
        )));
    }
    if let Err(e) = snap.cache.retained.resize(&mut lease, need) {
        return Ok(Outcome::OverBudget(e.to_string()));
    }
    let Some(counts) = graph_rows(&segment, &cancelled) else {
        return Ok(Outcome::Cancelled);
    };
    let graph_rows = Arc::new(counts);
    // A partial publication can outlive a refused or cancelled graph
    // build. Only its packed segment should keep credit after that exit.
    struct PartialCredit {
        lease: Arc<Mutex<Option<sparkles_budget::MemoryLease>>>,
        bytes: Option<u64>,
    }
    impl Drop for PartialCredit {
        fn drop(&mut self) {
            if let Some(bytes) = self.bytes
                && let Some(lease) = self.lease.lock().as_mut()
            {
                let excess = lease.bytes().saturating_sub(bytes);
                lease.shrink(excess).expect("return unused build credit");
            }
        }
    }
    let mut credit = PartialCredit {
        lease: Arc::new(Mutex::new(lease)),
        bytes: None,
    };
    let mut built = Built {
        lease: credit.lease.clone(),
        build_id: next_build_id(),
        name: name.to_string(),
        config: cfg.clone(),
        pred,
        segment: segment.clone(),
        graph: None,
        node_rows: Arc::new(Slice::Owned(Vec::new())),
        graph_rows,
        skipped,
        built_ms: 0.0,
        opened: false,
        file_bytes: 0,
        hot_bytes: 0,
        hnsw_pending: cfg.hnsw.is_some(),
        live: Default::default(),
        carried: false,
        membership: Default::default(),
    };
    if let Some(h) = cfg.hnsw {
        credit.bytes = Some(built.bytes());
        partial(Arc::new(clone_meta(&built)));
        let seg_space = SegSpace {
            seg: &segment,
            nodes: &nodes,
            metric: cfg.metric,
        };
        // which old node each node continues, decided before the half-precision copy so
        // a declined carry on a compaction's thread makes no copy; a carry this
        // generation declined before is not tried again
        let map = match &old {
            Some(o) if !gv.carry_declined(name) => match carry_map(&segment, &nodes, o, &cancelled)
            {
                Err(Error::Cancelled) => return Ok(Outcome::Cancelled),
                Err(e) => return Ok(Outcome::OverBudget(e.to_string())),
                Ok(Some(m)) => Some(m),
                Ok(None) => {
                    gv.decline_carry(name);
                    None
                }
            },
            _ => None,
        };
        if let Some(o) = &mut old {
            o.keys = Vec::new();
            o.translation = None;
        }
        if ctl.carry_only && map.is_none() {
            // the background build after the switch builds the graph
            return Ok(Outcome::Cancelled);
        }
        // the half-precision copy only when it fits in the budget beside the index and
        // the builder's link distances, one `f32` per link slot, which the build holds
        // while it runs and which take about as much as the graph's links
        let half_bytes = (nodes.len() as u64)
            .checked_mul(segment.dim as u64)
            .and_then(|n| n.checked_mul(2))
            .unwrap_or(u64::MAX);
        let dist_bytes = graph_estimate;
        let workers = if ctl.sequential || nodes.len() <= 512 {
            1
        } else {
            rayon::current_num_threads().min(nodes.len() - 512)
        };
        let Some(scratch) = (nodes.len() as u64)
            .checked_mul(16)
            .and_then(|n| n.checked_add(dist_bytes))
        else {
            return Ok(Outcome::OverBudget("HNSW scratch size overflow".into()));
        };
        let _builder = match snap.cache.retained.reserve(scratch) {
            Ok(lease) => lease,
            Err(e) => return Ok(Outcome::OverBudget(e.to_string())),
        };
        let workers = match hnsw::Workers::reserve(
            &snap.cache.retained,
            nodes.len(),
            h.ef_construction,
            h.m,
            workers,
            0,
        ) {
            Ok(w) => w,
            Err(bytes) => {
                return Ok(Outcome::OverBudget(format!(
                    "HNSW needs {bytes} bytes for one construction worker"
                )));
            }
        };
        let half_credit = used
            .checked_add(need)
            .and_then(|n| n.checked_add(dist_bytes))
            .and_then(|n| n.checked_add(half_bytes))
            .filter(|&n| n <= ctl.budget)
            .and_then(|_| snap.cache.retained.reserve(half_bytes).ok());
        let half = half_credit
            .as_ref()
            .and_then(|_| HalfSpace::new(&segment, &nodes, cfg.metric));
        let space: &dyn hnsw::Space = match &half {
            Some(h) => h,
            None => &seg_space,
        };
        let n = nodes.len().max(1);
        let progress =
            |d: usize| (ctl.progress)(hnsw_share + (1.0 - hnsw_share) * d as f32 / n as f32);
        let params = hnsw::Params {
            m: h.m,
            ef_construction: h.ef_construction,
            seed: SEED,
            sequential: ctl.sequential,
        };
        let hctl = hnsw::Ctl {
            progress: &progress,
            cancel: &cancelled,
        };
        let stopped = || {
            if workers.refused() > 0 {
                Outcome::OverBudget(format!(
                    "HNSW frontier needs {} more bytes",
                    workers.refused()
                ))
            } else {
                Outcome::Cancelled
            }
        };
        let carried = match (&old, map) {
            (Some(o), Some(map)) => {
                match carry_graph(&nodes, space, &params, o, map, &hctl, &workers) {
                    Ok(g) => Some(g),
                    Err(()) => return Ok(stopped()),
                }
            }
            _ => None,
        };
        built.carried = carried.is_some();
        let g = match carried {
            Some(g) => g,
            None => match Graph::build_with(space, &params, &hctl, &workers) {
                Some(g) => g,
                None => return Ok(stopped()),
            },
        };
        drop(half);
        drop(half_credit);
        drop(workers);
        drop(_builder);
        drop(old);
        drop(old_live);
        built.live = Arc::new(super::live::Live::new(g.nodes, segment.dim));
        built.graph = Some(Arc::new(g));
        built.node_rows = Arc::new(Slice::Owned(nodes));
        built.hnsw_pending = false;
        if let Err(e) = attach_quant(
            &mut built,
            used,
            ctl.budget,
            ctl.cancel,
            &snap.cache.retained,
        ) {
            return Ok(match e {
                Error::Cancelled => Outcome::Cancelled,
                e => Outcome::OverBudget(e.to_string()),
            });
        }
    }
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    built.built_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if let (Some((dir, ident)), true) = (&ctl.files, publish) {
        let path = persist::file_of(dir, name);
        enum WriteStep {
            Written(Box<Built>),
            Cancelled,
            Failed(String),
        }
        let step = gv.with_files(|| {
            if cancelled() {
                return WriteStep::Cancelled;
            }
            if let Err(we) = write_file(&path, ident, &built) {
                if we.published {
                    // `rename` already published `path`, then `sync_dir` failed. Clean up
                    // this attempt's unsynced publication inside `with_files`.
                    persist::remove(dir, Some(name));
                    return if cancelled() {
                        WriteStep::Cancelled
                    } else {
                        WriteStep::Failed(we.err.to_string())
                    };
                }
                // `write_file` failed before renaming its temp file into place: do NOT
                // unlink any pre-existing file at `path`.
                return if cancelled() {
                    WriteStep::Cancelled
                } else {
                    WriteStep::Failed(we.err.to_string())
                };
            }
            // From this point on, `path` is this attempt's published file.
            if cancelled() {
                persist::remove(dir, Some(name));
                return WriteStep::Cancelled;
            }
            match read_file(&path, ident, name, cfg, pred) {
                Ok(b) => {
                    if cancelled() {
                        persist::remove(dir, Some(name));
                        WriteStep::Cancelled
                    } else {
                        WriteStep::Written(Box::new(b))
                    }
                }
                Err(p) => {
                    persist::remove(dir, Some(name));
                    WriteStep::Failed(p.to_string())
                }
            }
        });
        match step {
            Some(WriteStep::Written(mut b)) => {
                // Keep in-memory quantization tables that are not persisted in `.spkv`
                // (SQ8, or the optional SQ8 rescore table attached to a mapped BQ table).
                if let (Some(src), Some(dst)) = (
                    built.graph.as_ref().and_then(|g| g.quant.clone()),
                    b.graph.as_mut().and_then(Arc::get_mut),
                ) {
                    if dst.quant.is_none() {
                        dst.quant = Some(src);
                    } else if let (QuantTable::Bq(src_bq), Some(QuantTable::Bq(dst_bq))) =
                        (src.as_ref(), dst.quant.as_mut().and_then(Arc::get_mut))
                    {
                        dst_bq.set_sq8(src_bq.sq8_arc());
                    }
                }
                b.opened = false;
                b.built_ms = built.built_ms;
                b.carried = built.carried;
                let used_now = gv.used_bytes_without(name, pred);
                if used_now.saturating_add(b.bytes()) > ctl.budget {
                    // Drop any separately allocated heap quant table first (leaving the
                    // mapped `.spkv` payload intact) if that brings the mapping in budget.
                    drop_separate_heap_quant(&mut b);
                }
                if used_now.saturating_add(b.bytes()) > ctl.budget {
                    let resident = b.bytes();
                    drop(b);
                    return Ok(Outcome::OverBudget(format!(
                        "index {name} needs {resident} bytes; {} of {} bytes are free (--vector-memory-mb)",
                        ctl.budget.saturating_sub(used_now),
                        ctl.budget
                    )));
                }
                gv.result_cache().trim_to(
                    ctl.budget
                        .saturating_sub(used_now.saturating_add(b.bytes())),
                );
                if let Err(e) = admit_reopened_mapping(&built, &b, &snap.cache.retained) {
                    return Ok(Outcome::OverBudget(e.to_string()));
                }
                return Ok(Outcome::Ready(Arc::from(b)));
            }
            Some(WriteStep::Cancelled) => return Ok(Outcome::Cancelled),
            Some(WriteStep::Failed(e)) => tracing::warn!(
                target: "sparkles::vector::index",
                "cannot write vector index file {}: {e}; the index stays in memory",
                path.display()
            ),
            None => {
                if cancelled() {
                    return Ok(Outcome::Cancelled);
                }
            }
        }
    }
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    let used_now = gv.used_bytes_without(name, pred);
    if used_now.saturating_add(built.bytes()) > ctl.budget {
        drop_separate_heap_quant(&mut built);
    }
    if used_now.saturating_add(built.bytes()) > ctl.budget {
        let resident = built.bytes();
        return Ok(Outcome::OverBudget(format!(
            "index {name} needs {resident} bytes; {} of {} bytes are free (--vector-memory-mb)",
            ctl.budget.saturating_sub(used_now),
            ctl.budget
        )));
    }
    gv.result_cache().trim_to(
        ctl.budget
            .saturating_sub(used_now.saturating_add(built.bytes())),
    );
    if let Err(e) = snap
        .cache
        .retained
        .resize(&mut built.lease.lock(), built.bytes())
    {
        return Ok(Outcome::OverBudget(e.to_string()));
    }
    credit.bytes = None;
    Ok(Outcome::Ready(Arc::new(built)))
}

/// Admit the mapping while the owned graph still backs the shared SQ8
/// table. A refusal must leave the original lease intact until that graph
/// drops, even when the mapping is discarded first.
fn admit_reopened_mapping(
    built: &Built,
    mapped: &Built,
    retained: &crate::store::caches::Retained,
) -> Result<()> {
    let resident = mapped.bytes();
    let shared = mapped
        .graph
        .as_ref()
        .and_then(|g| g.quant.as_deref())
        .map_or(0, QuantTable::heap_bytes);
    let mut source = built.lease.lock();
    let Some(lease) = source.as_ref().filter(|_| shared != 0) else {
        return retained.resize(&mut mapped.lease.lock(), resident);
    };
    // Grow by the incremental cost, then split off the full mapping.
    // The owned graph keeps all non-shared credit for partial readers.
    let peak = lease
        .bytes()
        .checked_sub(shared)
        .and_then(|owned| owned.checked_add(resident))
        .ok_or_else(|| Error::invalid("invalid shared quantization credit"))?;
    retained.resize(&mut source, peak)?;
    *mapped.lease.lock() = source
        .as_mut()
        .map(|lease| lease.split(resident))
        .transpose()
        .map_err(|e| Error::invalid(e.to_string()))?;
    Ok(())
}

/// Drop any separately heap-allocated quantization table on `b` (an SQ8 table, a mapped
/// BQ table's optional SQ8 rescore table, or any unmapped quant table), leaving mapped
/// `.spkv` payload sections intact.
fn drop_separate_heap_quant(b: &mut Built) {
    let Some(g) = b.graph.as_mut().and_then(Arc::get_mut) else {
        return;
    };
    let drop_whole = match g.quant.as_deref() {
        Some(QuantTable::Sq8(t)) => !t.codes.is_mapped(),
        Some(QuantTable::F16(t)) => !t.is_mapped(),
        Some(QuantTable::Pq(t)) => !t.is_mapped(),
        Some(QuantTable::Bq(t)) => !t.is_mapped(),
        None => false,
    };
    if drop_whole {
        g.quant = None;
    } else if let Some(QuantTable::Bq(bq)) = g.quant.as_mut().and_then(Arc::get_mut) {
        bq.set_sq8(None);
    }
}

/// Attach or complete the configured quantization table on `b`'s graph when it fits in
/// `budget`. Fresh and mapped graphs use the same retained lease for the
/// base, transient build peak and final table.
fn attach_quant(
    b: &mut Built,
    used_without: u64,
    budget: u64,
    cancel: &(dyn Fn() -> bool + Sync),
    retained: &crate::store::caches::Retained,
) -> Result<()> {
    let resident = b.bytes();
    let admit = |extra: u64| {
        let total = resident
            .checked_add(extra)
            .ok_or_else(|| Error::invalid("quantization size overflow"))?;
        retained.resize(&mut b.lease.lock(), total)
    };
    admit(0)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    if b.graph.is_none() {
        return Ok(());
    }
    // If `.spkv` v2 already mapped a BQ table and `sq8_rescore` is enabled, attach its
    // optional in-memory SQ8 rescore table within budget.
    if let Quantization::Bq {
        sq8_rescore: true, ..
    } = b.config.quantization
        && let Some(g) = b.graph.as_ref()
        && let Some(QuantTable::Bq(bq)) = g.quant.as_deref()
    {
        if bq.sq8().is_some() || b.segment.dim < super::quant::MIN_DIM || b.node_rows.is_empty() {
            return Ok(());
        }
        let Some(sq8_est) = Sq8Table::estimated_bytes(b.node_rows.len(), b.segment.dim) else {
            return Ok(());
        };
        if used_without
            .saturating_add(b.bytes())
            .saturating_add(sq8_est)
            > budget
        {
            return Ok(());
        }
        admit(sq8_est)?;
        return match Sq8Table::build(&b.segment, &b.node_rows, b.config.metric, cancel) {
            Sq8Build::Ready(table) => {
                if let Some(g) = b.graph.as_mut().and_then(Arc::get_mut)
                    && let Some(QuantTable::Bq(bq)) = g.quant.as_mut().and_then(Arc::get_mut)
                {
                    bq.set_sq8(Some(Arc::new(table)));
                }
                Ok(())
            }
            Sq8Build::Ineligible => Ok(()),
            Sq8Build::Cancelled => Err(Error::Cancelled),
        };
    }
    if b.graph.as_ref().is_some_and(|g| g.quant.is_some()) {
        return Ok(());
    }
    match QuantTable::build(
        b.config.quantization,
        &b.segment,
        &b.node_rows,
        b.config.metric,
        used_without.saturating_add(b.bytes()),
        budget,
        cancel,
        &admit,
    ) {
        QuantBuild::OverBudget(e) => Err(e),
        QuantBuild::Ready(table) => {
            if let Some(g) = b.graph.as_mut().and_then(Arc::get_mut) {
                g.quant = Some(Arc::new(table));
            }
            Ok(())
        }
        QuantBuild::None => Ok(()),
        QuantBuild::Cancelled => Err(Error::Cancelled),
    }
}

/// A copy of `b` sharing its parts.
fn clone_meta(b: &Built) -> Built {
    Built {
        lease: b.lease.clone(),
        build_id: b.build_id,
        name: b.name.clone(),
        config: b.config.clone(),
        pred: b.pred,
        segment: b.segment.clone(),
        graph: b.graph.clone(),
        node_rows: b.node_rows.clone(),
        graph_rows: b.graph_rows.clone(),
        skipped: b.skipped,
        built_ms: b.built_ms,
        opened: b.opened,
        file_bytes: b.file_bytes,
        hot_bytes: b.hot_bytes,
        hnsw_pending: b.hnsw_pending,
        live: b.live.clone(),
        carried: b.carried,
        membership: Default::default(),
    }
}

impl Built {
    /// The same build with another configuration of equal [`build_hash`] (a new
    /// `efSearch`, `rerankK` or exact threshold).
    ///
    /// [`build_hash`]: VectorIndexConfig::build_hash
    pub(crate) fn reconfigured(&self, cfg: &VectorIndexConfig) -> Built {
        Built {
            build_id: next_build_id(),
            config: cfg.clone(),
            ..clone_meta(self)
        }
    }
}

/// Words of the meta section before the rows per graph.
const META_WORDS: usize = 10;

fn write_file(
    path: &std::path::Path,
    ident: &Identity,
    b: &Built,
) -> std::result::Result<(), persist::WriteError> {
    write_layout(path, ident, b, b.segment.data.len() >= (1 << 18))
}

fn write_layout(
    path: &std::path::Path,
    ident: &Identity,
    b: &Built,
    allow_split: bool,
) -> std::result::Result<(), persist::WriteError> {
    let seg = &b.segment;
    let g = b.graph.as_deref();
    let mut meta: Vec<u64> = vec![
        seg.dim as u64,
        b.skipped.malformed,
        b.skipped.wrong_dimension,
        b.skipped.zero_norm,
        b.pred.unwrap_or(u64::MAX),
        g.is_some() as u64,
        g.map_or(0, |g| g.m as u64),
        g.map_or(0, |g| g.entry as u64),
        g.map_or(0, |g| g.top as u64),
        g.map_or(0, |g| g.nodes as u64),
    ];
    meta.push(b.graph_rows.len() as u64);
    for (gid, n) in b.graph_rows.iter() {
        meta.extend([*gid, *n]);
    }
    let mut quant_meta: Vec<u64> = Vec::new();
    // Keep small indexes single-file. For larger quantized indexes the graph
    // and codes stay hot while the raw rows are demand-paged for exact
    // scans and read with positional I/O during ANN reranking.
    let split = allow_split && g.is_some_and(|g| g.quant.is_some());
    let digest = if split {
        Some(
            persist::publish_raw(path, &seg.data).map_err(|err| persist::WriteError {
                err,
                published: false,
            })?,
        )
    } else {
        None
    };
    let persist_quant = g
        .and_then(|g| g.quant.as_deref())
        .filter(|q| split || q.persists_in_spkv());
    if let Some(q) = persist_quant {
        match q {
            QuantTable::F16(f16) => {
                quant_meta.extend([QUANT_TAG_F16, f16.dim() as u64, f16.nodes() as u64]);
            }
            QuantTable::Bq(bq) => {
                quant_meta.extend([
                    QUANT_TAG_BQ,
                    bq.dim() as u64,
                    bq.nodes() as u64,
                    bq.words() as u64,
                ]);
            }
            QuantTable::Pq(pq) => {
                quant_meta.extend([
                    QUANT_TAG_PQ,
                    pq.dim() as u64,
                    pq.nodes() as u64,
                    pq.subspaces() as u64,
                    pq.k_centroids() as u64,
                    pq.bits() as u64,
                ]);
            }
            QuantTable::Sq8(t) => quant_meta.extend(t.metadata()),
        }
    }
    let mut sections = vec![
        Out::of(&meta),
        Out::of(&seg.ids),
        Out::of(&seg.norms),
        match &digest {
            Some(hash) => Out::of(hash),
            None => Out::of(&seg.data),
        },
    ];
    if let Some(g) = g {
        sections.push(Out::of(&b.node_rows));
        sections.push(Out::of(&g.level0));
        for (ns, ls) in &g.upper {
            sections.push(Out::of(ns));
            sections.push(Out::of(ls));
        }
    }
    let result = if let Some(q) = persist_quant {
        sections.push(Out::of(&quant_meta));
        match q {
            QuantTable::F16(f16) => {
                sections.push(Out::of(f16.codes_slice()));
            }
            QuantTable::Bq(bq) => {
                sections.push(Out::of(bq.means_slice()));
                sections.push(Out::of(bq.codes_slice()));
            }
            QuantTable::Pq(pq) => {
                sections.push(Out::of(pq.centroids_slice()));
                sections.push(Out::of(pq.codes_slice()));
            }
            QuantTable::Sq8(t) => {
                sections.push(Out::of(&t.codes));
                sections.push(Out::of(&t.params));
            }
        }
        persist::write_version_status(
            path,
            if split {
                FILE_VERSION_V3
            } else {
                FILE_VERSION_V2
            },
            ident,
            seg.rows() as u64,
            &sections,
        )
    } else {
        persist::write_version_status(path, FILE_VERSION_V1, ident, seg.rows() as u64, &sections)
    };
    if let Err(e) = result {
        if !e.published
            && let Some(hash) = &digest
        {
            persist::discard_unpublished_raw(path, hash);
        }
        return Err(e);
    }
    persist::retire_raw(path, digest.as_ref());
    Ok(())
}

fn read_file(
    path: &std::path::Path,
    ident: &Identity,
    name: &str,
    cfg: &VectorIndexConfig,
    pred: Option<u64>,
) -> std::result::Result<Built, Problem> {
    read_open_file(path, &Mapped::file(path)?, ident, name, cfg, pred)
}

fn read_open_file(
    path: &std::path::Path,
    file: &std::fs::File,
    ident: &Identity,
    name: &str,
    cfg: &VectorIndexConfig,
    pred: Option<u64>,
) -> std::result::Result<Built, Problem> {
    let bad = |m: &str| Problem::Unusable(m.to_string());
    let mut f = Mapped::open_file(path, file, Some(ident), false)?;
    let meta: Slice<u64> = f.slice(0).ok_or_else(|| bad("bad meta section"))?;
    if meta.len() < META_WORDS + 1 {
        return Err(bad("short meta section"));
    }
    let dim = usize::try_from(meta[0]).map_err(|_| bad("bad dimension"))?;
    let file_pred = (meta[4] != u64::MAX).then_some(meta[4]);
    if dim != cfg.dimension || file_pred != pred {
        return Err(bad("built for another predicate or dimension"));
    }
    let ngraphs = usize::try_from(meta[META_WORDS]).map_err(|_| bad("bad meta section"))?;
    let expected_meta = ngraphs
        .checked_mul(2)
        .and_then(|n| n.checked_add(META_WORDS + 1))
        .ok_or_else(|| bad("bad meta section"))?;
    if meta.len() != expected_meta {
        return Err(bad("bad meta section"));
    }
    let mut graph_rows: Vec<(u64, u64)> = (0..ngraphs)
        .map(|i| (meta[META_WORDS + 1 + 2 * i], meta[META_WORDS + 2 + 2 * i]))
        .collect();
    graph_rows.shrink_to_fit();
    let mut graphs: Vec<u64> = graph_rows.iter().map(|&(g, _)| g).collect();
    graphs.shrink_to_fit();
    let rows = usize::try_from(f.rows).map_err(|_| bad("bad row count"))?;
    let expected_data = rows
        .checked_mul(dim)
        .ok_or_else(|| bad("data size overflow"))?;
    let seg = Segment {
        dim,
        ids: f.slice(1).ok_or_else(|| bad("bad ids section"))?,
        norms: f.slice(2).ok_or_else(|| bad("bad norms section"))?,
        data: f
            .raw
            .take()
            .or_else(|| f.slice(3))
            .ok_or_else(|| bad("bad data section"))?,
        graphs,
    };
    if seg.ids.len() != rows || seg.norms.len() != rows || seg.data.len() != expected_data {
        return Err(bad("sections disagree with the row count"));
    }
    if meta[5] > 1 {
        return Err(bad("bad graph flag"));
    }
    let has_graph = meta[5] == 1;
    if (f.version == FILE_VERSION_V3 && !has_graph) || has_graph != cfg.hnsw.is_some() {
        return Err(bad("built with another graph setting"));
    }
    let (graph, node_rows) = if has_graph {
        let h = cfg
            .hnsw
            .ok_or_else(|| bad("built with another graph setting"))?;
        let m = usize::try_from(meta[6]).map_err(|_| bad("bad graph m"))?;
        let entry = u32::try_from(meta[7]).map_err(|_| bad("bad graph entry"))?;
        let top = usize::try_from(meta[8]).map_err(|_| bad("bad graph top"))?;
        let nodes = usize::try_from(meta[9]).map_err(|_| bad("bad graph nodes"))?;
        if m != h.m
            || !(2..=super::config::MAX_M).contains(&m)
            || top > hnsw::MAX_LEVEL
            || nodes > rows
        {
            return Err(bad("bad graph metadata"));
        }
        let base_sections = top
            .checked_mul(2)
            .and_then(|n| n.checked_add(6))
            .ok_or_else(|| bad("bad graph sections"))?;
        if f.version == FILE_VERSION_V1 && f.sections() != base_sections {
            return Err(bad("bad graph sections"));
        }
        if f.sections() < base_sections {
            return Err(bad("bad graph sections"));
        }
        let node_rows: Slice<u32> = f.slice(4).ok_or_else(|| bad("bad node section"))?;
        if node_rows.len() != nodes || node_rows.iter().any(|&r| r as usize >= rows) {
            return Err(bad("bad node section"));
        }
        let mut upper = Vec::with_capacity(top);
        for l in 0..top {
            upper.push((
                f.slice(6 + 2 * l).ok_or_else(|| bad("bad graph layer"))?,
                f.slice(7 + 2 * l).ok_or_else(|| bad("bad graph layer"))?,
            ));
        }
        if f.version == FILE_VERSION_V3 && f.sections() == base_sections {
            return Err(bad("missing v3 quantization payload"));
        }
        let quant = if f.version == FILE_VERSION_V3 && matches!(cfg.quantization, Quantization::Sq8)
        {
            if f.sections() != base_sections + 3 {
                return Err(bad("bad SQ8 sections"));
            }
            let meta = f
                .slice::<u64>(base_sections)
                .ok_or_else(|| bad("bad SQ8 metadata"))?;
            let codes = f
                .slice(base_sections + 1)
                .ok_or_else(|| bad("bad SQ8 codes"))?;
            let params = f
                .slice(base_sections + 2)
                .ok_or_else(|| bad("bad SQ8 parameters"))?;
            let sq8 = Sq8Table::from_mapped(dim, nodes, cfg.metric, &meta, codes, params)
                .ok_or_else(|| bad("invalid SQ8 quantization payload"))?;
            Some(Arc::new(QuantTable::Sq8(sq8)))
        } else if f.version >= FILE_VERSION_V2 && f.sections() > base_sections {
            let qmeta: Slice<u64> = f
                .slice(base_sections)
                .ok_or_else(|| bad("bad quantization meta section"))?;
            let Some(&tag) = qmeta.first() else {
                return Err(bad("empty quantization meta section"));
            };
            let table = match tag {
                QUANT_TAG_F16 => {
                    if qmeta.len() != 3 || f.sections() != base_sections + 2 {
                        return Err(bad("bad f16 quantization sections"));
                    }
                    if !matches!(cfg.quantization, Quantization::F16) {
                        return Err(bad("built for another quantization mode"));
                    }
                    let qdim = usize::try_from(qmeta[1]).map_err(|_| bad("bad f16 dim"))?;
                    let qnodes = usize::try_from(qmeta[2]).map_err(|_| bad("bad f16 nodes"))?;
                    if qdim != dim || qnodes != nodes {
                        return Err(bad("f16 quantization dimensions disagree"));
                    }
                    // Enforce the same non-Cosine severe-offset eligibility guard on mapped
                    // reopen that `F16Table::build` enforces on fresh builds.
                    if cfg.metric != Metric::Cosine
                        && HalfSpace::has_severe_offset(&seg, &node_rows)
                    {
                        return Err(bad("f16 quantization ineligible for severe-offset data"));
                    }
                    let codes: Slice<u16> = f
                        .slice(base_sections + 1)
                        .ok_or_else(|| bad("bad f16 codes section"))?;
                    QuantTable::F16(
                        F16Table::from_mapped(qdim, qnodes, cfg.metric, codes)
                            .ok_or_else(|| bad("invalid f16 quantization payload"))?,
                    )
                }
                QUANT_TAG_BQ => {
                    if qmeta.len() != 4 || f.sections() != base_sections + 3 {
                        return Err(bad("bad bq quantization sections"));
                    }
                    if !matches!(cfg.quantization, Quantization::Bq { .. }) {
                        return Err(bad("built for another quantization mode"));
                    }
                    let qdim = usize::try_from(qmeta[1]).map_err(|_| bad("bad bq dim"))?;
                    let qnodes = usize::try_from(qmeta[2]).map_err(|_| bad("bad bq nodes"))?;
                    let words = usize::try_from(qmeta[3]).map_err(|_| bad("bad bq words"))?;
                    if qdim != dim || qnodes != nodes {
                        return Err(bad("bq quantization dimensions disagree"));
                    }
                    let means: Slice<f32> = f
                        .slice(base_sections + 1)
                        .ok_or_else(|| bad("bad bq means section"))?;
                    let codes: Slice<u64> = f
                        .slice(base_sections + 2)
                        .ok_or_else(|| bad("bad bq codes section"))?;
                    QuantTable::Bq(
                        BqTable::from_mapped(qdim, qnodes, words, cfg.metric, means, codes)
                            .ok_or_else(|| bad("invalid bq quantization payload"))?,
                    )
                }
                QUANT_TAG_PQ => {
                    if qmeta.len() != 6 || f.sections() != base_sections + 3 {
                        return Err(bad("bad pq quantization sections"));
                    }
                    let Quantization::Pq {
                        subspaces, bits, ..
                    } = cfg.quantization
                    else {
                        return Err(bad("built for another quantization mode"));
                    };
                    let qdim = usize::try_from(qmeta[1]).map_err(|_| bad("bad pq dim"))?;
                    let qnodes = usize::try_from(qmeta[2]).map_err(|_| bad("bad pq nodes"))?;
                    let qm = usize::try_from(qmeta[3]).map_err(|_| bad("bad pq subspaces"))?;
                    let qk = usize::try_from(qmeta[4]).map_err(|_| bad("bad pq centroids"))?;
                    let qbits = u8::try_from(qmeta[5]).map_err(|_| bad("bad pq bits"))?;
                    if qdim != dim
                        || qnodes != nodes
                        || nodes == 0
                        || qm != PqTable::resolve_subspaces(dim, subspaces)
                        || qbits != bits
                        || qbits == 0
                        || qbits > 8
                        || qk != (1usize << qbits).min(nodes)
                    {
                        return Err(bad("pq quantization parameters disagree"));
                    }
                    let centroids: Slice<f32> = f
                        .slice(base_sections + 1)
                        .ok_or_else(|| bad("bad pq centroids section"))?;
                    let codes: Slice<u8> = f
                        .slice(base_sections + 2)
                        .ok_or_else(|| bad("bad pq codes section"))?;
                    QuantTable::Pq(
                        PqTable::from_mapped(
                            qdim, qnodes, qm, qk, qbits, cfg.metric, centroids, codes,
                        )
                        .ok_or_else(|| bad("invalid pq quantization payload"))?,
                    )
                }
                other => {
                    return Err(Problem::Unusable(format!(
                        "unknown quantization tag {other}"
                    )));
                }
            };
            Some(Arc::new(table))
        } else if f.sections() != base_sections {
            return Err(bad("unexpected trailing sections"));
        } else {
            None
        };
        let g = Graph {
            m,
            entry,
            top,
            nodes,
            level0: f.slice(5).ok_or_else(|| bad("bad graph layer"))?,
            upper,
            quant,
        };
        if !g.check() {
            return Err(bad("damaged graph"));
        }
        (Some(Arc::new(g)), node_rows)
    } else {
        if f.sections() != 4 {
            return Err(bad("unexpected sections"));
        }
        (None, Slice::Owned(Vec::new()))
    };
    let zero = seg.norms.iter().filter(|&&n| n == 0.0).count() as u64;
    let live = Arc::new(super::live::Live::new(
        graph.as_ref().map_or(0, |g| g.nodes),
        dim,
    ));
    let file_bytes = if seg.data.cold() {
        f.file_len()
            .saturating_add(std::mem::size_of_val(&*seg.data) as u64)
    } else {
        f.file_len()
    };
    Ok(Built {
        lease: Default::default(),
        build_id: next_build_id(),
        name: name.to_string(),
        config: cfg.clone(),
        pred,
        segment: Arc::new(seg),
        graph,
        node_rows: Arc::new(node_rows),
        graph_rows: Arc::new(graph_rows),
        skipped: VectorSkipped {
            malformed: meta[1],
            wrong_dimension: meta[2],
            zero_norm: meta[3].max(zero),
        },
        built_ms: 0.0,
        opened: true,
        file_bytes,
        hot_bytes: f.file_len(),
        hnsw_pending: false,
        live,
        carried: false,
        membership: Default::default(),
    })
}

/// Check a generation's vector index files (`sparkles check`): every `*.spkv` must open,
/// with its data checksum when `full`. Returns (file name, problem) per bad file.
pub fn check_files(gen_dir: &std::path::Path, full: bool) -> Vec<(String, String)> {
    let dir = persist::dir_of(gen_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == persist::EXT)
            && let Err(problem) = Mapped::open(&p, None, full)
        {
            out.push((
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                problem.to_string(),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use crate::vector::HnswConfig;
    use oxrdfio::RdfFormat;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The dimension a configuration without one takes comes from the live head: a
    /// vector inserted since the last compaction counts, and a deleted base vector
    /// does not.
    #[test]
    fn vector_first_dimension_reads_the_merged_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let lit = |v: &[f32]| {
            format!(
                "\"{}\"^^<urn:x-sparkles:vector>",
                crate::vector::canonical(v)
            )
        };
        let run_update = |u: &str| {
            crate::sparql::update::update(&store, u, &crate::sparql::QueryOptions::default())
                .unwrap();
        };
        let dim = |store: &Store| first_dimension(&store.snapshot(), "urn:emb").unwrap();
        assert_eq!(dim(&store), None);
        // a literal that is no vector is skipped
        run_update("INSERT DATA { <urn:t> <urn:emb> \"text\" }");
        assert_eq!(dim(&store), None);
        // an insert that no compaction has folded into the base
        let three = lit(&[1.0, 2.0, 3.0]);
        run_update(&format!("INSERT DATA {{ <urn:a> <urn:emb> {three} }}"));
        assert_eq!(dim(&store), Some(3));
        store.compact().unwrap();
        assert_eq!(dim(&store), Some(3));
        // the base vector is deleted and another dimension inserted, uncompacted
        let two = lit(&[1.0, 2.0]);
        run_update(&format!(
            "DELETE DATA {{ <urn:a> <urn:emb> {three} }} ; INSERT DATA {{ <urn:b> <urn:emb> {two} }}"
        ));
        assert_eq!(dim(&store), Some(2));
        // with every vector deleted, the base row alone gives no dimension
        run_update(&format!("DELETE DATA {{ <urn:b> <urn:emb> {two} }}"));
        assert_eq!(dim(&store), None);
    }

    fn review_fixture(n: usize, dim: usize, wrong: usize) -> (Store, VectorIndexConfig) {
        let store = Store::in_memory(StoreOptions::default());
        let mut nt = String::new();
        let value = crate::vector::canonical(&vec![1.0; dim]);
        for i in 0..n + wrong {
            let lit = if i < n { &value[..] } else { "[1,2]" };
            nt.push_str(&format!(
                "<urn:s:{i}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let cfg = VectorIndexConfig {
            quantization: Quantization::F32,
            hnsw: Some(HnswConfig {
                m: 12,
                ef_construction: 48,
                ef_search: 16,
            }),
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        (store, cfg)
    }

    fn review_ctl() -> BuildCtl<'static> {
        BuildCtl {
            budget: 128 << 20,
            progress: &|_| {},
            cancel: &|| false,
            files: None,
            load: false,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        }
    }

    #[test]
    fn review_configured_pack_fits_one_payload_plus_batch() {
        let (store, mut cfg) = review_fixture(4097, 512, 5000);
        cfg.hnsw = None;
        let pool =
            crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 10 << 20).unwrap();
        store.bind_bulk_pool(&pool);
        let snap = store.snapshot();
        let result = build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap();
        let Outcome::Ready(b) = result else {
            panic!("one matching payload and batch should fit")
        };
        assert_eq!(b.segment.rows(), 4097);
        assert_eq!(b.skipped.wrong_dimension, 5000);
        assert_eq!(b.segment.data.heap_bytes(), 4097 * 512 * 4);
    }

    #[test]
    fn review_parallel_build_scales_to_available_credit() {
        let (store, cfg) = review_fixture(2048, 32, 0);
        let pool =
            crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 1_050_000).unwrap();
        store.bind_bulk_pool(&pool);
        let snap = store.snapshot();
        let threads = rayon::ThreadPoolBuilder::new()
            .num_threads(16)
            .build()
            .unwrap();
        let ctl = BuildCtl {
            sequential: false,
            ..review_ctl()
        };
        let held = Mutex::new(None);
        let result = threads
            .install(|| {
                build_index(&snap, "emb", &cfg, &ctl, &|_| {
                    // Leave 280 KiB for graph scratch, enough for the fixed
                    // arrays and one worker but too little for two.
                    let free = 1_050_000 - pool.domain_stats().retained_reserved;
                    *held.lock() =
                        Some(pool.retained_parent().reserve(free - (280 << 10)).unwrap());
                })
            })
            .unwrap();
        let Outcome::Ready(b) = result else {
            panic!("the graph and a smaller worker group fit")
        };
        assert_eq!(b.graph.as_ref().unwrap().nodes, 2048);
        assert!(b.graph.as_ref().unwrap().check());
        assert_eq!(b.lease.lock().as_ref().unwrap().bytes(), b.bytes());
    }

    fn split_fixture() -> (crate::store::Store, VectorIndexConfig, Arc<Built>, Identity) {
        let (store, mut cfg) = review_fixture(128, 2048, 0);
        cfg.quantization = Quantization::Sq8;
        let Outcome::Ready(built) =
            build_index(&store.snapshot(), "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("owned graph")
        };
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 128,
            terms: 128,
        };
        (store, cfg, built, ident)
    }

    #[test]
    fn superseded_loader_does_not_unlink_the_new_publication() {
        let (store, cfg, built, ident) = split_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = persist::file_of(dir.path(), "emb");
        let snap = store.snapshot();
        for cancel in [false, true] {
            write_file(&path, &ident, &built).unwrap();
            // Replace the hot file and retire its raw rows exactly between
            // the loader's two opens. Exercise both identity and cancellation.
            let replacement = path.clone();
            let writer = snap.clone();
            let graph = built.clone();
            let superseded = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let signal = superseded.clone();
            persist::BEFORE_RAW_OPEN.set(Some(Box::new(move || {
                writer
                    .generation
                    .vectors
                    .with_files(|| {
                        write_layout(&replacement, &ident, &graph, false).unwrap();
                        signal.store(cancel, std::sync::atomic::Ordering::Release);
                    })
                    .unwrap();
            })));
            let load = BuildCtl {
                cancel: &|| superseded.load(std::sync::atomic::Ordering::Acquire),
                files: Some((dir.path().to_owned(), ident)),
                load: true,
                write: true,
                ..review_ctl()
            };
            let result = build_index(&snap, "emb", &cfg, &load, &|_| {}).unwrap();
            if cancel {
                assert!(matches!(result, Outcome::Cancelled));
            } else {
                assert!(matches!(result, Outcome::Ready(b) if b.opened && !b.segment.data.cold()));
            }
            let winner = read_file(&path, &ident, "emb", &cfg, built.pred).unwrap();
            assert!(!winner.segment.data.cold());
        }
    }

    #[test]
    fn failed_hot_publish_discards_only_unreferenced_companions() {
        let (_store, cfg, built, ident) = split_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = persist::file_of(dir.path(), "emb");
        let tmp = path.with_extension("spkv.tmp");
        let count = || {
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "raw"))
                .count()
        };
        // Block creation of the hot temporary file after publishing raw.
        std::fs::create_dir(&tmp).unwrap();
        assert!(!write_file(&path, &ident, &built).unwrap_err().published);
        assert_eq!(count(), 0);
        std::fs::remove_dir(&tmp).unwrap();
        write_file(&path, &ident, &built).unwrap();
        std::fs::create_dir(&tmp).unwrap();
        assert!(!write_file(&path, &ident, &built).unwrap_err().published);
        assert_eq!(count(), 1);
        read_file(&path, &ident, "emb", &cfg, built.pred).unwrap();
        let extra = persist::publish_raw(&path, &[1.0, 2.0]).unwrap();
        persist::discard_unpublished_raw(&path, &extra);
        assert_eq!(count(), 1);
        read_file(&path, &ident, "emb", &cfg, built.pred).unwrap();
        std::fs::remove_file(&path).unwrap();
        persist::remove(dir.path(), Some("emb"));
        assert_eq!(count(), 0);
    }

    #[test]
    fn spkv_v3_pins_exact_rows_and_rejects_missing_or_mixed_companions() {
        let (_store, cfg, built, ident) = split_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = persist::file_of(dir.path(), "emb");
        write_file(&path, &ident, &built).unwrap();
        let mapped = read_file(&path, &ident, "emb", &cfg, built.pred).unwrap();
        assert_eq!(
            Mapped::open(&path, Some(&ident), true).unwrap().version,
            FILE_VERSION_V3
        );
        let seg = &mapped.segment;
        assert!(seg.data.cold());
        assert_eq!(mapped.hot_bytes, path.metadata().unwrap().len());
        assert!(mapped.hot_bytes < 1 << 20);
        assert!(mapped.bytes() < 1 << 20);
        let Some(QuantTable::Sq8(sq)) = mapped.graph.as_ref().unwrap().quant.as_deref() else {
            panic!("missing SQ8")
        };
        assert!(sq.codes.is_mapped() && sq.params.is_mapped());
        let raw = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|s| s == "raw"))
            .unwrap();
        assert_eq!(
            mapped.file_bytes,
            mapped.hot_bytes + raw.metadata().unwrap().len()
        );
        std::fs::remove_file(&raw).unwrap();
        assert!(read_file(&path, &ident, "emb", &cfg, built.pred).is_err());
        std::fs::write(&raw, vec![0u8; 1 << 20]).unwrap();
        assert!(read_file(&path, &ident, "emb", &cfg, built.pred).is_err());
        assert_eq!(
            seg.data
                .read_row(seg.dim, seg.dim, &mut vec![0.0; seg.dim])
                .unwrap(),
            built.segment.row(1)
        );
        assert_eq!(seg.row(1), built.segment.row(1));
        persist::remove(dir.path(), Some("emb"));
        assert!(!raw.exists());
        assert_eq!(seg.row(1), built.segment.row(1));
    }

    #[test]
    fn refused_mapping_keeps_sq8_credit_with_owned_graph() {
        let (store, mut cfg) = review_fixture(64, 128, 0);
        cfg.quantization = Quantization::Sq8;
        let cap = 4 << 20;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, cap).unwrap();
        store.bind_bulk_pool(&pool);
        let snap = store.snapshot();
        let Outcome::Ready(built) =
            build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("owned graph")
        };
        let owned = built.bytes();
        let dir = tempfile::tempdir().unwrap();
        let path = persist::file_of(dir.path(), "emb");
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 64,
            terms: 64,
        };
        write_file(&path, &ident, &built).unwrap_or_else(|_| panic!("write SQ8 fixture"));
        let mut mapped = read_file(&path, &ident, "emb", &cfg, built.pred).unwrap();
        let incremental = mapped.bytes();
        let table = built.graph.as_ref().unwrap().quant.as_ref().unwrap();
        assert!(matches!(table.as_ref(), QuantTable::Sq8(_)));
        Arc::get_mut(mapped.graph.as_mut().unwrap()).unwrap().quant = Some(table.clone());

        let table = Arc::downgrade(table);
        // Leave the mapping one byte short and reproduce the failure exit
        // order. The owned graph must still cover the table after unmapping.
        let free = cap - pool.domain_stats().retained_reserved;
        let _held = pool
            .retained_parent()
            .reserve(free - incremental + 1)
            .unwrap();
        let before = pool.domain_stats().retained_reserved;
        assert!(matches!(
            admit_reopened_mapping(&built, &mapped, &snap.cache.retained),
            Err(Error::BudgetExceeded(_))
        ));
        drop(mapped);
        assert_eq!(table.strong_count(), 1);
        assert_eq!(built.lease.lock().as_ref().unwrap().bytes(), owned);
        assert_eq!(pool.domain_stats().retained_reserved, before);
        drop(built);
        assert_eq!(table.strong_count(), 0);
        assert_eq!(pool.domain_stats().retained_reserved, before - owned);
    }

    #[test]
    fn review_r2_reopened_mapping_reuses_sq8_credit() {
        let (store, mut cfg) = review_fixture(256, 512, 0);
        cfg.quantization = Quantization::Sq8;
        cfg.hnsw.as_mut().unwrap().m = 4;
        let snap = store.snapshot();
        let dir = tempfile::tempdir().unwrap();
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 256,
            terms: 256,
        };
        let path = persist::file_of(dir.path(), "emb");
        // Size the tight pool for both graphs and exactly one shared SQ8 table.
        let Outcome::Ready(probe) =
            build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("probe build")
        };
        write_file(&path, &ident, &probe).unwrap_or_else(|_| panic!("write probe"));
        let mapping = read_file(&path, &ident, "emb", &cfg, probe.pred).unwrap();
        let shared = probe
            .graph
            .as_ref()
            .unwrap()
            .quant
            .as_ref()
            .unwrap()
            .heap_bytes();
        assert!(shared > 0);
        let peak = probe.bytes() + mapping.bytes();
        let resident = mapping.bytes() + shared;
        drop(mapping);
        drop(probe);
        let cap = 16 << 20;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, cap).unwrap();
        store.bind_bulk_pool(&pool);
        let held = Mutex::new(None);
        let partial = Mutex::new(None);
        let ctl = BuildCtl {
            files: Some((dir.path().to_path_buf(), ident)),
            write: true,
            ..review_ctl()
        };
        let result = build_index(&snap, "emb", &cfg, &ctl, &|b| {
            let baseline =
                pool.domain_stats().retained_reserved - b.lease.lock().as_ref().unwrap().bytes();
            *held.lock() = Some(
                pool.retained_parent()
                    .reserve(cap - peak - baseline)
                    .unwrap(),
            );
            *partial.lock() = Some(b);
        })
        .unwrap();
        let Outcome::Ready(b) = result else {
            panic!("shared SQ8 charged twice")
        };
        assert!(b.mapped());
        assert_eq!(b.bytes(), resident);
        assert_eq!(b.lease.lock().as_ref().unwrap().bytes(), resident);
        let pin = partial.into_inner().unwrap();
        assert_eq!(pin.lease.lock().as_ref().unwrap().bytes(), pin.bytes());
        let total = pool.domain_stats().retained_reserved;
        drop(pin);
        assert!(pool.domain_stats().retained_reserved < total);
        let total = pool.domain_stats().retained_reserved;
        drop(b);
        assert_eq!(pool.domain_stats().retained_reserved, total - resident);
    }

    #[test]
    fn review_sq8_refuses_before_allocating_and_releases_credit() {
        use super::super::quant::SQ8_ALLOCATIONS;
        let (store, mut cfg) = review_fixture(1024, 512, 0);
        cfg.quantization = Quantization::Sq8;
        cfg.hnsw.as_mut().unwrap().m = 4;
        let cap = 16 << 20;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, cap).unwrap();
        store.bind_bulk_pool(&pool);
        let snap = store.snapshot();
        let busy = Mutex::new(None);
        let before = SQ8_ALLOCATIONS.get();
        let partial = Mutex::new(None);
        let result = build_index(&snap, "emb", &cfg, &review_ctl(), &|b| {
            *partial.lock() = Some(b);
            let free = cap - pool.domain_stats().retained_reserved;
            *busy.lock() = Some(pool.retained_parent().reserve(free - (256 << 10)).unwrap());
        })
        .unwrap();
        assert!(matches!(result, Outcome::OverBudget(_)));
        assert_eq!(
            SQ8_ALLOCATIONS.get(),
            before,
            "SQ8 arrays allocated before admission"
        );
        let pending = partial.into_inner().unwrap();
        assert_eq!(
            pending.lease.lock().as_ref().unwrap().bytes(),
            pending.bytes()
        );
        drop(pending);
        drop(busy);
        let baseline = pool.domain_stats().retained_reserved;
        let Outcome::Ready(b) = build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("retry")
        };
        assert_eq!(SQ8_ALLOCATIONS.get(), before + 1);
        assert_eq!(b.lease.lock().as_ref().unwrap().bytes(), b.bytes());
        let dir = tempfile::tempdir().unwrap();
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 1024,
            terms: 1024,
        };
        let path = persist::file_of(dir.path(), "emb");
        write_file(&path, &ident, &b).unwrap_or_else(|_| panic!("write SQ8 fixture"));
        let mapped = read_file(&path, &ident, "emb", &cfg, b.pred).unwrap();
        // v3 maps the SQ8 payload. Reopening fits with exactly the hot
        // resident bytes free, and fails with a single byte less.
        assert!(mapped.segment.data.cold());
        let hot = mapped.bytes();
        drop(mapped);
        let current = BuildCtl {
            files: Some((dir.path().to_path_buf(), ident)),
            load: true,
            ..review_ctl()
        };
        let free = cap - pool.domain_stats().retained_reserved;
        let held = pool.retained_parent().reserve(free - hot).unwrap();
        let last = pool.retained_parent().reserve(1).unwrap();
        assert!(matches!(
            build_index(&snap, "emb", &cfg, &current, &|_| {}).unwrap(),
            Outcome::OverBudget(_)
        ));
        drop(last);
        let Outcome::Ready(reopened) = build_index(&snap, "emb", &cfg, &current, &|_| {}).unwrap()
        else {
            panic!("v3 reopen at the hot budget")
        };
        assert_eq!(SQ8_ALLOCATIONS.get(), before + 1);
        assert_eq!(reopened.bytes(), hot);
        drop(reopened);
        drop(held);
        // v1 needs a separate heap allocation on reopen. Preserve the
        // original refusal and allocation-counter check on that layout.
        write_layout(&path, &ident, &b, false).unwrap();
        let mapped = read_file(&path, &ident, "emb", &cfg, b.pred).unwrap();
        assert!(!mapped.segment.data.cold());
        let resident = mapped.bytes();
        drop(mapped);
        let available = cap - pool.domain_stats().retained_reserved;
        let held = pool
            .retained_parent()
            .reserve(available - resident)
            .unwrap();
        let ctl = BuildCtl {
            files: Some((dir.path().to_path_buf(), ident)),
            load: true,
            ..review_ctl()
        };
        assert!(matches!(
            build_index(&snap, "emb", &cfg, &ctl, &|_| {}).unwrap(),
            Outcome::OverBudget(_)
        ));
        assert_eq!(SQ8_ALLOCATIONS.get(), before + 1);
        assert_eq!(pool.domain_stats().retained_reserved, cap - resident);
        drop(held);
        drop(b);
        assert_eq!(pool.domain_stats().retained_reserved, baseline);
    }

    #[test]
    fn bounded_carry_shares_identical_owned_segment_and_pays_for_both_builds() {
        let (store, cfg) = review_fixture(64, 16, 3);
        let pool =
            crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 8 << 20).unwrap();
        store.bind_bulk_pool(&pool);
        let snap = store.snapshot();
        let Outcome::Ready(old) = build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("initial build")
        };
        let (other, _) = review_fixture(64, 16, 3);
        other.bind_bulk_pool(&pool);
        let next = other.snapshot();
        let mut ctl = review_ctl();
        ctl.carry = Some(Carry {
            old: old.clone(),
            snap,
        });
        let Outcome::Ready(new) = build_index(&next, "emb", &cfg, &ctl, &|_| {}).unwrap() else {
            panic!("carried build")
        };
        assert!(Arc::ptr_eq(&old.segment, &new.segment));
        assert_eq!(new.skipped.wrong_dimension, 3);
        assert_ne!(new.build_id, old.build_id);
        assert!(!Arc::ptr_eq(&old.live, &new.live));
        for b in [&old, &new] {
            assert_eq!(b.lease.lock().as_ref().unwrap().bytes(), b.bytes());
        }
        ctl.budget = new.segment.bytes() - 1;
        assert!(matches!(
            build_index(&next, "emb", &cfg, &ctl, &|_| {}).unwrap(),
            Outcome::OverBudget(_)
        ));
        drop(ctl);
        drop(old);
        assert_eq!(new.segment.row(0), &[1.; 16]);
    }

    #[test]
    fn review_carry_maps_reserve_before_translation_and_remapping() {
        let (store, cfg) = review_fixture(128, 16, 0);
        let snap = store.snapshot();
        let Outcome::Ready(b) = build_index(&snap, "emb", &cfg, &review_ctl(), &|_| {}).unwrap()
        else {
            panic!("initial build")
        };
        let carry = Carry {
            old: b.clone(),
            snap: snap.clone(),
        };
        let live = b.live.read().clone();
        let cap = 64 << 10;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, cap).unwrap();
        store.bind_bulk_pool(&pool);
        let held = pool.retained_parent().reserve(cap).unwrap();
        assert!(
            matches!(
                Old::new(&carry, &live, &snap, &|| false),
                Err(Error::BudgetExceeded(_))
            ),
            "translation ignored exhausted pool"
        );
        drop(held);
        let old = Old::new(&carry, &live, &snap, &|| false).unwrap();
        let translated = pool.domain_stats().retained_reserved;
        assert!(translated >= 128 * size_of::<(u64, u64, u32)>() as u64);
        let held = pool.retained_parent().reserve(cap - translated).unwrap();
        assert!(
            matches!(
                carry_map(&b.segment, &b.node_rows, &old, &|| false),
                Err(Error::BudgetExceeded(_))
            ),
            "node maps ignored exhausted pool"
        );
        drop(held);
        let map = carry_map(&b.segment, &b.node_rows, &old, &|| false)
            .unwrap()
            .unwrap();
        assert!(pool.domain_stats().retained_reserved >= translated + 2 * 128 * 4);
        drop(map);
        assert_eq!(pool.domain_stats().retained_reserved, translated);
        drop(old);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }

    #[test]
    fn retained_in_memory_index_compacts_rejected_rows_and_counts_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                vector_files: false,
                ..Default::default()
            },
        )
        .unwrap();
        let mut data = String::new();
        for i in 0..512 {
            let v = if i < 2 {
                &[1., 2.][..]
            } else {
                &[1., 2., 3.][..]
            };
            data.push_str(&format!(
                r#"<urn:s{i}> <urn:emb> "{}"^^<urn:x-sparkles:vector> <urn:g{i}> .
"#,
                crate::vector::canonical(v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pool =
            crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 1 << 20).unwrap();
        store.bind_bulk_pool(&pool);
        let cfg = VectorIndexConfig {
            hnsw: None,
            ..VectorIndexConfig::new("urn:emb", 2)
        };
        let ctl = BuildCtl {
            budget: 1 << 20,
            progress: &|_| {},
            cancel: &|| false,
            files: None,
            load: false,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let Outcome::Ready(b) = build_index(&snap, "test", &cfg, &ctl, &|_| {}).unwrap() else {
            panic!("expected an in-memory index")
        };
        assert_eq!(b.segment.rows(), 2);
        assert_eq!(b.graph_rows.len(), 2);
        let Slice::Owned(data) = &b.segment.data else {
            panic!("expected owned data")
        };
        assert_eq!(data.capacity(), 4);
        assert_eq!(b.bytes(), 72 + b.graph_meta_bytes());
        assert_eq!(b.lease.lock().as_ref().unwrap().bytes(), b.bytes());
    }

    #[test]
    fn retained_vector_packing_refuses_before_publication_and_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        store
            .load(&[Source::from_bytes(
                format!(
                    "<urn:s> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                    crate::vector::canonical(&[1.0, 2.0])
                )
                .into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let p = snap.lookup_iri("urn:emb").unwrap().0;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 4096).unwrap();
        store.bind_bulk_pool(&pool);
        // Decoded index columns also have retained credit. Warm them first
        // so the cancellation check isolates temporary packing allocations.
        snap.perm(Perm::Pso)
            .for_each_range(&snap.cache, &[p], |block, start, _| {
                assert_eq!(block.key(start)[0], p);
                Ok(())
            })
            .unwrap();
        let baseline = pool.domain_stats().retained_reserved;
        let calls = AtomicUsize::new(0);
        assert!(matches!(
            snap.generation
                .vectors
                .predicate_checked(&snap, p, u64::MAX, &|| {
                    if calls.fetch_add(1, Ordering::Relaxed) >= 1 {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                }),
            Err(Error::Cancelled)
        ));
        assert!(snap.generation.vectors.status().is_empty());
        assert_eq!(pool.domain_stats().retained_reserved, baseline);
        let busy = pool.retained_parent().reserve(4096 - baseline).unwrap();
        assert!(matches!(
            snap.generation.vectors.predicate(&snap, p, u64::MAX),
            Err(Error::BudgetExceeded(_))
        ));
        drop(busy);
        let vectors = snap
            .generation
            .vectors
            .predicate(&snap, p, u64::MAX)
            .unwrap();
        let segment = &vectors.by_dim[&2];
        assert_eq!(segment.rows(), 1);
        assert!(!segment.data.is_mapped());
        assert_eq!(segment.data.heap_bytes(), 8);
        assert_eq!(segment.row(0), &[1., 2.]);
        assert!(pool.domain_stats().retained_reserved >= vectors.bytes);
        drop(snap);
        drop(store);
        assert_eq!(pool.domain_stats().retained_reserved, vectors.bytes);
        drop(vectors);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }

    #[test]
    fn sq8_build_cancellation_propagates_on_fresh_and_mapped_paths() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut nt = String::new();
        for i in 0..320usize {
            let v: Vec<f32> = (0..16)
                .map(|d| ((i * 13 + d * 7) as f32 * 0.1).sin() + 1.5)
                .collect();
            nt.push_str(&format!(
                "<urn:c:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 6,
                ef_construction: 24,
                ef_search: 24,
            }),
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:emb", 16)
        };
        let files_dir = persist::dir_of(dir.path());
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 320,
            terms: 320,
        };

        // Start counting at partial publication so checks while packing do
        // not move the cancellation point out of SQ8 construction.
        let polls = AtomicUsize::new(0);
        let partial = std::sync::atomic::AtomicBool::new(false);
        let cancel_on_sq8 =
            || partial.load(Ordering::Relaxed) && polls.fetch_add(1, Ordering::Relaxed) >= 7;
        let ctl = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &cancel_on_sq8,
            files: Some((files_dir.clone(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let outcome = build_index(&snap, "emb", &cfg, &ctl, &|_| {
            partial.store(true, Ordering::Relaxed)
        })
        .unwrap();
        assert!(
            matches!(outcome, Outcome::Cancelled),
            "fresh build must return Cancelled when cancelled during SQ8 quantization"
        );
        assert!(polls.load(Ordering::Relaxed) > 5);

        // 2) Build cleanly to write the `.spkv` file on disk.
        let ctl_ok = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: Some((files_dir.clone(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let ready = build_index(&snap, "emb", &cfg, &ctl_ok, &|_| {}).unwrap();
        assert!(matches!(ready, Outcome::Ready(_)));

        // 3) Mapped build path: allow initial `attach_quant` + `Sq8Table::build` entry
        // checks to pass, then trip cancel mid-quantization inside Rayon workers.
        let mapped_polls = AtomicUsize::new(0);
        let cancel_mapped = || mapped_polls.fetch_add(1, Ordering::Relaxed) >= 3;
        let ctl_mapped = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &cancel_mapped,
            files: Some((files_dir, ident)),
            load: true,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let mapped_outcome = build_index(&snap, "emb", &cfg, &ctl_mapped, &|_| {}).unwrap();
        assert!(
            matches!(mapped_outcome, Outcome::Cancelled),
            "mapped build must return Cancelled when cancelled during SQ8 quantization"
        );
        assert!(mapped_polls.load(Ordering::Relaxed) > 3);
    }

    #[test]
    fn spkv_v2_persists_bq_pq_f16_and_keeps_v1_readable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 64;
        let n = 300usize;
        let mut nt = String::new();
        for i in 0..n {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 29 + d * 13) as f32 * 0.07).sin() + ((i % 7) as f32) * 0.2)
                .collect();
            nt.push_str(&format!(
                "<urn:q:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let files_dir = persist::dir_of(dir.path());

        let cases = [
            ("idx_sq8", Quantization::Sq8, FILE_VERSION_V1),
            ("idx_f16", Quantization::F16, FILE_VERSION_V2),
            ("idx_bq", Quantization::bq(Some(96), true), FILE_VERSION_V2),
            ("idx_pq", Quantization::pq(8, 6, Some(96)), FILE_VERSION_V2),
        ];

        for (name, quant, expected_ver) in cases {
            let cfg = VectorIndexConfig {
                hnsw: Some(HnswConfig {
                    m: 8,
                    ef_construction: 32,
                    ef_search: 32,
                }),
                exact_threshold: 0,
                quantization: quant,
                ..VectorIndexConfig::new("urn:emb", dim)
            };
            let ident = Identity {
                config_hash: cfg.build_hash(),
                base_seq: 1,
                quads: n as u64,
                terms: n as u64,
            };
            let ctl_write = BuildCtl {
                budget: crate::vector::budget(),
                progress: &|_| {},
                cancel: &|| false,
                files: Some((files_dir.clone(), ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            };
            let built = match build_index(&snap, name, &cfg, &ctl_write, &|_| {}).unwrap() {
                Outcome::Ready(b) => b,
                _ => panic!("expected Ready for {name}"),
            };
            assert!(built.graph.as_ref().unwrap().quant.is_some());

            // Verify on-disk version matches expected (v1 for Sq8, v2 for F16/BQ/PQ).
            let path = persist::file_of(&files_dir, name);
            let mapped = Mapped::open(&path, Some(&ident), true).unwrap();
            assert_eq!(mapped.version, expected_ver, "file version for {name}");

            // Reload from disk via `load: true` and verify mapped quantization is present.
            let ctl_load = BuildCtl {
                budget: crate::vector::budget(),
                progress: &|_| {},
                cancel: &|| false,
                files: Some((files_dir.clone(), ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            };
            let reloaded = match build_index(&snap, name, &cfg, &ctl_load, &|_| {}).unwrap() {
                Outcome::Ready(b) => b,
                _ => panic!("expected Ready on reload for {name}"),
            };
            assert!(reloaded.opened, "{name} should have been opened from disk");
            let g = reloaded.graph.as_ref().unwrap();
            match quant {
                Quantization::Sq8 => {
                    assert!(matches!(g.quant.as_deref(), Some(QuantTable::Sq8(_))))
                }
                Quantization::F16 => {
                    assert!(matches!(g.quant.as_deref(), Some(QuantTable::F16(_))))
                }
                Quantization::Bq { sq8_rescore, .. } => {
                    let Some(QuantTable::Bq(bq)) = g.quant.as_deref() else {
                        panic!("expected mapped BQ table");
                    };
                    assert_eq!(bq.sq8().is_some(), sq8_rescore);
                }
                Quantization::Pq { .. } => {
                    assert!(matches!(g.quant.as_deref(), Some(QuantTable::Pq(_))));
                }
                Quantization::F32 => unreachable!(),
            }
        }
    }

    #[test]
    fn f16_recall_measured_on_euclidean_and_offset_dot_product_distributions() {
        let dim = 64;
        let n = 1_200usize;
        let n_queries = 30usize;
        let clusters = 20usize;
        let k = 10usize;
        let ef = 64usize;

        let mut z = 822_026u64;
        let mut next_f32 = || -> f32 {
            z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (((x ^ (x >> 31)) >> 40) as f32) / ((1u32 << 24) as f32)
        };
        let centres: Vec<Vec<f32>> = (0..clusters)
            .map(|_| (0..dim).map(|_| next_f32() * 2.0 - 1.0).collect())
            .collect();
        let base_vecs: Vec<Vec<f32>> = (0..(n + n_queries))
            .map(|_| {
                let c = (next_f32() * clusters as f32) as usize % clusters;
                centres[c]
                    .iter()
                    .map(|x| x + (next_f32() - 0.5) * 0.45)
                    .collect()
            })
            .collect();

        let measure = |metric: Metric, offset: f32| -> (f64, f64, bool) {
            let shifted: Vec<Vec<f32>> = base_vecs
                .iter()
                .map(|v| v.iter().map(|x| x + offset).collect())
                .collect();
            let (data, queries) = shifted.split_at(n);
            let mut ids = Vec::with_capacity(n);
            let mut norms = Vec::with_capacity(n);
            let mut flat = Vec::with_capacity(n * dim);
            for (i, v) in data.iter().enumerate() {
                ids.push([i as u64 + 1, i as u64 + 1000, 0]);
                norms.push(norm(v));
                flat.extend_from_slice(v);
            }
            let seg = Segment {
                dim,
                ids: Slice::Owned(ids),
                norms: Slice::Owned(norms),
                data: Slice::Owned(flat),
                graphs: vec![0],
            };
            let nodes: Vec<u32> = (0..n as u32).collect();
            let severe = HalfSpace::has_severe_offset(&seg, &nodes);

            let params = hnsw::Params {
                m: 12,
                ef_construction: 64,
                seed: SEED,
                sequential: true,
            };
            let hctl = hnsw::Ctl {
                progress: &|_| {},
                cancel: &|| false,
            };
            let seg_space = SegSpace {
                seg: &seg,
                nodes: &nodes,
                metric,
            };
            let g_f32 = Graph::build(&seg_space, &params, &hctl).unwrap();
            let raw_half = HalfSpace::new_raw_for_test(&seg, &nodes, metric);
            let g_f16 = Graph::build(&raw_half, &params, &hctl).unwrap();

            let eval = |g: &Graph| -> f64 {
                let mut sum = 0.0;
                for q in queries {
                    let qn = norm(q);
                    let mut exact: Vec<(f32, u32)> = (0..n as u32)
                        .map(|i| {
                            (
                                graph_dist(
                                    metric,
                                    q,
                                    qn,
                                    seg.row(i as usize),
                                    seg.norms[i as usize],
                                ),
                                i,
                            )
                        })
                        .collect();
                    exact.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                    exact.truncate(k);

                    let dist = |x: u32| {
                        graph_dist(metric, q, qn, seg.row(x as usize), seg.norms[x as usize])
                    };
                    let mut got = g.search(&dist, ef, &|_| true);
                    got.truncate(k);
                    let hits = got
                        .iter()
                        .filter(|g| exact.iter().any(|e| e.1 == g.1))
                        .count();
                    sum += hits as f64 / k as f64;
                }
                sum / queries.len() as f64
            };
            (eval(&g_f32), eval(&g_f16), severe)
        };

        // Centered Euclidean: f16 preserves high recall and is NOT flagged as severe offset.
        let (euc0_f32, euc0_f16, euc0_severe) = measure(Metric::Euclidean, 0.0);
        eprintln!(
            "[f16-recall] Euclidean offset=0: f32={euc0_f32:.4}, raw_f16={euc0_f16:.4}, severe_offset={euc0_severe}"
        );
        assert!(!euc0_severe);
        assert!(euc0_f32 >= 0.95 && euc0_f16 >= 0.95);

        // Large-offset Euclidean (offset=5000: binary16 ULP=4.0 destroys ±0.5 spread):
        // guard flags severe offset so production build falls back to f32 and keeps recall >= 0.95.
        let (euc5k_f32, euc5k_f16, euc5k_severe) = measure(Metric::Euclidean, 5000.0);
        eprintln!(
            "[f16-recall] Euclidean offset=5000: f32={euc5k_f32:.4}, raw_f16={euc5k_f16:.4}, severe_offset={euc5k_severe}"
        );
        assert!(
            euc5k_severe,
            "offset=5000 Euclidean must trigger HalfSpace f32 fallback"
        );
        assert!(euc5k_f32 >= 0.95);
        assert!(
            euc5k_f16 < euc5k_f32,
            "raw f16 degrades on extreme Euclidean offset"
        );

        // Centered Dot: f16 preserves high recall and is NOT flagged.
        let (dot0_f32, dot0_f16, dot0_severe) = measure(Metric::Dot, 0.0);
        eprintln!(
            "[f16-recall] Dot offset=0: f32={dot0_f32:.4}, raw_f16={dot0_f16:.4}, severe_offset={dot0_severe}"
        );
        assert!(!dot0_severe);
        assert!(dot0_f32 >= 0.95 && dot0_f16 >= 0.95);

        // Large-offset Dot (offset=5000): guard flags severe offset so production build
        // falls back to f32 and keeps recall >= 0.95.
        let (dot5k_f32, dot5k_f16, dot5k_severe) = measure(Metric::Dot, 5000.0);
        eprintln!(
            "[f16-recall] Dot offset=5000: f32={dot5k_f32:.4}, raw_f16={dot5k_f16:.4}, severe_offset={dot5k_severe}"
        );
        assert!(
            dot5k_severe,
            "offset=5000 Dot must trigger HalfSpace f32 fallback"
        );
        assert!(dot5k_f32 >= 0.95);
        let _ = dot5k_f16;
    }

    #[test]
    fn carry_cancellation_leaves_no_partial_or_tmp_index_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        store.sequential_vector_builds(true);

        let dim = 16;
        let mut nt = String::new();
        for i in 0..400usize {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 19 + d * 11) as f32 * 0.08).sin() + 1.0)
                .collect();
            nt.push_str(&format!(
                "<urn:cc:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();

        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg.clone()).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        let prev_snap = store.snapshot();
        let old_built = prev_snap.generation.vectors.built("emb").unwrap();

        // Add a small delta (10 rows = 2.5% < 30% carry threshold) and compact into a new gen.
        let mut delta_nt = String::new();
        for i in 400..410usize {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 19 + d * 11) as f32 * 0.08).sin() + 1.0)
                .collect();
            delta_nt.push_str(&format!(
                "<urn:cc:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                delta_nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let new_snap = store.snapshot();

        // First measure total cancel polls during a clean carry_only build to an isolated dir.
        let clean_dir = tempfile::tempdir().unwrap();
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 99,
            quads: new_snap.generation.meta.quads,
            terms: new_snap.generation.meta.terms,
        };
        let total_polls = AtomicUsize::new(0);
        let ctl_measure = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| {
                total_polls.fetch_add(1, Ordering::Relaxed);
                false
            },
            files: Some((clean_dir.path().to_path_buf(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: Some(Carry {
                old: old_built.clone(),
                snap: prev_snap.clone(),
            }),
            carry_only: true,
        };
        let ok = build_index(&new_snap, "emb", &cfg, &ctl_measure, &|_| {}).unwrap();
        match ok {
            Outcome::Ready(b) => assert!(b.carried, "carry_only build must carry old graph"),
            _ => panic!("expected Ready on uncancelled carry"),
        }
        let max_polls = total_polls.load(Ordering::Relaxed);
        assert!(
            max_polls >= 4,
            "expected multiple cancel polls, got {max_polls}"
        );

        // Deterministically cancel at every single poll point 0..max_polls and verify:
        // 1) Outcome::Cancelled is returned;
        // 2) No `.spkv` or `.spkv.tmp` file remains in the target generation directory.
        for trip_at in 0..max_polls {
            let target_dir = tempfile::tempdir().unwrap();
            let polls = AtomicUsize::new(0);
            let cancel = || polls.fetch_add(1, Ordering::Relaxed) >= trip_at;
            let ctl = BuildCtl {
                budget: crate::vector::budget(),
                progress: &|_| {},
                cancel: &cancel,
                files: Some((target_dir.path().to_path_buf(), ident)),
                load: false,
                write: true,
                sequential: true,
                carry: Some(Carry {
                    old: old_built.clone(),
                    snap: prev_snap.clone(),
                }),
                carry_only: true,
            };
            let res = build_index(&new_snap, "emb", &cfg, &ctl, &|_| {}).unwrap();
            assert!(
                matches!(res, Outcome::Cancelled),
                "carry cancelled at poll {trip_at}/{max_polls} must return Cancelled"
            );
            let entries: Vec<_> = std::fs::read_dir(target_dir.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            assert!(
                entries.is_empty(),
                "carry cancelled at poll {trip_at}/{max_polls} left files behind: {entries:?}"
            );
        }
    }

    /// Recompute header CRC, head_crc (header + table + sections 0..2), and rest_crc
    /// (sections 2..) in a raw `.spkv` byte buffer so tests can isolate parser checks.
    fn reseal_spkv_crcs(bytes: &mut [u8]) {
        let mut hcrc = flate2::Crc::new();
        hcrc.update(&bytes[0..56]);
        bytes[56..60].copy_from_slice(&hcrc.sum().to_le_bytes());
        let nsec = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let table_end = 64 + nsec * 16;
        let mut ranges = Vec::with_capacity(nsec);
        for i in 0..nsec {
            let off =
                u64::from_le_bytes(bytes[64 + i * 16..72 + i * 16].try_into().unwrap()) as usize;
            let len =
                u64::from_le_bytes(bytes[72 + i * 16..80 + i * 16].try_into().unwrap()) as usize;
            ranges.push((off, len));
        }
        let mut head = flate2::Crc::new();
        head.update(&bytes[0..table_end]);
        for &(off, len) in ranges.iter().take(2) {
            head.update(&bytes[off..off + len]);
        }
        let mut rest = flate2::Crc::new();
        for &(off, len) in ranges.iter().skip(2) {
            rest.update(&bytes[off..off + len]);
        }
        let foot = bytes.len() - 32;
        bytes[foot..foot + 4].copy_from_slice(&head.sum().to_le_bytes());
        bytes[foot + 4..foot + 8].copy_from_slice(&rest.sum().to_le_bytes());
    }

    #[test]
    fn malformed_spkv_v1_and_v2_files_fail_cleanly_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 10; // non-multiple of 64 to exercise BQ padding bit validation
        let n = 80usize;
        let mut nt = String::new();
        for i in 0..n {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 17 + d * 11) as f32 * 0.13).sin() + 0.5)
                .collect();
            nt.push_str(&format!(
                "<urn:m:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").map(|i| i.0);
        let files_dir = persist::dir_of(dir.path());

        let write_one =
            |name: &str, quant: Quantization| -> (VectorIndexConfig, Identity, PathBuf) {
                let cfg = VectorIndexConfig {
                    hnsw: Some(HnswConfig {
                        m: 6,
                        ef_construction: 24,
                        ef_search: 24,
                    }),
                    exact_threshold: 0,
                    quantization: quant,
                    ..VectorIndexConfig::new("urn:emb", dim)
                };
                let ident = Identity {
                    config_hash: cfg.build_hash(),
                    base_seq: 1,
                    quads: n as u64,
                    terms: n as u64,
                };
                let ctl = BuildCtl {
                    budget: crate::vector::budget(),
                    progress: &|_| {},
                    cancel: &|| false,
                    files: Some((files_dir.clone(), ident)),
                    load: false,
                    write: true,
                    sequential: true,
                    carry: None,
                    carry_only: false,
                };
                assert!(matches!(
                    build_index(&snap, name, &cfg, &ctl, &|_| {}).unwrap(),
                    Outcome::Ready(_)
                ));
                let path = persist::file_of(&files_dir, name);
                (cfg, ident, path)
            };

        // 1) v1 file with overflowing/extreme `top` and `m` fails cleanly without panic.
        let (v1_cfg, v1_ident, v1_path) = write_one("v1_bad", Quantization::Sq8);
        let orig_v1 = std::fs::read(&v1_path).unwrap();
        let meta_off = u64::from_le_bytes(orig_v1[64..72].try_into().unwrap()) as usize;
        for (word_idx, bad_val, label) in [
            (8usize, (1u64 << 63) + 1, "top=2^63+1"),
            (8usize, u64::MAX, "top=u64::MAX"),
            (6usize, u64::MAX, "m=u64::MAX"),
        ] {
            let mut tampered = orig_v1.clone();
            let pos = meta_off + word_idx * 8;
            tampered[pos..pos + 8].copy_from_slice(&bad_val.to_le_bytes());
            reseal_spkv_crcs(&mut tampered);
            let p = files_dir.join(format!("tamper_{word_idx}_{bad_val}.spkv"));
            std::fs::write(&p, &tampered).unwrap();
            let err = read_file(&p, &v1_ident, "v1_bad", &v1_cfg, pred);
            assert!(
                matches!(err, Err(Problem::Unusable(_))),
                "{label} must fail cleanly with Problem::Unusable"
            );
        }

        // 2) v2 PQ file: single-byte payload corruption is caught on open via rest_crc.
        let (pq_cfg, pq_ident, pq_path) = write_one("v2_pq", Quantization::pq(2, 4, Some(32)));
        let mut pq_bytes = std::fs::read(&pq_path).unwrap();
        let nsec = u32::from_le_bytes(pq_bytes[12..16].try_into().unwrap()) as usize;
        let last_off = u64::from_le_bytes(
            pq_bytes[64 + (nsec - 1) * 16..72 + (nsec - 1) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        pq_bytes[last_off] ^= 0x01;
        let p_pq_bad = files_dir.join("v2_pq_corrupt.spkv");
        std::fs::write(&p_pq_bad, &pq_bytes).unwrap();
        assert!(
            matches!(
                read_file(&p_pq_bad, &pq_ident, "v2_pq", &pq_cfg, pred),
                Err(Problem::Unusable(_))
            ),
            "corrupted v2 PQ payload byte must be rejected by rest_crc on open"
        );

        // 3) v2 BQ file: non-zero padding bit (even with valid CRC) and unknown quant tag
        // are cleanly refused.
        let (bq_cfg, bq_ident, bq_path) = write_one("v2_bq", Quantization::bq(Some(32), false));
        let orig_bq = std::fs::read(&bq_path).unwrap();
        let nsec_bq = u32::from_le_bytes(orig_bq[12..16].try_into().unwrap()) as usize;
        let codes_off = u64::from_le_bytes(
            orig_bq[64 + (nsec_bq - 1) * 16..72 + (nsec_bq - 1) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut bq_pad_bad = orig_bq.clone();
        // Flip bit 63 of the first code word (dim=10 -> bits 10..64 must be 0).
        bq_pad_bad[codes_off + 7] |= 0x80;
        reseal_spkv_crcs(&mut bq_pad_bad);
        let p_bq_pad = files_dir.join("v2_bq_pad.spkv");
        std::fs::write(&p_bq_pad, &bq_pad_bad).unwrap();
        assert!(
            matches!(
                read_file(&p_bq_pad, &bq_ident, "v2_bq", &bq_cfg, pred),
                Err(Problem::Unusable(_))
            ),
            "non-zero BQ padding bit must be rejected even with valid CRC"
        );

        let qmeta_off = u64::from_le_bytes(
            orig_bq[64 + (nsec_bq - 3) * 16..72 + (nsec_bq - 3) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut bq_tag_bad = orig_bq.clone();
        bq_tag_bad[qmeta_off..qmeta_off + 8].copy_from_slice(&99u64.to_le_bytes());
        reseal_spkv_crcs(&mut bq_tag_bad);
        let p_bq_tag = files_dir.join("v2_bq_tag.spkv");
        std::fs::write(&p_bq_tag, &bq_tag_bad).unwrap();
        assert!(
            matches!(
                read_file(&p_bq_tag, &bq_ident, "v2_bq", &bq_cfg, pred),
                Err(Problem::Unusable(_))
            ),
            "unknown quantization tag must be rejected"
        );

        // 4) Checksum-valid noncanonical PQ (`qk < min(2^bits, nodes)`): write a valid
        //    checksum file whose `qk` is 4 instead of 16 (with matching shortened centroids
        //    and clamped codes) and verify `read_file` rejects it cleanly.
        let orig_pq = std::fs::read(&pq_path).unwrap();
        let nsec_pq = u32::from_le_bytes(orig_pq[12..16].try_into().unwrap()) as usize;
        let pq_qmeta_off = u64::from_le_bytes(
            orig_pq[64 + (nsec_pq - 3) * 16..72 + (nsec_pq - 3) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let pq_cent_entry = 64 + (nsec_pq - 2) * 16;
        let pq_codes_off = u64::from_le_bytes(
            orig_pq[64 + (nsec_pq - 1) * 16..72 + (nsec_pq - 1) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let pq_codes_len = u64::from_le_bytes(
            orig_pq[72 + (nsec_pq - 1) * 16..80 + (nsec_pq - 1) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut pq_small_k = orig_pq.clone();
        // Set qk = 4 (strictly < min(2^4, 80) = 16), shorten centroids length to 4*dim*4,
        // and clamp all codes to 0..4 so `PqTable::from_mapped` would accept if unchecked.
        pq_small_k[pq_qmeta_off + 4 * 8..pq_qmeta_off + 5 * 8].copy_from_slice(&4u64.to_le_bytes());
        let new_cent_len = (4 * dim * 4) as u64;
        pq_small_k[pq_cent_entry + 8..pq_cent_entry + 16]
            .copy_from_slice(&new_cent_len.to_le_bytes());
        for b in &mut pq_small_k[pq_codes_off..pq_codes_off + pq_codes_len] {
            *b &= 0x03;
        }
        reseal_spkv_crcs(&mut pq_small_k);
        let p_pq_small_k = files_dir.join("v2_pq_small_k.spkv");
        std::fs::write(&p_pq_small_k, &pq_small_k).unwrap();
        assert!(
            matches!(
                read_file(&p_pq_small_k, &pq_ident, "v2_pq", &pq_cfg, pred),
                Err(Problem::Unusable(_))
            ),
            "noncanonical PQ qk < min(2^bits, nodes) must be rejected even with valid CRC"
        );

        // 5) Checksum-valid F16 file containing a non-finite IEEE-754 half code (+Inf 0x7c00
        //    and NaN 0x7e00) must be rejected cleanly by `F16Table::from_mapped`.
        let (f16_cfg, f16_ident, f16_path) = write_one("v2_f16", Quantization::F16);
        let orig_f16 = std::fs::read(&f16_path).unwrap();
        let nsec_f16 = u32::from_le_bytes(orig_f16[12..16].try_into().unwrap()) as usize;
        let f16_codes_off = u64::from_le_bytes(
            orig_f16[64 + (nsec_f16 - 1) * 16..72 + (nsec_f16 - 1) * 16]
                .try_into()
                .unwrap(),
        ) as usize;
        for (bad_half, label) in [(0x7c00u16, "+Inf"), (0x7e00u16, "NaN")] {
            let mut f16_bad = orig_f16.clone();
            f16_bad[f16_codes_off..f16_codes_off + 2].copy_from_slice(&bad_half.to_le_bytes());
            reseal_spkv_crcs(&mut f16_bad);
            let p_f16_bad = files_dir.join(format!("v2_f16_{bad_half:04x}.spkv"));
            std::fs::write(&p_f16_bad, &f16_bad).unwrap();
            assert!(
                matches!(
                    read_file(&p_f16_bad, &f16_ident, "v2_f16", &f16_cfg, pred),
                    Err(Problem::Unusable(_))
                ),
                "checksum-valid F16 payload with {label} must be rejected"
            );
        }
    }

    #[test]
    fn spkv_v2_reopen_enforces_current_budget_and_refuses_over_budget_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 64;
        let n = 200usize;
        let mut nt = String::new();
        for i in 0..n {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 23 + d * 7) as f32 * 0.05).sin() + 0.3)
                .collect();
            nt.push_str(&format!(
                "<urn:rb:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let files_dir = persist::dir_of(dir.path());
        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            quantization: Quantization::F16,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: n as u64,
            terms: n as u64,
        };
        let ctl_write = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: Some((files_dir.clone(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let built = match build_index(&snap, "emb_f16", &cfg, &ctl_write, &|_| {}).unwrap() {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready"),
        };
        let full_bytes = built.bytes();
        let file_bytes = built.file_bytes;
        assert!(full_bytes >= file_bytes && file_bytes > 0);
        let quant_bytes = built
            .graph
            .as_ref()
            .unwrap()
            .quant
            .as_ref()
            .unwrap()
            .bytes();
        assert!(quant_bytes > 0);
        let base_bytes = full_bytes.saturating_sub(quant_bytes);

        // 1) Budget between base_bytes and full mapped file size: dropping `g.quant` would
        //    still keep the full v2 mmap resident through the segment/graph slices, so
        //    reopen must refuse with `Outcome::OverBudget` instead of retaining an
        //    over-budget mapping.
        let mid_budget = base_bytes + quant_bytes / 2;
        assert!(mid_budget < full_bytes && mid_budget >= base_bytes);
        let ctl_mid = BuildCtl {
            budget: mid_budget,
            progress: &|_| {},
            cancel: &|| false,
            files: Some((files_dir.clone(), ident)),
            load: true,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        assert!(
            matches!(
                build_index(&snap, "emb_f16", &cfg, &ctl_mid, &|_| {}).unwrap(),
                Outcome::OverBudget(_)
            ),
            "over-budget v2 mmap must be refused rather than keeping quantized pages mapped"
        );

        // 2) Budget at or above full mapped file size: reopen succeeds and keeps mapped
        //    bytes strictly within budget.
        let ctl_fit = BuildCtl {
            budget: full_bytes,
            progress: &|_| {},
            cancel: &|| false,
            files: Some((files_dir, ident)),
            load: true,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let reopened = match build_index(&snap, "emb_f16", &cfg, &ctl_fit, &|_| {}).unwrap() {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready when full mapped file fits in budget"),
        };
        assert!(reopened.opened);
        assert!(reopened.mapped());
        assert!(reopened.file_bytes <= full_bytes);
        assert!(reopened.bytes() <= full_bytes);
        assert!(matches!(
            reopened.graph.as_ref().unwrap().quant.as_deref(),
            Some(QuantTable::F16(_))
        ));
    }

    #[test]
    fn pre_fix_v2_f16_and_pq_files_invalidate_and_rebuild_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 8;
        let n = 40usize;
        let mut nt = String::new();
        for i in 0..n {
            // Severe-offset Euclidean data (4096.0 + tiny spread).
            let v: Vec<f32> = (0..dim)
                .map(|d| 4096.0 + ((i * 11 + d * 3) as f32 * 0.05).sin() * 0.25)
                .collect();
            nt.push_str(&format!(
                "<urn:pf:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").map(|i| i.0);
        let files_dir = persist::dir_of(dir.path());

        let f16_cfg = VectorIndexConfig {
            metric: Metric::Euclidean,
            hnsw: Some(HnswConfig {
                m: 6,
                ef_construction: 24,
                ef_search: 24,
            }),
            exact_threshold: 0,
            quantization: Quantization::F16,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        // Compute the pre-fix Round-1 build_hash (`"f16"` without version tag `2`) and
        // verify current `build_hash()` differs so pre-fix v2 F16 files cannot reopen.
        let r1_f16_hash = {
            let key = serde_json::json!([
                1u32,
                FILE_VERSION_V2,
                f16_cfg.predicate,
                f16_cfg.dimension,
                f16_cfg.metric,
                f16_cfg.hnsw.map(|h| (h.m, h.ef_construction)),
                "f16",
            ]);
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in serde_json::to_vec(&key).unwrap() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            h
        };
        assert_ne!(
            f16_cfg.build_hash(),
            r1_f16_hash,
            "v2 F16 build_hash must invalidate pre-fix files"
        );

        let pq_cfg = VectorIndexConfig {
            metric: Metric::Dot,
            hnsw: Some(HnswConfig {
                m: 6,
                ef_construction: 24,
                ef_search: 24,
            }),
            exact_threshold: 0,
            quantization: Quantization::pq(2, 4, Some(32)),
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let r1_pq_hash = {
            let key = serde_json::json!([
                1u32,
                FILE_VERSION_V2,
                pq_cfg.predicate,
                pq_cfg.dimension,
                pq_cfg.metric,
                pq_cfg.hnsw.map(|h| (h.m, h.ef_construction)),
                ["pq", 2usize, 4u8],
            ]);
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in serde_json::to_vec(&key).unwrap() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            h
        };
        assert_ne!(
            pq_cfg.build_hash(),
            r1_pq_hash,
            "v2 PQ build_hash must invalidate pre-fix files"
        );

        // Synthesize a checksum-valid v2 F16 file on severe-offset Euclidean data using
        // the CURRENT `build_hash` (simulating a pre-fix F16 table) and verify BOTH:
        // 1) `read_file` directly refuses it via the severe-offset eligibility guard;
        // 2) `build_index(load=true, write=true)` discards it and rebuilds with `quant=None`.
        let ctl_base = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: None,
            load: false,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let base_built = match build_index(&snap, "emb_pf", &f16_cfg, &ctl_base, &|_| {}).unwrap() {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready"),
        };
        assert!(base_built.graph.as_ref().unwrap().quant.is_none());
        let mut synthetic = clone_meta(&base_built);
        let mut g_owned = Graph {
            m: base_built.graph.as_ref().unwrap().m,
            entry: base_built.graph.as_ref().unwrap().entry,
            top: base_built.graph.as_ref().unwrap().top,
            nodes: base_built.graph.as_ref().unwrap().nodes,
            level0: Slice::Owned(base_built.graph.as_ref().unwrap().level0.to_vec()),
            upper: base_built
                .graph
                .as_ref()
                .unwrap()
                .upper
                .iter()
                .map(|(ns, ls)| (Slice::Owned(ns.to_vec()), Slice::Owned(ls.to_vec())))
                .collect(),
            quant: Some(Arc::new(QuantTable::F16(
                F16Table::from_mapped(
                    dim,
                    base_built.node_rows.len(),
                    Metric::Euclidean,
                    Slice::Owned(vec![0x6800u16; base_built.node_rows.len() * dim]),
                )
                .unwrap(),
            ))),
        };
        synthetic.graph = Some(Arc::new(std::mem::replace(
            &mut g_owned,
            Graph {
                m: 6,
                entry: 0,
                top: 0,
                nodes: 0,
                level0: Slice::Owned(Vec::new()),
                upper: Vec::new(),
                quant: None,
            },
        )));
        let ident = Identity {
            config_hash: f16_cfg.build_hash(),
            base_seq: 1,
            quads: n as u64,
            terms: n as u64,
        };
        let bad_path = persist::file_of(&files_dir, "emb_pf");
        write_file(&bad_path, &ident, &synthetic).unwrap();
        assert!(
            matches!(
                read_file(&bad_path, &ident, "emb_pf", &f16_cfg, pred),
                Err(Problem::Unusable(_))
            ),
            "mapped F16 severe-offset table must be rejected on reopen"
        );
        let ctl_reopen = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: Some((files_dir, ident)),
            load: true,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let rebuilt = match build_index(&snap, "emb_pf", &f16_cfg, &ctl_reopen, &|_| {}).unwrap() {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready rebuild"),
        };
        assert!(
            !rebuilt.opened,
            "ineligible mapped F16 file must trigger rebuild"
        );
        assert!(rebuilt.graph.as_ref().unwrap().quant.is_none());
    }

    #[test]
    fn pq_training_over_budget_and_explicit_f16_severe_offset_guard() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 32;
        let n = 400usize;
        let mut nt = String::new();
        for i in 0..n {
            // Large common offset (4096.0) with small ±0.25 spread to test F16 offset guard.
            let v: Vec<f32> = (0..dim)
                .map(|d| 4096.0 + ((i * 31 + d * 17) as f32 * 0.09).sin() * 0.25)
                .collect();
            nt.push_str(&format!(
                "<urn:g:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();

        // 1) Explicit Quantization::F16 on severe-offset Euclidean data must decline F16
        // table and fall back cleanly to exact f32 traversal.
        let f16_cfg = VectorIndexConfig {
            metric: Metric::Euclidean,
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            quantization: Quantization::F16,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let ctl_f16 = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: None,
            load: false,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let f16_built = match build_index(&snap, "emb_offset", &f16_cfg, &ctl_f16, &|_| {}).unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready"),
        };
        assert!(
            f16_built.graph.as_ref().unwrap().quant.is_none(),
            "explicit Quantization::F16 must decline on severe-offset Euclidean vectors"
        );

        // 2) PQ index whose resident table fits in budget, while transient k-means
        // training peak exceeds budget, must decline PQ cleanly without overshooting.
        let pq_cfg = VectorIndexConfig {
            metric: Metric::Cosine,
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            quantization: Quantization::pq(8, 8, Some(64)),
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let resident_pq = PqTable::estimated_bytes(n, dim, 8, 8).unwrap();
        let peak_pq = PqTable::training_peak_bytes(n, dim, 8, 8).unwrap();
        assert!(peak_pq > resident_pq);

        let base_built = match build_index(
            &snap,
            "emb_base",
            &VectorIndexConfig {
                quantization: Quantization::F32,
                ..pq_cfg.clone()
            },
            &ctl_f16,
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready"),
        };
        // Graph estimate in build_index is 1.1x base graph, so verify our tight budget
        // admits the base build + resident PQ table, yet stays strictly below base + peak.
        let graph_est = n as u64 * ((2 * 8 + 1) * 4 + 4) * 11 / 10;
        let need_base = base_built.segment.bytes() + graph_est;
        let tight_budget = base_built.bytes() + resident_pq + 1024;
        assert!(
            tight_budget >= need_base && tight_budget < base_built.bytes() + peak_pq,
            "test budget window invalid: tight={tight_budget}, need_base={need_base}, peak_total={}",
            base_built.bytes() + peak_pq
        );
        let ctl_pq = BuildCtl {
            budget: tight_budget,
            progress: &|_| {},
            cancel: &|| false,
            files: None,
            load: false,
            write: false,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let pq_built = match build_index(&snap, "emb_pq", &pq_cfg, &ctl_pq, &|_| {}).unwrap() {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready with PQ declined"),
        };
        assert!(
            pq_built.graph.as_ref().unwrap().quant.is_none(),
            "PQ must be declined when training peak exceeds budget"
        );
    }

    #[test]
    fn pre_rename_write_failure_preserves_existing_file_and_concurrent_retire_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 8;
        let mut nt = String::new();
        for i in 0..64usize {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i + d) as f32 * 0.1).sin() + 1.0)
                .collect();
            nt.push_str(&format!(
                "<urn:r:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 6,
                ef_construction: 16,
                ef_search: 16,
            }),
            exact_threshold: 0,
            quantization: Quantization::F32,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 64,
            terms: 64,
        };

        // 1) Pre-rename failure: an existing published destination file must NOT be
        //    unlinked if creating the sibling `.spkv.tmp` fails before rename.
        let preserve_dir = tempfile::tempdir().unwrap();
        let dest = persist::file_of(preserve_dir.path(), "emb_keep");
        let sentinel = b"existing-published-spkv-sentinel";
        std::fs::write(&dest, sentinel).unwrap();
        // Block `File::create(&tmp)` by placing a directory at the `.spkv.tmp` path.
        let tmp_blocker = dest.with_extension(format!("{}.tmp", persist::EXT));
        std::fs::create_dir(&tmp_blocker).unwrap();
        let ctl_fail = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| false,
            files: Some((preserve_dir.path().to_path_buf(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        assert!(matches!(
            build_index(&snap, "emb_keep", &cfg, &ctl_fail, &|_| {}).unwrap(),
            Outcome::Ready(_)
        ));
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            sentinel,
            "pre-rename write failure must never unlink a pre-existing destination file"
        );

        // 2) Synchronized concurrent `retire()` while `with_files` holds the lock during
        //    post-write cancellation: the retiring thread blocks until `with_files` removes
        //    its published file and releases the lock, leaving zero files behind.
        let clean_dir = tempfile::tempdir().unwrap();
        let count = AtomicUsize::new(0);
        let ctl_clean = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &|| {
                count.fetch_add(1, Ordering::Relaxed);
                false
            },
            files: Some((clean_dir.path().to_path_buf(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        assert!(matches!(
            build_index(&snap, "emb_retire", &cfg, &ctl_clean, &|_| {}).unwrap(),
            Outcome::Ready(_)
        ));
        let last_poll = count.load(Ordering::Relaxed).saturating_sub(1);

        let target_dir = tempfile::tempdir().unwrap();
        let entered_post_write = Arc::new(std::sync::Barrier::new(2));
        let retired_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let snap_retire = snap.clone();
        let b_retire = entered_post_write.clone();
        let r_done = retired_done.clone();
        let retire_thread = std::thread::spawn(move || {
            b_retire.wait();
            snap_retire.generation.vectors.retire();
            r_done.store(true, Ordering::Release);
        });

        let polls = AtomicUsize::new(0);
        let cancel_at_post_write = || {
            let p = polls.fetch_add(1, Ordering::Relaxed);
            if p == last_poll {
                entered_post_write.wait();
                // Give the retiring thread a chance to enter `retire()` and block on
                // `retired.lock()`, verifying it cannot complete until `with_files` exits.
                std::thread::sleep(std::time::Duration::from_millis(20));
                assert!(
                    !retired_done.load(Ordering::Acquire),
                    "retire() must remain serialized behind with_files cleanup"
                );
                return true;
            }
            p > last_poll
        };
        let ctl = BuildCtl {
            budget: crate::vector::budget(),
            progress: &|_| {},
            cancel: &cancel_at_post_write,
            files: Some((target_dir.path().to_path_buf(), ident)),
            load: false,
            write: true,
            sequential: true,
            carry: None,
            carry_only: false,
        };
        let res = build_index(&snap, "emb_retire", &cfg, &ctl, &|_| {}).unwrap();
        retire_thread.join().unwrap();
        assert!(retired_done.load(Ordering::Acquire));
        assert!(matches!(res, Outcome::Cancelled));
        let entries: Vec<_> = std::fs::read_dir(target_dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            entries.is_empty(),
            "post-write cancellation under concurrent retire must leave no files: {entries:?}"
        );
    }

    #[test]
    fn paused_publication_revalidates_against_concurrent_predicate_packing_and_live_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let dim = 4;
        let mut nt = String::new();
        for i in 0..24usize {
            let va = [1.0, (i as f32) * 0.05, 0.2, 0.3];
            let vb = [0.2, 0.3, (i as f32) * 0.05, 1.0];
            nt.push_str(&format!(
                "<urn:s:{i:02}> <urn:predA> \"{}\"^^<urn:x-sparkles:vector> .\n\
                 <urn:s:{i:02}> <urn:predB> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&va),
                crate::vector::canonical(&vb),
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt.clone().into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let gv = &snap.generation.vectors;
        let pred_b = snap.lookup_iri("urn:predB").unwrap().0;

        let cfg_a = VectorIndexConfig {
            hnsw: None,
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:predA", dim)
        };
        let ident_a = Identity {
            config_hash: cfg_a.build_hash(),
            base_seq: 1,
            quads: 48,
            terms: 48,
        };
        let vec_dir = tempfile::tempdir().unwrap();
        // Build index A while predicate B is unpacked, using a budget that fits A alone
        // (and B alone) but cannot hold both A and B simultaneously.
        let built_a = match build_index(
            &snap,
            "idx_a",
            &cfg_a,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((vec_dir.path().to_path_buf(), ident_a)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for index A"),
        };
        let a_bytes = built_a.bytes();
        // Predicate B has 24 rows of dimension four and one distinct graph id.
        let b_bytes = 24u64 * (dim as u64 * 4 + 4 + 24) + size_of::<u64>() as u64;
        let budget = a_bytes.max(b_bytes) + 64;
        assert!(
            a_bytes + b_bytes > budget,
            "budget {budget} must exclude A ({a_bytes}) + B ({b_bytes})"
        );

        // Simulate a paused publication of A while a concurrent query packs predicate B.
        let packed_b = gv.predicate(&snap, pred_b, budget).unwrap();
        assert_eq!(packed_b.bytes, b_bytes);
        assert_eq!(gv.used_bytes(), b_bytes);

        // Resuming publication of A must now be refused under `budget_mu`.
        assert!(
            gv.install_within_budget(built_a.clone(), budget).is_err(),
            "stale pre-build admission must not install index A after predicate B consumed headroom"
        );
        assert!(gv.built("idx_a").is_none());
        assert!(
            gv.used_bytes() <= budget,
            "used_bytes {} exceeded budget {budget}",
            gv.used_bytes()
        );

        // Also test live-growth reservation interleaving on a fresh generation snapshot:
        // an active `GrowthReservation` must be included in `used_bytes_without` and block
        // concurrent index publication until released.
        let store2 = Store::in_memory(StoreOptions::default());
        store2
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store2.compact().unwrap();
        let snap2 = store2.snapshot();
        let gv2 = &snap2.generation.vectors;
        let built_a2 = match build_index(
            &snap2,
            "idx_a2",
            &cfg_a,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: None,
                load: false,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready"),
        };
        let cap2 = built_a2.bytes() + 100;
        let reservation = gv2.reserve_live_growth(cap2, 200, |room| room.min(200));
        assert!(
            gv2.install_within_budget(built_a2.clone(), cap2).is_err(),
            "active live-growth reservation must block over-budget index publication"
        );
        assert!(gv2.built("idx_a2").is_none());
        reservation.finish(cap2);
        assert!(
            gv2.install_within_budget(built_a2, cap2).is_ok(),
            "releasing live-growth reservation must allow index publication"
        );
        assert!(gv2.used_bytes() <= cap2);
    }

    #[test]
    fn fresh_mapping_enforces_file_size_budget_and_mapped_sq8_accounts_additively() {
        // 1) Graphless 1-row, 2D index: logical packed segment is 36 bytes, while its
        //    `.spkv` file (header + section table + aligned sections + footer) is larger.
        //    A fresh build with budget between logical size and file size must refuse the
        //    over-budget mapping instead of publishing it.
        let dir1 = tempfile::tempdir().unwrap();
        let store1 = Store::open(dir1.path(), StoreOptions::default()).unwrap();
        let row1 = format!(
            "<urn:x> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&[1.0, 0.0])
        );
        store1
            .load(&[Source::from_bytes(
                row1.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store1.compact().unwrap();
        let snap1 = store1.snapshot();
        let cfg1 = VectorIndexConfig {
            hnsw: None,
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:emb", 2)
        };
        let ident1 = Identity {
            config_hash: cfg1.build_hash(),
            base_seq: 1,
            quads: 1,
            terms: 2,
        };
        let probe_dir = tempfile::tempdir().unwrap();
        let probed = match build_index(
            &snap1,
            "one",
            &cfg1,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((probe_dir.path().to_path_buf(), ident1)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready under generous budget"),
        };
        assert!(probed.mapped());
        assert_eq!(probed.segment.bytes(), 36);
        let file_bytes = probed.file_bytes;
        let meta_bytes = probed.graph_meta_bytes();
        assert_eq!(meta_bytes, 24);
        let exact_bytes = file_bytes + meta_bytes;
        assert_eq!(probed.bytes(), exact_bytes);
        assert!(
            file_bytes > 36,
            "expected .spkv file ({file_bytes}) > logical segment (36)"
        );

        for tight in [36u64, file_bytes, exact_bytes - 1] {
            let fresh_dir = tempfile::tempdir().unwrap();
            let res = build_index(
                &snap1,
                "one",
                &cfg1,
                &BuildCtl {
                    budget: tight,
                    progress: &|_| {},
                    cancel: &|| false,
                    files: Some((fresh_dir.path().to_path_buf(), ident1)),
                    load: false,
                    write: true,
                    sequential: true,
                    carry: None,
                    carry_only: false,
                },
                &|_| {},
            )
            .unwrap();
            assert!(
                matches!(res, Outcome::OverBudget(_)),
                "fresh mapping of {exact_bytes} B must return OverBudget under cap {tight}"
            );
        }

        // Exact file_bytes + graph metadata heap bytes budget must succeed.
        let exact_dir = tempfile::tempdir().unwrap();
        let exact = match build_index(
            &snap1,
            "one",
            &cfg1,
            &BuildCtl {
                budget: exact_bytes,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((exact_dir.path().to_path_buf(), ident1)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready at exact budget {exact_bytes}"),
        };
        assert_eq!(exact.bytes(), exact_bytes);

        // 2) Reopened mapped v1 SQ8 and mapped v2 BQ+SQ8 must report `file_bytes + sq8.bytes()`
        //    additively, and decline the separate heap SQ8 table when `file_bytes + sq8` exceeds
        //    the budget while `file_bytes` alone fits.
        let dir2 = tempfile::tempdir().unwrap();
        let store2 = Store::open(dir2.path(), StoreOptions::default()).unwrap();
        let dim = 16usize;
        let n = 64usize;
        let mut nt = String::new();
        for i in 0..n {
            let v: Vec<f32> = (0..dim)
                .map(|d| ((i * 7 + d * 3) as f32 * 0.13).sin() + 0.5)
                .collect();
            nt.push_str(&format!(
                "<urn:q:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store2
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store2.compact().unwrap();
        let snap2 = store2.snapshot();

        // (a) Mapped v1 + separate heap SQ8.
        let sq8_cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            quantization: Quantization::Sq8,
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let sq8_ident = Identity {
            config_hash: sq8_cfg.build_hash(),
            base_seq: 1,
            quads: n as u64,
            terms: n as u64,
        };
        let sq8_dir = tempfile::tempdir().unwrap();
        let built_sq8 = match build_index(
            &snap2,
            "emb_sq8",
            &sq8_cfg,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((sq8_dir.path().to_path_buf(), sq8_ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for SQ8 build"),
        };
        assert!(built_sq8.mapped());
        let sq8_meta = built_sq8.graph_meta_bytes();
        let sq8_heap = built_sq8
            .graph
            .as_ref()
            .unwrap()
            .quant
            .as_ref()
            .unwrap()
            .bytes();
        assert_eq!(
            built_sq8.bytes(),
            built_sq8.file_bytes + sq8_meta + sq8_heap,
            "fresh mapped v1 + SQ8 must account additively"
        );

        let reopened_sq8 = match build_index(
            &snap2,
            "emb_sq8",
            &sq8_cfg,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((sq8_dir.path().to_path_buf(), sq8_ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for SQ8 reopen"),
        };
        assert!(reopened_sq8.mapped());
        assert_eq!(
            reopened_sq8.bytes(),
            reopened_sq8.file_bytes + sq8_meta + sq8_heap,
            "reopened mapped v1 + SQ8 must account additively"
        );

        let tight_sq8 = reopened_sq8.file_bytes + sq8_meta + sq8_heap - 1;
        let reopened_sq8_tight = match build_index(
            &snap2,
            "emb_sq8",
            &sq8_cfg,
            &BuildCtl {
                budget: tight_sq8,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((sq8_dir.path().to_path_buf(), sq8_ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready without SQ8 when file fits"),
        };
        assert!(reopened_sq8_tight.graph.as_ref().unwrap().quant.is_none());
        assert_eq!(
            reopened_sq8_tight.bytes(),
            reopened_sq8_tight.file_bytes + sq8_meta
        );

        // (b) Mapped v2 BQ + separate heap SQ8 rescore table.
        let bq_cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            quantization: Quantization::bq(Some(32), true),
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        let bq_ident = Identity {
            config_hash: bq_cfg.build_hash(),
            base_seq: 1,
            quads: n as u64,
            terms: n as u64,
        };
        let bq_dir = tempfile::tempdir().unwrap();
        let built_bq = match build_index(
            &snap2,
            "emb_bq",
            &bq_cfg,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((bq_dir.path().to_path_buf(), bq_ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for BQ+SQ8 build"),
        };
        assert!(built_bq.mapped());
        let bq_meta = built_bq.graph_meta_bytes();
        let bq_sq8_heap = match built_bq.graph.as_ref().unwrap().quant.as_deref() {
            Some(QuantTable::Bq(bq)) => {
                assert!(bq.is_mapped());
                bq.sq8()
                    .expect("SQ8 rescore table must be attached")
                    .bytes()
            }
            _ => panic!("expected mapped BQ table"),
        };
        assert_eq!(
            built_bq.bytes(),
            built_bq.file_bytes + bq_meta + bq_sq8_heap,
            "fresh mapped v2 BQ + SQ8 rescore must account additively"
        );

        let reopened_bq = match build_index(
            &snap2,
            "emb_bq",
            &bq_cfg,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((bq_dir.path().to_path_buf(), bq_ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for BQ+SQ8 reopen"),
        };
        assert_eq!(
            reopened_bq.bytes(),
            reopened_bq.file_bytes + bq_meta + bq_sq8_heap,
            "reopened mapped v2 BQ + SQ8 rescore must account additively"
        );

        let tight_bq = reopened_bq.file_bytes + bq_meta + bq_sq8_heap - 1;
        let reopened_bq_tight = match build_index(
            &snap2,
            "emb_bq",
            &bq_cfg,
            &BuildCtl {
                budget: tight_bq,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((bq_dir.path().to_path_buf(), bq_ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready with mapped BQ and no SQ8 rescore"),
        };
        match reopened_bq_tight.graph.as_ref().unwrap().quant.as_deref() {
            Some(QuantTable::Bq(bq)) => {
                assert!(bq.is_mapped());
                assert!(
                    bq.sq8().is_none(),
                    "SQ8 rescore must be declined when tight"
                );
            }
            _ => panic!("expected mapped BQ table"),
        }
        assert_eq!(
            reopened_bq_tight.bytes(),
            reopened_bq_tight.file_bytes + bq_meta
        );

        // 3) Many-graph index (4,096 distinct named graphs): retained heap graph metadata
        //    vectors (`graph_rows` + `segment.graphs`, 96 KiB) must be enforced on both
        //    fresh mapped builds and reopens at the exact boundary.
        let dir3 = tempfile::tempdir().unwrap();
        let store3 = Store::open(dir3.path(), StoreOptions::default()).unwrap();
        let n_graphs = 4_096usize;
        let v_lit = crate::vector::canonical(&[1.0, 0.0]);
        let mut nq = String::with_capacity(n_graphs * 96);
        for i in 0..n_graphs {
            nq.push_str(&format!(
                "<urn:mg:{i:04}> <urn:emb> \"{v_lit}\"^^<urn:x-sparkles:vector> <urn:g:{i:04}> .\n"
            ));
        }
        store3
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store3.compact().unwrap();
        let snap3 = store3.snapshot();
        let mg_cfg = VectorIndexConfig {
            hnsw: None,
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:emb", 2)
        };
        let mg_ident = Identity {
            config_hash: mg_cfg.build_hash(),
            base_seq: 1,
            quads: n_graphs as u64,
            terms: (n_graphs * 2 + 2) as u64,
        };
        let mg_probe_dir = tempfile::tempdir().unwrap();
        let probed_mg = match build_index(
            &snap3,
            "many_graphs",
            &mg_cfg,
            &BuildCtl {
                budget: 8 << 20,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((mg_probe_dir.path().to_path_buf(), mg_ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for 4,096-graph probe"),
        };
        assert!(probed_mg.mapped());
        assert_eq!(probed_mg.graph_rows.len(), n_graphs);
        assert_eq!(probed_mg.segment.graphs.len(), n_graphs);
        let mg_meta = probed_mg.graph_meta_bytes();
        assert_eq!(mg_meta, (n_graphs as u64) * 24);
        let exact_mg = probed_mg.file_bytes + mg_meta;
        assert_eq!(probed_mg.bytes(), exact_mg);

        // Fresh build below `file_bytes + mg_meta` (including exact `file_bytes`) must refuse.
        for tight in [probed_mg.file_bytes, exact_mg - 1] {
            let fresh_mg_dir = tempfile::tempdir().unwrap();
            let res = build_index(
                &snap3,
                "many_graphs",
                &mg_cfg,
                &BuildCtl {
                    budget: tight,
                    progress: &|_| {},
                    cancel: &|| false,
                    files: Some((fresh_mg_dir.path().to_path_buf(), mg_ident)),
                    load: false,
                    write: true,
                    sequential: true,
                    carry: None,
                    carry_only: false,
                },
                &|_| {},
            )
            .unwrap();
            assert!(
                matches!(res, Outcome::OverBudget(_)),
                "4,096-graph fresh mapping ({exact_mg} B) must refuse budget {tight}"
            );
        }

        // Fresh build at exact `file_bytes + mg_meta` must succeed.
        let exact_mg_dir = tempfile::tempdir().unwrap();
        let fresh_mg = match build_index(
            &snap3,
            "many_graphs",
            &mg_cfg,
            &BuildCtl {
                budget: exact_mg,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((exact_mg_dir.path().to_path_buf(), mg_ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for 4,096-graph fresh build at exact budget {exact_mg}"),
        };
        assert_eq!(fresh_mg.bytes(), exact_mg);

        // Reopen below `file_bytes + mg_meta` must refuse; exact boundary must succeed.
        for tight in [probed_mg.file_bytes, exact_mg - 1] {
            let res = build_index(
                &snap3,
                "many_graphs",
                &mg_cfg,
                &BuildCtl {
                    budget: tight,
                    progress: &|_| {},
                    cancel: &|| false,
                    files: Some((exact_mg_dir.path().to_path_buf(), mg_ident)),
                    load: true,
                    write: false,
                    sequential: true,
                    carry: None,
                    carry_only: false,
                },
                &|_| {},
            )
            .unwrap();
            assert!(
                matches!(res, Outcome::OverBudget(_)),
                "4,096-graph reopen ({exact_mg} B) must refuse budget {tight}"
            );
        }
        let reopened_mg = match build_index(
            &snap3,
            "many_graphs",
            &mg_cfg,
            &BuildCtl {
                budget: exact_mg,
                progress: &|_| {},
                cancel: &|| false,
                files: Some((exact_mg_dir.path().to_path_buf(), mg_ident)),
                load: true,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap()
        {
            Outcome::Ready(b) => b,
            _ => panic!("expected Ready for 4,096-graph reopen at exact budget {exact_mg}"),
        };
        assert_eq!(reopened_mg.bytes(), exact_mg);
    }

    #[cfg(unix)]
    #[test]
    fn post_rename_sync_dir_failure_cleans_up_published_file_inside_with_files() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let nt = format!(
            "<urn:s0> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&[1.0, 0.0, 0.0, 0.0])
        );
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let cfg = VectorIndexConfig {
            hnsw: None,
            exact_threshold: 0,
            ..VectorIndexConfig::new("urn:emb", 4)
        };
        let ident = Identity {
            config_hash: cfg.build_hash(),
            base_seq: 1,
            quads: 1,
            terms: 2,
        };

        let parent = tempfile::tempdir().unwrap();
        let no_read_dir = parent.path().join("no_read");
        std::fs::create_dir(&no_read_dir).unwrap();
        std::fs::set_permissions(&no_read_dir, std::fs::Permissions::from_mode(0o300)).unwrap();
        let _restore = RestoreMode(no_read_dir.clone());

        // Under root (e.g. privileged containers), `0o300` directories can still be opened
        // for reading, so `sync_dir` would not fail; only assert when `File::open` fails.
        if std::fs::File::open(&no_read_dir).is_ok() {
            return;
        }

        // First verify directly that `write_version_status` reports `published == true`
        // after renaming into the `0o300` directory and failing on `sync_dir`.
        let direct_path = persist::file_of(&no_read_dir, "direct");
        let meta = [4u64, 0, 0, 0, u64::MAX, 0, 0, 0, 0, 0, 0];
        let we = persist::write_version_status(
            &direct_path,
            FILE_VERSION_V1,
            &ident,
            0,
            &[Out::of(&meta)],
        )
        .expect_err("sync_dir on 0o300 directory must fail");
        assert!(
            we.published,
            "rename must have succeeded before sync_dir failed"
        );
        assert!(direct_path.exists());
        std::fs::remove_file(&direct_path).unwrap();

        // Count how many times `cancel` is polled before the post-write check in a normal
        // build, then trip `cancel` on the post-write poll inside `with_files` when
        // `write_file` returns `Err(WriteError { published: true, .. })`.
        let probe_dir = tempfile::tempdir().unwrap();
        let probe_polls = AtomicUsize::new(0);
        assert!(matches!(
            build_index(
                &snap,
                "post_sync",
                &cfg,
                &BuildCtl {
                    budget: 1 << 20,
                    progress: &|_| {},
                    cancel: &|| {
                        probe_polls.fetch_add(1, Ordering::Relaxed);
                        false
                    },
                    files: Some((probe_dir.path().to_path_buf(), ident)),
                    load: false,
                    write: true,
                    sequential: true,
                    carry: None,
                    carry_only: false,
                },
                &|_| {},
            )
            .unwrap(),
            Outcome::Ready(_)
        ));
        // Normal path polls once after `write_file` and once after `read_file`; the
        // pre-`write_file` poll count is `probe_polls - 2`.
        let post_write_poll = probe_polls.load(Ordering::Relaxed).saturating_sub(2);

        let polls = AtomicUsize::new(0);
        let dest = persist::file_of(&no_read_dir, "post_sync");
        let res = build_index(
            &snap,
            "post_sync",
            &cfg,
            &BuildCtl {
                budget: 1 << 20,
                progress: &|_| {},
                cancel: &|| polls.fetch_add(1, Ordering::Relaxed) >= post_write_poll,
                files: Some((no_read_dir.clone(), ident)),
                load: false,
                write: true,
                sequential: true,
                carry: None,
                carry_only: false,
            },
            &|_| {},
        )
        .unwrap();
        assert!(
            matches!(res, Outcome::Cancelled),
            "post-rename sync_dir failure with cancellation must return Outcome::Cancelled"
        );
        assert!(
            !dest.exists(),
            "post-rename sync_dir failure must clean up the already-renamed file inside with_files"
        );
    }
}
