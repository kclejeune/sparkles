//! Packed vectors of a generation: the implicit partitions packed on a predicate's first
//! search, and the configured indexes built in the background ([`build_index`]).

use super::bq::BqTable;
use super::cache::{CacheStats, VectorResultCache};
use super::config::{Quantization, VectorIndexConfig, VectorSkipped};
use super::hnsw::{self, Graph};
use super::persist::{self, FILE_VERSION_V1, FILE_VERSION_V2, Identity, Mapped, Out, Problem, Slice};
use super::pq::PqTable;
use super::quant::{
    F16Table, QUANT_TAG_BQ, QUANT_TAG_F16, QUANT_TAG_PQ, QuantBuild, QuantTable, Sq8Build,
    Sq8Table,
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
        (self.data.len() * 4 + self.norms.len() * 4 + self.ids.len() * 24) as u64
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
    pub file_bytes: u64,
    /// the segment is usable and the graph is still being built
    pub hnsw_pending: bool,
    /// the nodes inserted into the graph since the build ([`super::live`])
    pub live: Arc<super::live::Live>,
    /// the graph was carried over from the previous generation's build
    pub carried: bool,
}

impl Built {
    /// Heap and mapped bytes: the segment, the graph and the live layer of nodes
    /// inserted since the build. Takes the live layer's read lock.
    pub fn bytes(&self) -> u64 {
        self.segment.bytes()
            + self.graph.as_ref().map_or(0, |g| g.bytes())
            + self.node_rows.len() as u64 * 4
            + self.live.read().bytes()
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
}

/// Parsed delta vectors by literal id, and their bytes.
type OverlayCache = (FxHashMap<u64, Option<Arc<[f32]>>>, u64);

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

    /// Bytes of packed vectors and graphs (mapped files count as resident).
    pub fn used_bytes(&self) -> u64 {
        self.by_pred.lock().values().map(|p| p.bytes).sum::<u64>()
            + self.built.read().values().map(|b| b.bytes()).sum::<u64>()
    }

    /// Bytes in use apart from index `name` and the implicit partition of `pred`, which
    /// a build of that index replaces.
    fn used_bytes_without(&self, name: &str, pred: Option<u64>) -> u64 {
        self.by_pred
            .lock()
            .iter()
            .filter(|(p, _)| Some(**p) != pred)
            .map(|(_, v)| v.bytes)
            .sum::<u64>()
            + self
                .built
                .read()
                .iter()
                .filter(|(n, _)| n.as_str() != name)
                .map(|(_, b)| b.bytes())
                .sum::<u64>()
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

    /// Index `name` as built for this generation.
    pub fn built(&self, name: &str) -> Option<Arc<Built>> {
        self.built.read().get(name).cloned()
    }

    /// Install a build of an index (replacing the previous one); the implicit partition
    /// of its predicate goes, as the index's segment replaces it.
    pub(crate) fn install(&self, b: Arc<Built>) {
        if let Some(p) = b.pred {
            self.by_pred.lock().remove(&p);
            self.result_cache.invalidate_pred(p);
        } else {
            self.result_cache.clear();
        }
        self.built.write().insert(b.name.clone(), b);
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
        let add = v.as_ref().map_or(8, |v| v.len() as u64 * 4 + 32);
        if c.1 + add > OVERLAY_CACHE_BYTES {
            c.0.clear();
            c.1 = 0;
        }
        c.1 += add;
        c.0.insert(o, v.clone());
        v
    }

    /// The base vectors of predicate `p` in `snap`'s generation, built on first use
    /// within the memory budget.
    pub fn predicate(&self, snap: &Snapshot, p: u64, budget: u64) -> Result<Arc<PredicateVectors>> {
        if let Some(v) = self.by_pred.lock().get(&p) {
            return Ok(v.clone());
        }
        let packed = pack(snap, p, None, &|_| {}, &|| false, None)?;
        let bytes: u64 = packed.by_dim.values().map(Segment::bytes).sum();
        let used = self.used_bytes();
        if used + bytes > budget {
            // the packed vectors of every predicate share one budget
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: budget,
                requested: used + bytes,
            }));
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
    by_dim: FxHashMap<usize, Segment>,
    /// literals (implicit partitions) or rows (configured indexes) of the datatype that
    /// are not valid vectors
    malformed: u64,
    wrong_dim: u64,
}

/// Literals parsed per batch while packing.
const PARSE_BATCH: usize = 1 << 15;

/// Pack the base rows of predicate `p`: every dimension, or only `only`. The rows whose
/// pair the previous generation's index `known` holds take their vector from it instead
/// of parsing the literal again.
fn pack(
    snap: &Snapshot,
    p: u64,
    only: Option<usize>,
    progress: &dyn Fn(f32),
    cancel: &dyn Fn() -> bool,
    known: Option<&Old<'_>>,
) -> Result<Packed> {
    use rayon::prelude::*;
    let base = snap.perm(Perm::Pso);
    let rows = base.count(&snap.cache, &[p])?;
    let mut keys: Vec<[u64; 3]> = Vec::with_capacity(rows as usize);
    base.for_each_range(&snap.cache, &[p], |b, s, e| {
        for i in s..e {
            let k = b.key(i);
            keys.push([k[1], k[2], k[3]]);
        }
        Ok(())
    })?;
    /// What a literal is to the packing.
    enum Lit {
        Vector(Vec<f32>),
        /// a vector of another dimension than the configured one
        Wrong,
        /// of the vector datatype, but not a valid vector
        Malformed,
    }
    // rows in batches: each batch's literals are parsed in parallel and copied into the
    // segments in row order, so only one batch of parsed vectors is held at a time (a
    // literal in rows of several batches is parsed once per batch)
    let mut by_dim: FxHashMap<usize, Packing> = FxHashMap::default();
    if let Some(d) = only {
        // a configured index: room for every row at once, not doubling as it grows
        let n = keys.len();
        by_dim.insert(
            d,
            (
                Vec::with_capacity(n),
                Vec::with_capacity(n),
                Vec::with_capacity(n * d),
            ),
        );
    }
    let (mut malformed_rows, mut wrong_dim) = (0u64, 0u64);
    let mut malformed_lits: rustc_hash::FxHashSet<u64> = Default::default();
    let total = keys.len().max(1);
    for (bi, batch) in keys.chunks(PARSE_BATCH).enumerate() {
        if cancel() {
            return Err(Error::Cancelled);
        }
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
        let payloads: Vec<u64> = objs.iter().map(|&o| Id(o).payload()).collect();
        let mut raw: Vec<(u64, Vec<u8>)> = Vec::with_capacity(objs.len());
        snap.generation.vocab.get_sorted(&payloads, |pl, key| {
            // only literals of the vector datatype
            if super::is_vector_key(key) {
                raw.push((pl, key.to_vec()));
            }
        });
        let parsed: FxHashMap<u64, Lit> = raw
            .par_iter()
            .map(|(pl, key)| {
                let lit = match from_key(key) {
                    None => Lit::Malformed,
                    Some(v) if only.is_some_and(|d| v.len() != d) => Lit::Wrong,
                    Some(v) => Lit::Vector(v),
                };
                (Id::vocab(*pl).0, lit)
            })
            .collect();
        drop(raw);
        for (k, old) in batch.iter().zip(&olds) {
            if let (Some(o), Some(x)) = (known, old) {
                let (v, n) = o.vector(*x);
                let (ids, norms, data) = by_dim.entry(v.len()).or_default();
                ids.push(*k);
                norms.push(n);
                data.extend_from_slice(v);
                continue;
            }
            match parsed.get(&k[1]) {
                Some(Lit::Vector(v)) => {
                    let (ids, norms, data) = by_dim.entry(v.len()).or_default();
                    ids.push(*k);
                    norms.push(norm(v));
                    data.extend_from_slice(v);
                }
                Some(Lit::Wrong) => wrong_dim += 1,
                Some(Lit::Malformed) => {
                    malformed_rows += 1;
                    malformed_lits.insert(k[1]);
                }
                None => {}
            }
        }
        progress(((bi + 1) * PARSE_BATCH).min(total) as f32 / total as f32);
    }
    let malformed_lits = malformed_lits.len() as u64;
    Ok(Packed {
        by_dim: by_dim
            .into_iter()
            .map(|(d, (ids, norms, data))| {
                let mut graphs: Vec<u64> = ids.iter().map(|r| r[2]).collect();
                graphs.sort_unstable();
                graphs.dedup();
                (
                    d,
                    Segment {
                        dim: d,
                        ids: Slice::Owned(ids),
                        norms: Slice::Owned(norms),
                        data: Slice::Owned(data),
                        graphs,
                    },
                )
            })
            .collect(),
        malformed: if only.is_some() {
            malformed_rows
        } else {
            malformed_lits
        },
        wrong_dim,
    })
}

/// The nodes of a graph over `seg`: the first row of each (subject, vector) run, except
/// rows a metric cannot score (zero norms under cosine).
fn nodes_of(seg: &Segment, metric: Metric) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < seg.rows() {
        if !(metric == Metric::Cosine && seg.norms[i] == 0.0) {
            out.push(i as u32);
        }
        i = seg.run_end(i);
    }
    out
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
fn graph_rows(seg: &Segment) -> Vec<(u64, u64)> {
    let mut m: FxHashMap<u64, u64> = FxHashMap::default();
    for r in seg.ids.iter() {
        *m.entry(r[2]).or_default() += 1;
    }
    let mut v: Vec<(u64, u64)> = m.into_iter().collect();
    v.sort_unstable();
    v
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
}

impl<'a> Old<'a> {
    /// Map the old nodes' terms to the ids of `new`'s generation (`None`: cancelled).
    fn new(
        c: &'a Carry,
        live: &'a super::live::LiveState,
        new: &Snapshot,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Option<Old<'a>> {
        use rayon::prelude::*;
        let graph = c.old.graph.as_deref()?;
        let f = graph.nodes;
        let total = f + live.nodes();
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
        let mut keys: Vec<(u64, u64, u32)> = (0..total as u32)
            .into_par_iter()
            .filter_map(|x| {
                if x.is_multiple_of(4096) && cancel() {
                    return None;
                }
                let (s, o) = if (x as usize) < f {
                    let [s, o, _] = c.old.segment.ids[c.old.node_rows[x as usize] as usize];
                    (s, o)
                } else {
                    live.key(x)
                };
                Some((tr(s)?, tr(o)?, x))
            })
            .collect();
        if cancel() {
            return None;
        }
        keys.par_sort_unstable();
        Some(Old {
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
}

/// A node with no counterpart in a [`CarryMap`].
const NONE: u32 = u32::MAX;

/// Map the nodes of the new segment to `old`'s, or `None` when more than
/// [`CARRY_MAX_CHANGE`] of the nodes differ and the graph is built again instead.
fn carry_map(seg: &Segment, nodes: &[u32], old: &Old<'_>) -> Option<CarryMap> {
    let n = nodes.len();
    let mut old_of_new = vec![NONE; n];
    let mut new_of_old = vec![NONE; old.nodes()];
    for (j, &r) in nodes.iter().enumerate() {
        let [s, o, _] = seg.ids[r as usize];
        if let Some(x) = old.find(s, o)
            && new_of_old[x as usize] == NONE
        {
            old_of_new[j] = x;
            new_of_old[x as usize] = j as u32;
        }
    }
    let fresh: Vec<u32> = (0..n as u32)
        .filter(|&j| old_of_new[j as usize] == NONE)
        .collect();
    let dropped = new_of_old.iter().filter(|&&j| j == NONE).count();
    if n == 0 || (fresh.len() + dropped) as f64 > CARRY_MAX_CHANGE * n as f64 {
        return None;
    }
    Some(CarryMap {
        old_of_new,
        new_of_old,
        fresh,
    })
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
) -> std::result::Result<Graph, ()> {
    use rayon::prelude::*;
    let n = nodes.len();
    let CarryMap {
        old_of_new,
        new_of_old,
        fresh,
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
    (0..n as u32).into_par_iter().for_each(|j| {
        let x = old_of_new[j as usize];
        if x == NONE {
            return;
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
    });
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
    if !b.insert_all(&fresh, ctl) {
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
    if let (Some((dir, ident)), true) = (&ctl.files, ctl.load) {
        let path = persist::file_of(dir, name);
        match read_file(&path, ident, name, cfg, pred) {
            Ok(mut b) => {
                let used = gv.used_bytes_without(name, pred);
                if !attach_quant(&mut b, used, ctl.budget, ctl.cancel) || cancelled() {
                    return Ok(Outcome::Cancelled);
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
                if ctl.write {
                    gv.with_files(|| persist::remove(dir, Some(name)));
                }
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
    let old = match (carry, &old_live) {
        (Some(c), Some(l)) => match Old::new(c, l, snap, ctl.cancel) {
            Some(o) => Some(o),
            None => return Ok(Outcome::Cancelled),
        },
        _ => None,
    };
    // nothing to carry over: the vectors would be packed only to be dropped
    if ctl.carry_only && (old.is_none() || cfg.hnsw.is_none()) {
        return Ok(Outcome::Cancelled);
    }
    let (segment, skipped) = match pred {
        None => (
            Segment {
                dim: cfg.dimension,
                ..Default::default()
            },
            VectorSkipped::default(),
        ),
        Some(p) => {
            let mut packed = match pack(
                snap,
                p,
                Some(cfg.dimension),
                &|f| (ctl.progress)(f * hnsw_share),
                &cancelled,
                old.as_ref(),
            ) {
                Ok(x) => x,
                Err(Error::Cancelled) => return Ok(Outcome::Cancelled),
                Err(e) => return Err(e),
            };
            let seg = packed.by_dim.remove(&cfg.dimension).unwrap_or(Segment {
                dim: cfg.dimension,
                ..Default::default()
            });
            let zero = seg.norms.iter().filter(|&&n| n == 0.0).count() as u64;
            (
                seg,
                VectorSkipped {
                    malformed: packed.malformed,
                    wrong_dimension: packed.wrong_dim,
                    zero_norm: zero,
                },
            )
        }
    };
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    let nodes = match cfg.hnsw {
        Some(_) => nodes_of(&segment, cfg.metric),
        None => Vec::new(),
    };
    let graph_estimate = cfg.hnsw.map_or(0, |h| {
        nodes.len() as u64 * ((2 * h.m as u64 + 1) * 4 + 4) * 11 / 10
    });
    let need = segment.bytes() + graph_estimate;
    let used = gv.used_bytes_without(name, pred);
    if used + need > ctl.budget {
        return Ok(Outcome::OverBudget(format!(
            "index {name} needs {need} bytes; {} of {} bytes are free (--vector-memory-mb)",
            ctl.budget.saturating_sub(used),
            ctl.budget
        )));
    }
    let segment = Arc::new(segment);
    let graph_rows = Arc::new(graph_rows(&segment));
    let mut built = Built {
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
        hnsw_pending: cfg.hnsw.is_some(),
        live: Default::default(),
        carried: false,
    };
    if let Some(h) = cfg.hnsw {
        partial(Arc::new(Built {
            node_rows: Arc::new(Slice::Owned(Vec::new())),
            ..clone_meta(&built)
        }));
        let seg_space = SegSpace {
            seg: &segment,
            nodes: &nodes,
            metric: cfg.metric,
        };
        // which old node each node continues, decided before the half-precision copy so
        // a declined carry on a compaction's thread makes no copy; a carry this
        // generation declined before is not tried again
        let map = match &old {
            Some(o) if !gv.carry_declined(name) => match carry_map(&segment, &nodes, o) {
                Some(m) => Some(m),
                None => {
                    gv.decline_carry(name);
                    None
                }
            },
            _ => None,
        };
        if ctl.carry_only && map.is_none() {
            // the background build after the switch builds the graph
            return Ok(Outcome::Cancelled);
        }
        // the half-precision copy only when it fits in the budget beside the index and
        // the builder's link distances, one `f32` per link slot, which the build holds
        // while it runs and which take about as much as the graph's links
        let half_bytes = (nodes.len() * segment.dim * 2) as u64;
        let dist_bytes = graph_estimate;
        let half = (used + need + dist_bytes + half_bytes <= ctl.budget)
            .then(|| HalfSpace::new(&segment, &nodes, cfg.metric))
            .flatten();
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
        let carried = match (&old, map) {
            (Some(o), Some(map)) => match carry_graph(&nodes, space, &params, o, map, &hctl) {
                Ok(g) => Some(g),
                Err(()) => return Ok(Outcome::Cancelled),
            },
            _ => None,
        };
        built.carried = carried.is_some();
        let mut g = match carried {
            Some(g) => g,
            None => match Graph::build(space, &params, &hctl) {
                Some(g) => g,
                None => return Ok(Outcome::Cancelled),
            },
        };
        drop(half);
        let base_bytes = segment
            .bytes()
            .saturating_add(g.bytes())
            .saturating_add((nodes.len() as u64).saturating_mul(4));
        match QuantTable::build(
            cfg.quantization,
            &segment,
            &nodes,
            cfg.metric,
            used.saturating_add(base_bytes),
            ctl.budget,
            ctl.cancel,
        ) {
            QuantBuild::Ready(table) => g.quant = Some(Arc::new(table)),
            QuantBuild::None => {}
            QuantBuild::Cancelled => return Ok(Outcome::Cancelled),
        }
        if cancelled() {
            return Ok(Outcome::Cancelled);
        }
        built.live = Arc::new(super::live::Live::new(g.nodes, segment.dim));
        built.graph = Some(Arc::new(g));
        built.node_rows = Arc::new(Slice::Owned(nodes));
        built.hnsw_pending = false;
    }
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    built.built_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if let (Some((dir, ident)), true) = (&ctl.files, ctl.write) {
        let path = persist::file_of(dir, name);
        let written = gv.with_files(|| {
            if cancelled() {
                return None;
            }
            let r = write_file(&path, ident, &built)
                .map_err(|e| e.to_string())
                .and_then(|()| read_file(&path, ident, name, cfg, pred).map_err(|p| p.to_string()));
            if r.is_err() || cancelled() {
                persist::remove(dir, Some(name));
                if cancelled() {
                    return None;
                }
            }
            Some(r)
        });
        match written.flatten() {
            Some(Ok(mut b)) => {
                if cancelled() {
                    gv.with_files(|| persist::remove(dir, Some(name)));
                    return Ok(Outcome::Cancelled);
                }
                // Keep in-memory quantization tables that are not persisted in `.spkv`
                // (SQ8, or the optional SQ8 rescore table attached to a mapped BQ table).
                if let (Some(src), Some(dst)) = (
                    built.graph.as_ref().and_then(|g| g.quant.clone()),
                    b.graph.as_mut().and_then(Arc::get_mut),
                ) {
                    if dst.quant.is_none() {
                        dst.quant = Some(src);
                    } else if let (
                        QuantTable::Bq(src_bq),
                        Some(QuantTable::Bq(dst_bq)),
                    ) = (src.as_ref(), dst.quant.as_mut().and_then(Arc::get_mut))
                    {
                        dst_bq.set_sq8(src_bq.sq8_arc());
                    }
                }
                b.opened = false;
                b.built_ms = built.built_ms;
                b.carried = built.carried;
                return Ok(Outcome::Ready(Arc::new(b)));
            }
            Some(Err(e)) => tracing::warn!(
                target: "sparkles::vector::index",
                "cannot write vector index file {}: {e}; the index stays in memory",
                path.display()
            ),
            None => {}
        }
    }
    if cancelled() {
        return Ok(Outcome::Cancelled);
    }
    Ok(Outcome::Ready(Arc::new(built)))
}

/// Attach or complete the configured quantization table on `b`'s graph when it fits in
/// `budget`. Returns `false` if `cancel` tripped while building the table.
fn attach_quant(
    b: &mut Built,
    used_without: u64,
    budget: u64,
    cancel: &(dyn Fn() -> bool + Sync),
) -> bool {
    if cancel() {
        return false;
    }
    if b.graph.is_none() {
        return true;
    }
    // If `.spkv` v2 already mapped a BQ table and `sq8_rescore` is enabled, attach its
    // optional in-memory SQ8 rescore table within budget.
    if let Quantization::Bq {
        sq8_rescore: true, ..
    } = b.config.quantization
        && let Some(g) = b.graph.as_ref()
        && let Some(QuantTable::Bq(bq)) = g.quant.as_deref()
    {
        if bq.sq8().is_some() {
            return true;
        }
        let Some(sq8_est) = Sq8Table::estimated_bytes(b.node_rows.len(), b.segment.dim) else {
            return true;
        };
        if used_without
            .saturating_add(b.bytes())
            .saturating_add(sq8_est)
            > budget
        {
            return true;
        }
        return match Sq8Table::build(&b.segment, &b.node_rows, b.config.metric, cancel) {
            Sq8Build::Ready(table) => {
                if let Some(g) = b.graph.as_mut().and_then(Arc::get_mut)
                    && let Some(QuantTable::Bq(bq)) = g.quant.as_mut().and_then(Arc::get_mut)
                {
                    bq.set_sq8(Some(Arc::new(table)));
                }
                true
            }
            Sq8Build::Ineligible => true,
            Sq8Build::Cancelled => false,
        };
    }
    if b.graph.as_ref().is_some_and(|g| g.quant.is_some()) {
        return true;
    }
    match QuantTable::build(
        b.config.quantization,
        &b.segment,
        &b.node_rows,
        b.config.metric,
        used_without.saturating_add(b.bytes()),
        budget,
        cancel,
    ) {
        QuantBuild::Ready(table) => {
            if let Some(g) = b.graph.as_mut().and_then(Arc::get_mut) {
                g.quant = Some(Arc::new(table));
            }
            true
        }
        QuantBuild::None => true,
        QuantBuild::Cancelled => false,
    }
}

/// A copy of `b` sharing its parts.
fn clone_meta(b: &Built) -> Built {
    Built {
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
        hnsw_pending: b.hnsw_pending,
        live: b.live.clone(),
        carried: b.carried,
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

fn write_file(path: &std::path::Path, ident: &Identity, b: &Built) -> Result<()> {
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
    let persist_quant = g.and_then(|g| g.quant.as_deref()).filter(|q| q.persists_in_spkv());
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
            QuantTable::Sq8(_) => {}
        }
    }
    let mut sections = vec![
        Out::of(&meta),
        Out::of(&seg.ids),
        Out::of(&seg.norms),
        Out::of(&seg.data),
    ];
    if let Some(g) = g {
        sections.push(Out::of(&b.node_rows));
        sections.push(Out::of(&g.level0));
        for (ns, ls) in &g.upper {
            sections.push(Out::of(ns));
            sections.push(Out::of(ls));
        }
    }
    if let Some(q) = persist_quant {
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
            QuantTable::Sq8(_) => {}
        }
        persist::write_version(path, FILE_VERSION_V2, ident, seg.rows() as u64, &sections)
    } else {
        persist::write(path, ident, seg.rows() as u64, &sections)
    }
}

fn read_file(
    path: &std::path::Path,
    ident: &Identity,
    name: &str,
    cfg: &VectorIndexConfig,
    pred: Option<u64>,
) -> std::result::Result<Built, Problem> {
    let bad = |m: &str| Problem::Unusable(m.to_string());
    let f = Mapped::open(path, Some(ident), false)?;
    let meta: Slice<u64> = f.slice(0).ok_or_else(|| bad("bad meta section"))?;
    if meta.len() < META_WORDS + 1 {
        return Err(bad("short meta section"));
    }
    let dim = meta[0] as usize;
    let file_pred = (meta[4] != u64::MAX).then_some(meta[4]);
    if dim != cfg.dimension || file_pred != pred {
        return Err(bad("built for another predicate or dimension"));
    }
    let ngraphs = meta[META_WORDS] as usize;
    if meta.len() != META_WORDS + 1 + 2 * ngraphs {
        return Err(bad("bad meta section"));
    }
    let graph_rows: Vec<(u64, u64)> = (0..ngraphs)
        .map(|i| (meta[META_WORDS + 1 + 2 * i], meta[META_WORDS + 2 + 2 * i]))
        .collect();
    let graphs: Vec<u64> = graph_rows.iter().map(|&(g, _)| g).collect();
    let rows = f.rows as usize;
    let seg = Segment {
        dim,
        ids: f.slice(1).ok_or_else(|| bad("bad ids section"))?,
        norms: f.slice(2).ok_or_else(|| bad("bad norms section"))?,
        data: f.slice(3).ok_or_else(|| bad("bad data section"))?,
        graphs,
    };
    if seg.ids.len() != rows || seg.norms.len() != rows || seg.data.len() != rows * dim {
        return Err(bad("sections disagree with the row count"));
    }
    let has_graph = meta[5] == 1;
    if has_graph != cfg.hnsw.is_some() {
        return Err(bad("built with another graph setting"));
    }
    let (graph, node_rows) = if has_graph {
        let (m, entry, top, nodes) = (
            meta[6] as usize,
            meta[7] as u32,
            meta[8] as usize,
            meta[9] as usize,
        );
        let base_sections = 6 + 2 * top;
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
        let quant = if f.version == FILE_VERSION_V2 && f.sections() > base_sections {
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
                    let qdim = qmeta[1] as usize;
                    let qnodes = qmeta[2] as usize;
                    if qdim != dim || qnodes != nodes {
                        return Err(bad("f16 quantization dimensions disagree"));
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
                    let qdim = qmeta[1] as usize;
                    let qnodes = qmeta[2] as usize;
                    let words = qmeta[3] as usize;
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
                    let qdim = qmeta[1] as usize;
                    let qnodes = qmeta[2] as usize;
                    let qm = qmeta[3] as usize;
                    let qk = qmeta[4] as usize;
                    let qbits = qmeta[5] as u8;
                    if qdim != dim
                        || qnodes != nodes
                        || qm != PqTable::resolve_subspaces(dim, subspaces)
                        || qbits != bits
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
    Ok(Built {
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
        file_bytes: f.file_len(),
        hnsw_pending: false,
        live,
        carried: false,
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

        // 1) Fresh build: allow packing and HNSW construction to finish (320 nodes < 4096
        // progress interval, so HNSW checks cancel once at end of insert_all -> 4 polls
        // total before SQ8), then trip cancel during SQ8 quantization.
        let polls = AtomicUsize::new(0);
        let cancel_on_sq8 = || polls.fetch_add(1, Ordering::Relaxed) >= 5;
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
        let outcome = build_index(&snap, "emb", &cfg, &ctl, &|_| {}).unwrap();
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

        // 3) Mapped build path: allow initial `attach_sq8` + `Sq8Table::build` entry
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
                Quantization::Sq8 => assert!(matches!(g.quant.as_deref(), Some(QuantTable::Sq8(_)))),
                Quantization::F16 => assert!(matches!(g.quant.as_deref(), Some(QuantTable::F16(_)))),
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
                                graph_dist(metric, q, qn, seg.row(i as usize), seg.norms[i as usize]),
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
        eprintln!("[f16-recall] Euclidean offset=0: f32={euc0_f32:.4}, raw_f16={euc0_f16:.4}, severe_offset={euc0_severe}");
        assert!(!euc0_severe);
        assert!(euc0_f32 >= 0.95 && euc0_f16 >= 0.95);

        // Large-offset Euclidean (offset=5000: binary16 ULP=4.0 destroys ±0.5 spread):
        // guard flags severe offset so production build falls back to f32 and keeps recall >= 0.95.
        let (euc5k_f32, euc5k_f16, euc5k_severe) = measure(Metric::Euclidean, 5000.0);
        eprintln!("[f16-recall] Euclidean offset=5000: f32={euc5k_f32:.4}, raw_f16={euc5k_f16:.4}, severe_offset={euc5k_severe}");
        assert!(euc5k_severe, "offset=5000 Euclidean must trigger HalfSpace f32 fallback");
        assert!(euc5k_f32 >= 0.95);
        assert!(euc5k_f16 < euc5k_f32, "raw f16 degrades on extreme Euclidean offset");

        // Centered Dot: f16 preserves high recall and is NOT flagged.
        let (dot0_f32, dot0_f16, dot0_severe) = measure(Metric::Dot, 0.0);
        eprintln!("[f16-recall] Dot offset=0: f32={dot0_f32:.4}, raw_f16={dot0_f16:.4}, severe_offset={dot0_severe}");
        assert!(!dot0_severe);
        assert!(dot0_f32 >= 0.95 && dot0_f16 >= 0.95);

        // Large-offset Dot (offset=5000): guard flags severe offset so production build
        // falls back to f32 and keeps recall >= 0.95.
        let (dot5k_f32, dot5k_f16, dot5k_severe) = measure(Metric::Dot, 5000.0);
        eprintln!("[f16-recall] Dot offset=5000: f32={dot5k_f32:.4}, raw_f16={dot5k_f16:.4}, severe_offset={dot5k_severe}");
        assert!(dot5k_severe, "offset=5000 Dot must trigger HalfSpace f32 fallback");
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
        assert!(max_polls >= 4, "expected multiple cancel polls, got {max_polls}");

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
}
