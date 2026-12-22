//! Hierarchical navigable small world graphs (Malkov & Yashunin, "Efficient and robust
//! approximate nearest neighbor search using Hierarchical Navigable Small World graphs",
//! arXiv:1603.09320, IEEE TPAMI 2020).
//!
//! The graph holds only links between node numbers. The vectors stay in the segment the
//! graph was built over, and the caller supplies distances, so the index adds about
//! `(2M + 1) · 4` bytes per node to the packed vectors instead of a second copy of them.
//!
//! * **Levels** are drawn from `⌊−ln(U) · mL⌋` with `mL = 1/ln(M)` (§4), from a hash of
//!   the node number and a seed, so a build is reproducible up to the order in which
//!   parallel insertions meet. A sequential build (`Params::sequential`) inserts the
//!   nodes in order and gives the same graph every time.
//! * **Insertion** follows Algorithm 1: a greedy descent (`ef = 1`) through the layers
//!   above the node's level, then a search with `efConstruction` per layer from there
//!   down, neighbours chosen by the heuristic of Algorithm 4 (a candidate is kept only if
//!   it is closer to the new node than to every neighbour kept so far, and free places go
//!   to the nearest pruned candidates), and reverse links shrunk by the same heuristic.
//!   Layer 0 keeps up to `2M` links, the others `M`. Insertions run in parallel
//!   ([`Builder`]). A writer locks the node whose links it changes, and readers load the
//!   links without a lock, so the many reads of a build do not contend for the nodes
//!   near the entry point.
//! * **Search** is Algorithm 5 with Algorithm 2 per layer. A filter decides which nodes
//!   may be results; rejected nodes are still traversed, so the graph stays connected.
//!   [`search`] runs over any [`Layers`], so a frozen graph and the nodes inserted into it
//!   since (`vector::live`) are searched as one graph.
//! * **Frozen form.** After the build the links are packed: layer 0 with a fixed stride
//!   of `2M + 1` words (a count, then the links) per node, and each upper layer as its
//!   sorted node numbers plus `M + 1` words per node. Both can be mapped from a file.

use super::persist::Slice;
use super::quant::QuantTable;
use parking_lot::Mutex;
use rayon::prelude::*;
use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering as Mem};

/// Build parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    /// links per node on the upper layers (`2M` on layer 0)
    pub m: usize,
    /// candidates kept while inserting
    pub ef_construction: usize,
    pub seed: u64,
    /// insert one node at a time, in order: the graph then does not depend on how
    /// threads are scheduled (tests)
    pub sequential: bool,
}

impl Params {
    /// The most links a node keeps on layer `l`.
    pub fn cap(&self, l: usize) -> usize {
        if l == 0 {
            2 * self.m.max(2)
        } else {
            self.m.max(2)
        }
    }
}

/// What a graph is built over: `len` nodes and the distance between two of them (lower is
/// nearer; it need not be a metric).
#[allow(clippy::len_without_is_empty)]
pub trait Space: Sync {
    fn len(&self) -> usize;
    fn dist(&self, a: u32, b: u32) -> f32;
    /// Hint that node `a`'s vector is read soon (a build calls it for the neighbours a
    /// search is about to score, so their rows load while it scores others).
    fn prefetch(&self, _a: u32) {}
}

/// A graph to search: its nodes, entry point and links.
#[allow(clippy::len_without_is_empty)]
pub trait Layers {
    /// Node numbers are below this.
    fn len(&self) -> usize;
    /// The entry point and the highest layer (`None`: no nodes).
    fn entry(&self) -> Option<(u32, usize)>;
    /// Append node `x`'s neighbours on layer `l` to `out`.
    fn links(&self, l: usize, x: u32, out: &mut Vec<u32>);
    /// Borrow immutable neighbours. Mutable and external layers may use
    /// the copying interface by leaving this method at its default.
    #[doc(hidden)]
    fn borrowed_links(&self, _l: usize, _x: u32) -> Option<&[u32]> {
        None
    }
}

/// A distance and a node, ordered by distance, then node.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Near(pub f32, pub u32);

impl Eq for Near {}

impl PartialOrd for Near {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Near {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.total_cmp(&o.0).then(self.1.cmp(&o.1))
    }
}

/// A frozen graph.
#[derive(Default)]
pub struct Graph {
    pub m: usize,
    pub entry: u32,
    /// the highest layer
    pub top: usize,
    pub nodes: usize,
    /// per node: the link count, then up to `2M` links
    pub level0: Slice<u32>,
    /// per upper layer (1..=top): its sorted nodes, and `M + 1` words per node
    pub upper: Vec<(Slice<u32>, Slice<u32>)>,
    /// optional quantized copy of the base nodes (SQ8, F16, BQ, or PQ) for fast traversal
    pub(crate) quant: Option<Arc<QuantTable>>,
}

/// Compact node-indexed predicate bitmask (1 bit per node; 1M nodes = 125 KiB in L2 cache).
pub(crate) struct NodeMask {
    words: Vec<u64>,
    len: usize,
    count: usize,
}

impl NodeMask {
    /// Heap bytes needed for a mask covering `len` nodes (`None` on overflow).
    pub(crate) fn bytes_for(len: usize) -> Option<u64> {
        (len.div_ceil(64) as u64).checked_mul(size_of::<u64>() as u64)
    }

    pub(crate) fn new(len: usize) -> Self {
        NodeMask {
            words: vec![0u64; len.div_ceil(64)],
            len,
            count: 0,
        }
    }

    #[inline]
    pub(crate) fn set(&mut self, i: u32) {
        let idx = i as usize;
        if idx < self.len {
            let w = &mut self.words[idx >> 6];
            let bit = 1u64 << (idx & 63);
            if (*w & bit) == 0 {
                *w |= bit;
                self.count += 1;
            }
        }
    }

    /// A mask covering `len` nodes whose first `prefix.len` bits are copied from
    /// `prefix` (word copies, no per-bit work); `len` must cover `prefix`.
    pub(crate) fn with_prefix(len: usize, prefix: &NodeMask) -> Self {
        debug_assert!(prefix.len <= len);
        let mut words = vec![0u64; len.div_ceil(64)];
        let n = prefix.words.len().min(words.len());
        words[..n].copy_from_slice(&prefix.words[..n]);
        NodeMask {
            words,
            len,
            count: prefix.count,
        }
    }

    #[inline]
    pub(crate) fn unset(&mut self, i: u32) {
        let idx = i as usize;
        if idx < self.len {
            let w = &mut self.words[idx >> 6];
            let bit = 1u64 << (idx & 63);
            if (*w & bit) != 0 {
                *w &= !bit;
                self.count -= 1;
            }
        }
    }

    /// Heap bytes of the mask's words.
    pub(crate) fn heap_bytes(&self) -> u64 {
        (self.words.capacity() as u64).saturating_mul(size_of::<u64>() as u64)
    }

    #[inline]
    pub(crate) fn get(&self, i: u32) -> bool {
        let idx = i as usize;
        idx < self.len && ((self.words[idx >> 6] >> (idx & 63)) & 1) != 0
    }

    #[inline]
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// Pick up to `max_seeds` evenly distributed accepted node IDs from the mask, polling
    /// `check` every 4,096 words scanned so sparse masks respect cancellation.
    pub(crate) fn sample_seeds(
        &self,
        max_seeds: usize,
        out: &mut Vec<u32>,
        check: &dyn Fn() -> crate::error::Result<()>,
    ) -> crate::error::Result<()> {
        if self.count == 0 || max_seeds == 0 || self.words.is_empty() {
            return Ok(());
        }
        let want = max_seeds.min(self.count);
        let wlen = self.words.len();
        let mut examined = 0usize;
        if wlen <= want {
            for (wi, &word) in self.words.iter().enumerate() {
                if examined & 4095 == 4095 {
                    check()?;
                }
                examined += 1;
                let mut w = word;
                while w != 0 && out.len() < want {
                    let id = (wi << 6) + w.trailing_zeros() as usize;
                    if id < self.len {
                        out.push(id as u32);
                    }
                    w &= w - 1;
                }
                if out.len() >= want {
                    break;
                }
            }
            return Ok(());
        }
        for b in 0..want {
            let lo = b * wlen / want;
            let hi = (b + 1) * wlen / want;
            for (wi, &word) in self.words[lo..hi].iter().enumerate() {
                if examined & 4095 == 4095 {
                    check()?;
                }
                examined += 1;
                if word != 0 {
                    let id = ((lo + wi) << 6) + word.trailing_zeros() as usize;
                    if id < self.len {
                        out.push(id as u32);
                        break;
                    }
                }
            }
        }
        if out.len() < want {
            for (wi, &word) in self.words.iter().enumerate() {
                if examined & 4095 == 4095 {
                    check()?;
                }
                examined += 1;
                let mut w = word;
                while w != 0 && out.len() < want {
                    let id = ((wi << 6) + w.trailing_zeros() as usize) as u32;
                    if (id as usize) < self.len && !out.contains(&id) {
                        out.push(id);
                    }
                    w &= w - 1;
                }
                if out.len() >= want {
                    break;
                }
            }
        }
        Ok(())
    }
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Maximum HNSW layer index (levels are clamped to `0..=MAX_LEVEL`).
pub(crate) const MAX_LEVEL: usize = 24;

/// The level of node `i`: a hash of its number and the seed, so it does not depend on
/// the order of insertion.
pub(crate) fn level_of(i: u32, p: &Params) -> usize {
    let u = ((splitmix(p.seed ^ splitmix(i as u64)) >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    let ml = 1.0 / (p.m.max(2) as f64).ln();
    ((-u.ln() * ml) as usize).min(MAX_LEVEL)
}

thread_local! {
    /// visit marks: per-node stamp (`base | 1` = scored, `base | 2` = 2-hop expanded),
    /// and the current base stamp (always a non-zero multiple of 4).
    /// Keep only a pointer in the native addon TLS segment. Each vector worker
    /// allocates the arena header on first use and reuses it across searches.
    static VISITED: Box<RefCell<(Vec<u32>, u32, bool)>> = Box::default();
}

// Large searches start with 4096 (node, stamped flags) slots. Above
// half load, migrate both independent flags to two packed bits per node.
// Reserve the fallback up front, but allocate it only on transition.
const VISIT_SLOTS: usize = 4096;
const SPARSE_FROM: usize = 65536;

fn arena_len(n: usize) -> usize {
    if n >= SPARSE_FROM { VISIT_SLOTS * 2 } else { n }
}

fn fallback_bytes(n: usize) -> u64 {
    if n >= SPARSE_FROM {
        n.div_ceil(4) as u64
    } else {
        0
    }
}

struct VisitState<'a> {
    marks: &'a mut [u32],
    base: u32,
    n: usize,
    used: usize,
    packed: Vec<u8>,
}

impl VisitState<'_> {
    #[inline]
    fn mark_scored(&mut self, i: u32) -> bool {
        self.mark(i, 1)
    }

    #[inline]
    fn mark_two_hop(&mut self, i: u32) -> bool {
        self.mark(i, 2)
    }

    #[inline]
    fn mark(&mut self, i: u32, flag: u32) -> bool {
        let index = i as usize;
        if index >= self.n {
            return false;
        }
        if self.n < SPARSE_FROM {
            let m = &mut self.marks[index];
            let flags = if *m & !3 == self.base { *m } else { self.base };
            *m = flags | flag;
            return flags & flag == 0;
        }
        if self.used < VISIT_SLOTS / 2 {
            let mut h = (i.wrapping_mul(0x9e37_79b9) >> (32 - VISIT_SLOTS.ilog2())) as usize;
            loop {
                let at = 2 * h;
                let m = self.marks[at + 1];
                if m & !3 != self.base {
                    self.marks[at] = i;
                    self.marks[at + 1] = self.base | flag;
                    self.used += 1;
                    return true;
                }
                if self.marks[at] == i {
                    self.marks[at + 1] |= flag;
                    return m & flag == 0;
                }
                h = (h + 1) & (VISIT_SLOTS - 1);
            }
        }
        if self.packed.is_empty() {
            self.packed = vec![0; self.n.div_ceil(4)];
            for pair in self.marks.as_chunks::<2>().0 {
                if pair[1] & !3 == self.base {
                    let node = pair[0] as usize;
                    self.packed[node / 4] |= ((pair[1] & 3) as u8) << (node % 4 * 2);
                }
            }
        }
        let mask = (flag as u8) << (index % 4 * 2);
        let byte = &mut self.packed[index / 4];
        let fresh = *byte & mask == 0;
        *byte |= mask;
        fresh
    }
}

/// Grow the thread-local visited arena to at least `n` entries under the caller's active
/// reallocation reservation before any later allocations drop the old-buffer charge.
fn ensure_visited(n: usize) {
    VISITED.with(|v| {
        let mut v = v.borrow_mut();
        let (marks, stamp, sparse) = &mut *v;
        if marks.len() < n {
            marks.clear();
            marks.resize(n, 0);
            *sparse = false;
            *stamp = 0;
        }
    });
}

fn with_visit_state<R>(nodes: usize, f: impl FnOnce(&mut VisitState<'_>) -> R) -> R {
    let n = arena_len(nodes);
    VISITED.with(|v| {
        let mut v = v.borrow_mut();
        let (marks, stamp, sparse) = &mut *v;
        let next_sparse = nodes >= SPARSE_FROM;
        if *sparse && !next_sparse {
            // Even slots contain arbitrary IDs and cannot be read as stamps.
            marks[..VISIT_SLOTS * 2].fill(0);
        }
        *sparse = next_sparse;
        if marks.len() < n {
            // Construction charges one arena. Discard an undersized one
            // before allocating the replacement, with no geometric slack.
            if marks.capacity() < n {
                *marks = Vec::new();
                marks.reserve_exact(n);
            }
            marks.clear();
            marks.resize(n, 0);
            *stamp = 0;
        }
        *stamp = stamp.wrapping_add(4);
        if *stamp == 0 {
            marks.fill(0);
            *stamp = 4;
        }
        let mut state = VisitState {
            marks: &mut marks[..n],
            base: *stamp,
            n: nodes,
            used: 0,
            packed: Vec::new(),
        };
        f(&mut state)
    })
}

/// Run `f` with an empty visited set over `n` nodes.
pub(crate) fn with_visited<R>(n: usize, f: impl FnOnce(&mut dyn FnMut(u32) -> bool) -> R) -> R {
    with_visit_state(n, |st| {
        let mut visit = |i: u32| st.mark_scored(i);
        f(&mut visit)
    })
}

/// A construction pass reserves one visited arena, the initial beam
/// and link buffers per active worker. A larger frontier is admitted
/// on demand, without truncating candidates or changing their order.
pub(super) struct Workers {
    slots: usize,
    retained: crate::store::caches::Retained,
    lease: Option<sparkles_budget::MemoryLease>,
    refused: AtomicU64,
}

impl Workers {
    fn unlimited() -> Self {
        Self {
            slots: usize::MAX,
            retained: Default::default(),
            lease: None,
            refused: AtomicU64::new(0),
        }
    }

    pub(super) fn reserve(
        retained: &crate::store::caches::Retained,
        nodes: usize,
        ef: usize,
        m: usize,
        desired: usize,
        extra: u64,
    ) -> Result<Self, u64> {
        let marks = (arena_len(nodes) as u64)
            .checked_mul(size_of::<u32>() as u64)
            .and_then(|bytes| bytes.checked_add(fallback_bytes(nodes)))
            .ok_or(u64::MAX)?;
        // Two beams of candidates, best hits, entry points and selection.
        let per = (ef.max(m) as u64)
            .checked_mul(5)
            .and_then(|n| n.checked_add(2))
            .and_then(|n| n.checked_mul(size_of::<Near>() as u64))
            .and_then(|n| n.checked_add((m.max(32) as u64).checked_mul(64)?))
            .and_then(|n| n.checked_add(marks))
            .and_then(|n| n.checked_add(extra))
            .ok_or(u64::MAX)?;
        let mut slots = desired;
        loop {
            if let Some(bytes) = per.checked_mul(slots as u64)
                && let Ok(lease) = retained.reserve(bytes)
            {
                return Ok(Self {
                    slots: slots.max(1),
                    retained: retained.clone(),
                    lease,
                    refused: AtomicU64::new(0),
                });
            }
            if slots <= 1 {
                return Err(per);
            }
            slots = slots.div_ceil(2);
        }
    }

    /// Each admitted task owns its first item, then pulls from a common
    /// queue. Splitting an indexed iterator by minimum length can leave
    /// almost half the worker credit idle when Rayon bisects a range.
    pub(super) fn try_for_each(
        &self,
        len: usize,
        f: impl Fn(usize, usize) -> Option<()> + Sync,
    ) -> Option<()> {
        let slots = self.slots.min(rayon::current_num_threads()).min(len);
        if slots <= 1 {
            return (0..len).try_for_each(|i| f(0, i));
        }
        let next = AtomicUsize::new(slots);
        let stopped = AtomicBool::new(false);
        (0..slots).into_par_iter().try_for_each(|slot| {
            let mut i = slot;
            while i < len && !stopped.load(Mem::Relaxed) {
                if f(slot, i).is_none() {
                    stopped.store(true, Mem::Relaxed);
                    return None;
                }
                i = next.fetch_add(1, Mem::Relaxed);
            }
            Some(())
        })
    }

    /// Each row has a single writer. Per-row locks give dynamically
    /// scheduled tasks safe mutable access without a shared output lock.
    pub(super) fn try_update<T: Send>(
        &self,
        rows: impl ExactSizeIterator<Item = T>,
        update: impl Fn(usize, &mut T) -> Option<()> + Sync,
    ) -> Option<Vec<T>> {
        let rows: Vec<_> = rows.map(Mutex::new).collect();
        self.try_for_each(rows.len(), |_, i| update(i, &mut rows[i].lock()))?;
        Some(rows.into_iter().map(Mutex::into_inner).collect())
    }

    pub(super) fn bytes(&self) -> u64 {
        self.lease.as_ref().map_or(0, |l| l.bytes())
    }

    pub(super) fn refused(&self) -> u64 {
        self.refused.load(Mem::Relaxed)
    }

    pub(super) fn layer(
        &self,
        n: usize,
        eps: &[Near],
        ef: usize,
        m: usize,
        dist: &dyn Fn(u32) -> f32,
        links: &dyn Fn(u32, &mut Vec<u32>),
    ) -> Option<Vec<Near>> {
        let mut growth = None;
        let mut initial = None;
        with_visited(n, |visit| {
            search_layer_admitted(
                eps,
                ef,
                dist,
                None,
                &|_| {},
                &|x, out| {
                    links(x, out);
                    None
                },
                &|_| Ok(true),
                visit,
                m * 2,
                &|| Ok(()),
                |bytes| {
                    let more = bytes - *initial.get_or_insert(bytes);
                    if more == 0 {
                        return Ok(());
                    }
                    self.retained.resize(&mut growth, more).inspect_err(|_| {
                        self.refused.fetch_max(more, Mem::Relaxed);
                    })
                },
            )
            .ok()
        })
    }
}

/// Algorithm 2: the `ef` nearest accepted nodes reachable from `eps` on one layer,
/// nearest first. `links(node, out)` appends a node's neighbours on the layer.
pub(crate) fn search_layer(
    eps: &[Near],
    ef: usize,
    dist: &dyn Fn(u32) -> f32,
    links: &dyn Fn(u32, &mut Vec<u32>),
    accept: &dyn Fn(u32) -> bool,
    visit: &mut dyn FnMut(u32) -> bool,
) -> Vec<Near> {
    let accept_ok = |x: u32| Ok(accept(x));
    search_layer_admitted(
        eps,
        ef,
        dist,
        None,
        &|_| {},
        &|x, out| {
            links(x, out);
            None
        },
        &accept_ok,
        visit,
        64,
        &|| Ok(()),
        |_| Ok(()),
    )
    .expect("unlimited graph search")
}

type BatchDistance<'a> = &'a dyn Fn(&[u32]) -> Option<[f32; 8]>;

#[allow(clippy::too_many_arguments)]
fn search_layer_admitted<'g>(
    eps: &[Near],
    ef: usize,
    dist: &(impl Fn(u32) -> f32 + ?Sized),
    batch: Option<BatchDistance<'_>>,
    prefetch: &(impl Fn(u32) + ?Sized),
    links: &(impl Fn(u32, &mut Vec<u32>) -> Option<&'g [u32]> + ?Sized),
    accept: &(impl Fn(u32) -> crate::error::Result<bool> + ?Sized),
    visit: &mut (impl FnMut(u32) -> bool + ?Sized),
    links_cap: usize,
    check: &dyn Fn() -> crate::error::Result<()>,
    mut admit: impl FnMut(u64) -> crate::error::Result<()>,
) -> crate::error::Result<Vec<Near>> {
    let cand_cap = ef.saturating_mul(2).max(eps.len());
    let best_cap = ef.saturating_add(1);
    let fixed = (best_cap as u64)
        .saturating_mul(size_of::<Near>() as u64)
        .saturating_add((links_cap as u64).saturating_mul(size_of::<u32>() as u64));
    let candidate_bytes = |cap: usize| (cap as u64).saturating_mul(size_of::<Near>() as u64);
    admit(fixed.saturating_add(candidate_bytes(cand_cap)))?;
    let mut cand: BinaryHeap<Reverse<Near>> = BinaryHeap::with_capacity(cand_cap);
    let mut best: BinaryHeap<Near> = BinaryHeap::with_capacity(best_cap);
    for &e in eps {
        if !visit(e.1) {
            continue;
        }
        cand.push(Reverse(e));
        if accept(e.1)? {
            best.push(e);
            if best.len() > ef {
                best.pop();
            }
        }
    }
    let mut buf = Vec::with_capacity(links_cap);
    let mut pops = 0usize;
    while let Some(Reverse(c)) = cand.pop() {
        if pops & 255 == 0 {
            check()?;
        }
        pops += 1;
        let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
        if c.0 > bound && best.len() >= ef {
            break;
        }
        buf.clear();
        let row = links(c.1, &mut buf);
        let mut fresh = 0;
        for i in 0..row.map_or(buf.len(), <[u32]>::len) {
            if i % 64 == 63 {
                check()?;
            }
            let n = row.as_ref().map_or_else(|| buf[i], |r| r[i]);
            if visit(n) {
                prefetch(n);
                if row.is_some() {
                    buf.push(n);
                } else {
                    buf[fresh] = n;
                }
                fresh += 1;
            }
        }
        let mut scores = None;
        for (i, &n) in buf[..fresh].iter().enumerate() {
            if let Some(batch) = batch
                && i.is_multiple_of(8)
            {
                scores = batch(&buf[i..fresh.min(i + 8)]);
            }
            let d = scores.as_ref().map_or_else(|| dist(n), |v| v[i % 8]);
            let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
            if best.len() < ef || d < bound {
                if cand.len() == cand.capacity() {
                    let old = cand.capacity();
                    let new =
                        sparkles_budget::sizes::vec_grown(old, cand.len(), 1, size_of::<Near>());
                    admit(fixed.saturating_add(candidate_bytes(old.saturating_add(new))))?;
                }
                cand.push(Reverse(Near(d, n)));
                if accept(n)? {
                    best.push(Near(d, n));
                    if best.len() > ef {
                        best.pop();
                    }
                }
            }
        }
    }
    let mut v = best.into_vec();
    let mut steps = 0usize;
    sparkles_budget::sort_checked(&mut v, || {
        steps += 1;
        if steps.is_multiple_of(1024) {
            check()
        } else {
            Ok(())
        }
    })?;
    Ok(v)
}

/// ACORN-style predicate-aware layer-0 search over a bitmask `mask`:
/// tests 1-hop neighbors in 1 cycle against `mask`, expands 2-hop masked neighbors when a
/// node's direct masked degree falls below `M / 2`, and bridges through rejected nodes only
/// when the beam is unfilled or locally starved.
#[allow(clippy::too_many_arguments)]
fn search_layer_filtered_admitted<'g>(
    eps: &[Near],
    ef: usize,
    dist: &(impl Fn(u32) -> f32 + ?Sized),
    prefetch: &(impl Fn(u32) + ?Sized),
    links: &(impl Fn(u32, &mut Vec<u32>) -> Option<&'g [u32]> + ?Sized),
    mask: &NodeMask,
    m: usize,
    visit: &mut VisitState<'_>,
    links_cap: usize,
    check: &dyn Fn() -> crate::error::Result<()>,
    mut admit: impl FnMut(u64) -> crate::error::Result<()>,
) -> crate::error::Result<Vec<Near>> {
    if mask.count() == 0 || ef == 0 {
        return Ok(Vec::new());
    }
    let ef = ef.min(mask.count());
    let two_hop_target = m.max(4);
    let two_hop_cap = (2 * m).max(16);
    let score_cap = two_hop_cap.max(links_cap);
    let cand_cap = ef.saturating_mul(2).max(eps.len());
    let best_cap = ef.saturating_add(1);
    let u32_bytes = |n: usize| (n as u64).saturating_mul(size_of::<u32>() as u64);
    let fixed = (best_cap as u64)
        .saturating_mul(size_of::<Near>() as u64)
        .saturating_add(u32_bytes(links_cap)) // buf (1-hop)
        .saturating_add(u32_bytes(links_cap)) // buf2 (2-hop)
        .saturating_add(u32_bytes(links_cap)) // rejected
        .saturating_add(u32_bytes(score_cap)); // to_score
    let candidate_bytes = |cap: usize| (cap as u64).saturating_mul(size_of::<Near>() as u64);
    admit(fixed.saturating_add(candidate_bytes(cand_cap)))?;

    let mut cand: BinaryHeap<Reverse<Near>> = BinaryHeap::with_capacity(cand_cap);
    let mut best: BinaryHeap<Near> = BinaryHeap::with_capacity(best_cap);
    for &e in eps {
        if !visit.mark_scored(e.1) {
            continue;
        }
        cand.push(Reverse(e));
        if mask.get(e.1) {
            best.push(e);
            if best.len() > ef {
                best.pop();
            }
        }
    }

    let mut buf = Vec::with_capacity(links_cap);
    let mut buf2 = Vec::with_capacity(links_cap);
    let mut rejected = Vec::with_capacity(links_cap);
    let mut to_score = Vec::with_capacity(score_cap);
    let mut pops = 0usize;

    while let Some(Reverse(c)) = cand.pop() {
        if pops & 255 == 0 {
            check()?;
        }
        pops += 1;
        let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
        if c.0 > bound && best.len() >= ef {
            break;
        }
        buf.clear();
        let row = links(c.1, &mut buf).unwrap_or(&buf);
        rejected.clear();
        to_score.clear();
        let mut accepted_1hop = 0usize;
        for &n in row {
            if mask.get(n) {
                accepted_1hop += 1;
                if visit.mark_scored(n) {
                    prefetch(n);
                    to_score.push(n);
                }
            } else {
                rejected.push(n);
            }
        }
        for &n in &to_score {
            let d = dist(n);
            let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
            if best.len() < ef || d < bound {
                if cand.len() == cand.capacity() {
                    let old = cand.capacity();
                    let new =
                        sparkles_budget::sizes::vec_grown(old, cand.len(), 1, size_of::<Near>());
                    admit(fixed.saturating_add(candidate_bytes(old.saturating_add(new))))?;
                }
                cand.push(Reverse(Near(d, n)));
                best.push(Near(d, n));
                if best.len() > ef {
                    best.pop();
                }
            }
        }

        // ACORN 2-hop predicate expansion when direct masked degree is below M/2.
        let mut accepted_2hop = 0usize;
        if !rejected.is_empty() && accepted_1hop < two_hop_target {
            to_score.clear();
            let budget_2hop = two_hop_cap.saturating_sub(accepted_1hop);
            for (ri, &r) in rejected.iter().enumerate() {
                if ri & 63 == 63 {
                    check()?;
                }
                if !visit.mark_two_hop(r) {
                    continue;
                }
                buf2.clear();
                let row2 = links(r, &mut buf2).unwrap_or(&buf2);
                for (i, &z) in row2.iter().enumerate() {
                    if i % 64 == 63 {
                        check()?;
                    }
                    if mask.get(z) && visit.mark_scored(z) {
                        prefetch(z);
                        to_score.push(z);
                        accepted_2hop += 1;
                        if accepted_2hop >= budget_2hop {
                            break;
                        }
                    }
                }
                if accepted_2hop >= budget_2hop {
                    break;
                }
            }
            for &z in &to_score {
                let d = dist(z);
                let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
                if best.len() < ef || d < bound {
                    if cand.len() == cand.capacity() {
                        let old = cand.capacity();
                        let new = sparkles_budget::sizes::vec_grown(
                            old,
                            cand.len(),
                            1,
                            size_of::<Near>(),
                        );
                        admit(fixed.saturating_add(candidate_bytes(old.saturating_add(new))))?;
                    }
                    cand.push(Reverse(Near(d, z)));
                    best.push(Near(d, z));
                    if best.len() > ef {
                        best.pop();
                    }
                }
            }
        }

        // Bridge through rejected 1-hop neighbours only on true local starvation (no
        // accepted 1+2-hop neighbours found, or `cand` is about to run dry before filling
        // `best`), avoiding flooding `cand` with rejected nodes at low selectivity.
        if !rejected.is_empty()
            && (accepted_1hop + accepted_2hop == 0 || (cand.len() < 2 && best.len() < ef))
        {
            to_score.clear();
            let cap = if cand.is_empty() && best.len() < ef {
                rejected.len()
            } else {
                4.min(m.max(2))
            };
            for &r in &rejected {
                if visit.mark_scored(r) {
                    prefetch(r);
                    to_score.push(r);
                    if to_score.len() >= cap {
                        break;
                    }
                }
            }
            for &r in &to_score {
                let d = dist(r);
                let bound = best.peek().map_or(f32::INFINITY, |b| b.0);
                if best.len() < ef || d < bound {
                    if cand.len() == cand.capacity() {
                        let old = cand.capacity();
                        let new = sparkles_budget::sizes::vec_grown(
                            old,
                            cand.len(),
                            1,
                            size_of::<Near>(),
                        );
                        admit(fixed.saturating_add(candidate_bytes(old.saturating_add(new))))?;
                    }
                    cand.push(Reverse(Near(d, r)));
                }
            }
        }
    }

    let mut v = best.into_vec();
    let mut steps = 0usize;
    sparkles_budget::sort_checked(&mut v, || {
        steps += 1;
        if steps.is_multiple_of(1024) {
            check()
        } else {
            Ok(())
        }
    })?;
    Ok(v)
}

/// Algorithm 4 with `keepPrunedConnections` (without extending the candidates): `cands`
/// nearest first. Free places are filled with the nearest pruned candidates, which keeps
/// more nodes reachable (recall@10 at ef = 16 went from 0.984 to 0.998 on 50k clustered
/// vectors of dimension 384 with M = 16).
pub(crate) fn select(space: &dyn Space, cands: &[Near], m: usize) -> Vec<u32> {
    select_near(space, cands, m)
        .into_iter()
        .map(|c| c.1)
        .collect()
}

/// [`select`], keeping each chosen node's distance.
pub(crate) fn select_near(space: &dyn Space, cands: &[Near], m: usize) -> Vec<Near> {
    let mut out: Vec<Near> = Vec::with_capacity(m);
    let mut pruned: Vec<Near> = Vec::new();
    for c in cands {
        if out.len() >= m {
            break;
        }
        if out.iter().all(|r| space.dist(c.1, r.1) > c.0) {
            out.push(*c);
        } else if pruned.len() < m {
            // At most m of the nearest pruned candidates can fill vacancies.
            pruned.push(*c);
        }
    }
    let room = m - out.len();
    out.extend(pruned.into_iter().take(room));
    out
}

/// Reports progress and asks whether to stop.
pub struct Ctl<'a> {
    /// called with the nodes inserted so far, about every 4096
    pub progress: &'a (dyn Fn(usize) + Sync),
    pub cancel: &'a (dyn Fn() -> bool + Sync),
}

/// The ef nearest accepted nodes of `g` to a query whose distance to a node is `dist`,
/// nearest first.
pub fn search(
    g: &dyn Layers,
    dist: &dyn Fn(u32) -> f32,
    ef: usize,
    accept: &dyn Fn(u32) -> bool,
) -> Vec<(f32, u32)> {
    let Some((ep, top)) = g.entry() else {
        return Vec::new();
    };
    let n = g.len();
    let mut eps = vec![Near(dist(ep), ep)];
    let all = |_: u32| true;
    for l in (1..=top).rev() {
        let links = |x: u32, out: &mut Vec<u32>| g.links(l, x, out);
        eps = with_visited(n, |v| search_layer(&eps, 1, dist, &links, &all, v));
    }
    let links = |x: u32, out: &mut Vec<u32>| g.links(0, x, out);
    with_visited(n, |v| {
        search_layer(&eps, ef.max(1).min(n), dist, &links, accept, v)
    })
    .into_iter()
    .map(|x| (x.0, x.1))
    .collect()
}

/// Number of strided accepted seeds added to layer-0 entry points when searching with a
/// predicate mask, so spatially correlated predicates always start inside accepted regions.
const FILTERED_SEEDS: usize = 8;

/// Query-local landing point and filtered seeds. Layer zero must be
/// revisited for a wider beam, but the greedy descent and seed distances
/// are independent of ef. Never share these across snapshots or queries.
#[derive(Default)]
pub(super) struct Retry {
    starts: Option<Vec<Near>>,
}

impl Retry {
    pub(super) fn bytes(&self) -> u64 {
        self.starts
            .as_ref()
            .map_or(0, |s| (s.capacity() * size_of::<Near>()) as u64)
    }
}

#[cfg(test)]
/// Search with a reservation for the visited marks, layer queues and hit transfer.
/// When `mask` is `Some`, layer 0 uses ACORN-style 2-hop predicate-aware traversal seeded
/// with both the upper-layer greedy landing point and strided accepted nodes.
#[allow(clippy::too_many_arguments)]
pub(super) fn search_with_admit(
    g: &dyn Layers,
    dist: &dyn Fn(u32) -> f32,
    prefetch: &dyn Fn(u32),
    ef: usize,
    accept: &dyn Fn(u32) -> crate::error::Result<bool>,
    mask: Option<&NodeMask>,
    m: usize,
    links_cap: usize,
    check: &dyn Fn() -> crate::error::Result<()>,
    admit: &mut dyn FnMut(u64) -> crate::error::Result<()>,
) -> crate::error::Result<Vec<(f32, u32)>> {
    search_retry(
        g,
        dist,
        None,
        prefetch,
        ef,
        accept,
        mask,
        m,
        links_cap,
        check,
        admit,
        &mut Retry::default(),
    )
}

/// Search with a reservation for the visited marks, layer queues and hit transfer.
/// When `mask` is `Some`, layer 0 uses ACORN-style 2-hop predicate-aware traversal seeded
/// with both the upper-layer greedy landing point and strided accepted nodes.
#[allow(clippy::too_many_arguments)]
pub(super) fn search_retry(
    g: &(impl Layers + ?Sized),
    dist: &(impl Fn(u32) -> f32 + ?Sized),
    batch: Option<BatchDistance<'_>>,
    prefetch: &(impl Fn(u32) + ?Sized),
    ef: usize,
    accept: &(impl Fn(u32) -> crate::error::Result<bool> + ?Sized),
    mask: Option<&NodeMask>,
    m: usize,
    links_cap: usize,
    check: &dyn Fn() -> crate::error::Result<()>,
    admit: &mut dyn FnMut(u64) -> crate::error::Result<()>,
    retry: &mut Retry,
) -> crate::error::Result<Vec<(f32, u32)>> {
    let Some((ep, top)) = g.entry() else {
        return Ok(Vec::new());
    };
    if let Some(mask) = mask
        && mask.count() == 0
    {
        return Ok(Vec::new());
    }
    let n = g.len();
    let ef = ef.min(n);
    let (mark_bytes, growth_bytes) = VISITED.with(|v| {
        let n = arena_len(n);
        let v = v.borrow();
        let cap = v.0.capacity();
        let elem = size_of::<u32>();
        if n > cap {
            let new = sparkles_budget::sizes::vec_grown(cap, 0, n, elem);
            (
                (new as u64).saturating_mul(elem as u64),
                (cap as u64).saturating_mul(elem as u64),
            )
        } else {
            // Only the marks indexed by this query are in use when reusing the arena.
            ((n as u64).saturating_mul(elem as u64), 0)
        }
    });
    let mark_bytes = mark_bytes.saturating_add(fallback_bytes(n));
    let near_bytes = |n: usize| (n as u64).saturating_mul(size_of::<Near>() as u64);
    admit(
        mark_bytes
            .saturating_add(growth_bytes)
            .saturating_add(retry.bytes().max(near_bytes(1))),
    )?;
    // Perform any visited-arena growth immediately while `growth_bytes` is reserved, so
    // layer-0-only graphs never drop the old-buffer charge before resizing.
    ensure_visited(arena_len(n));
    if retry.starts.is_none() {
        let mut eps = vec![Near(dist(ep), ep)];
        let all = |_: u32| Ok(true);
        for l in (1..=top).rev() {
            check()?;
            let links = |x: u32, out: &mut Vec<u32>| {
                let row = g.borrowed_links(l, x);
                if row.is_none() {
                    g.links(l, x, out);
                }
                row
            };
            let base = mark_bytes.saturating_add(near_bytes(eps.capacity()));
            eps = with_visit_state(n, |visit| {
                search_layer_admitted(
                    &eps,
                    1,
                    dist,
                    batch,
                    prefetch,
                    &links,
                    &all,
                    &mut |id| visit.mark_scored(id),
                    links_cap,
                    check,
                    |b| admit(base.saturating_add(b)),
                )
            })?;
        }
        if let Some(mask) = mask
            && mask.count().saturating_mul(2) < n
        {
            let seed_budget = 1 + FILTERED_SEEDS;
            admit(
                mark_bytes
                    .saturating_add(near_bytes(eps.capacity().saturating_add(seed_budget)))
                    .saturating_add(
                        (FILTERED_SEEDS as u64).saturating_mul(size_of::<u32>() as u64),
                    ),
            )?;
            let mut seeds = Vec::with_capacity(FILTERED_SEEDS);
            mask.sample_seeds(FILTERED_SEEDS, &mut seeds, check)?;
            for &s in &seeds {
                prefetch(s);
            }
            eps.reserve_exact(seeds.len());
            for s in seeds {
                if !eps.iter().any(|e| e.1 == s) {
                    eps.push(Near(dist(s), s));
                }
            }
        }
        retry.starts = Some(eps);
    }
    let eps = retry.starts.as_deref().expect("greedy descent complete");
    check()?;
    let links = |x: u32, out: &mut Vec<u32>| {
        let row = g.borrowed_links(0, x);
        if row.is_none() {
            g.links(0, x, out);
        }
        row
    };
    let found = if let Some(mask) = mask {
        if mask.count().saturating_mul(2) >= n {
            // High selectivity (>= 50%): standard full-graph traversal with 1-cycle
            // bitmask checks keeps full HNSW connectivity without 2-hop overhead.
            let mask_accept = |x: u32| Ok(mask.get(x));
            let base = mark_bytes.saturating_add(retry.bytes());
            with_visit_state(n, |visit| {
                search_layer_admitted(
                    eps,
                    ef.max(1).min(mask.count()),
                    dist,
                    batch,
                    prefetch,
                    &links,
                    &mask_accept,
                    &mut |id| visit.mark_scored(id),
                    links_cap,
                    check,
                    |b| admit(base.saturating_add(b)),
                )
            })?
        } else {
            let base = mark_bytes.saturating_add(retry.bytes());
            with_visit_state(n, |visit| {
                search_layer_filtered_admitted(
                    eps,
                    ef.max(1),
                    dist,
                    prefetch,
                    &links,
                    mask,
                    m,
                    visit,
                    links_cap,
                    check,
                    |b| admit(base.saturating_add(b)),
                )
            })?
        }
    } else {
        let base = mark_bytes.saturating_add(retry.bytes());
        with_visit_state(n, |visit| {
            search_layer_admitted(
                eps,
                ef.max(1),
                dist,
                batch,
                prefetch,
                &links,
                accept,
                &mut |id| visit.mark_scored(id),
                links_cap,
                check,
                |b| admit(base.saturating_add(b)),
            )
        })?
    };
    admit(
        mark_bytes
            .saturating_add(retry.bytes())
            .saturating_add(near_bytes(found.capacity()))
            .saturating_add((found.len() as u64).saturating_mul(size_of::<(f32, u32)>() as u64)),
    )?;
    Ok(found.into_iter().map(|x| (x.0, x.1)).collect())
}

/// A graph being built: nodes with fixed levels whose links insertions add, in
/// parallel. Each node's links per layer are a count and up to `cap` slots of atomics;
/// a writer holds the node's lock, and a reader loads the count and then the slots. A
/// reader that meets a list being rewritten can see a mix of the old and new links, all
/// of them nodes of the graph, which only changes the path a search takes.
pub struct Builder<'a> {
    space: &'a dyn Space,
    p: Params,
    levels: Vec<u8>,
    /// per node: the count, then `2M` slots
    level0: Vec<AtomicU32>,
    /// per node: the start of its layer 1 list in `upper` (unused at level 0)
    upper_at: Vec<usize>,
    /// per node above level 0: `M + 1` words per layer 1..=level
    upper: Vec<AtomicU32>,
    /// the distance (`f32` bits) from the node to each link, in the same places as the
    /// links in `level0` and `upper`, so a full list is shrunk without computing them
    level0_d: Vec<AtomicU32>,
    upper_d: Vec<AtomicU32>,
    locks: Vec<Mutex<()>>,
    /// `entry << 8 | top`, `u64::MAX` before the first node
    entry: AtomicU64,
}

const NO_ENTRY: u64 = u64::MAX;

impl<'a> Builder<'a> {
    /// A builder over `space` whose node `i` has level `levels[i]`, without links or an
    /// entry point.
    pub fn new(space: &'a dyn Space, p: &Params, levels: Vec<u8>) -> Builder<'a> {
        let n = levels.len();
        assert!(n < u32::MAX as usize, "too many nodes for a graph");
        let p = Params {
            m: p.m.max(2),
            ef_construction: p.ef_construction.max(p.m.max(2)),
            ..*p
        };
        let (m0, m) = (p.cap(0), p.cap(1));
        let mut upper_at = vec![0usize; n];
        let mut words = 0usize;
        for (i, &l) in levels.iter().enumerate() {
            upper_at[i] = words;
            words += l as usize * (m + 1);
        }
        Builder {
            space,
            p,
            level0: (0..n * (m0 + 1)).map(|_| AtomicU32::new(0)).collect(),
            upper_at,
            upper: (0..words).map(|_| AtomicU32::new(0)).collect(),
            level0_d: (0..n * (m0 + 1)).map(|_| AtomicU32::new(0)).collect(),
            upper_d: (0..words).map(|_| AtomicU32::new(0)).collect(),
            locks: (0..n.min(4096)).map(|_| Mutex::new(())).collect(),
            levels,
            entry: AtomicU64::new(NO_ENTRY),
        }
    }

    /// The level of every node, drawn from its number ([`level_of`]).
    pub fn levels_of(n: usize, p: &Params) -> Vec<u8> {
        (0..n as u32).map(|i| level_of(i, p) as u8).collect()
    }

    fn slots(&self, l: usize, x: u32) -> &[AtomicU32] {
        self.slots_of(l, x).0
    }

    /// Node `x`'s link slots on layer `l` and the slots of their distances.
    fn slots_of(&self, l: usize, x: u32) -> (&[AtomicU32], &[AtomicU32]) {
        if l == 0 {
            let w = self.p.cap(0) + 1;
            let r = x as usize * w..(x as usize + 1) * w;
            (&self.level0[r.clone()], &self.level0_d[r])
        } else {
            let w = self.p.cap(1) + 1;
            let at = self.upper_at[x as usize] + (l - 1) * w;
            (&self.upper[at..at + w], &self.upper_d[at..at + w])
        }
    }

    /// Append node `x`'s links on layer `l` to `out`.
    pub fn read(&self, l: usize, x: u32, out: &mut Vec<u32>) {
        if l > self.levels[x as usize] as usize {
            return;
        }
        let s = self.slots(l, x);
        let c = (s[0].load(Mem::Acquire) as usize).min(s.len() - 1);
        out.extend(s[1..=c].iter().map(|v| v.load(Mem::Relaxed)));
    }

    /// [`read`](Self::read), and ask the space to load the neighbours' vectors.
    fn read_ahead(&self, l: usize, x: u32, out: &mut Vec<u32>) {
        let start = out.len();
        self.read(l, x, out);
        for &y in &out[start..] {
            self.space.prefetch(y);
        }
    }

    /// Set node `x`'s links on layer `l` (at most the layer's cap; the caller holds
    /// `x`'s lock, or no other thread runs).
    fn write(&self, l: usize, x: u32, links: &[Near]) {
        let (s, d) = self.slots_of(l, x);
        let c = links.len().min(s.len() - 1);
        for (j, v) in links[..c].iter().enumerate() {
            s[j + 1].store(v.1, Mem::Relaxed);
            d[j + 1].store(v.0.to_bits(), Mem::Relaxed);
        }
        s[0].store(c as u32, Mem::Release);
    }

    /// Give node `x` the links `links` on layer `l` before insertions start.
    pub fn seed(&self, l: usize, x: u32, links: &[u32]) {
        if l <= self.levels[x as usize] as usize {
            let near: Vec<Near> = links
                .iter()
                .map(|&y| Near(self.space.dist(x, y), y))
                .collect();
            self.write(l, x, &near);
        }
    }

    /// Make `x` the entry point (its level is the top layer).
    pub fn set_entry(&self, x: u32) {
        let top = self.levels[x as usize] as u64;
        self.entry.store((x as u64) << 8 | top, Mem::Release);
    }

    fn entry(&self) -> Option<(u32, usize)> {
        let e = self.entry.load(Mem::Acquire);
        (e != NO_ENTRY).then_some(((e >> 8) as u32, (e & 0xff) as usize))
    }

    /// Make `i`, of level `li`, the entry point if it is above the top layer.
    fn raise_entry(&self, i: u32, li: usize) {
        let mut cur = self.entry.load(Mem::Acquire);
        loop {
            if cur != NO_ENTRY && li <= (cur & 0xff) as usize {
                return;
            }
            let new = (i as u64) << 8 | li as u64;
            match self
                .entry
                .compare_exchange(cur, new, Mem::AcqRel, Mem::Acquire)
            {
                Ok(_) => return,
                Err(c) => cur = c,
            }
        }
    }

    /// Insert node `i` (Algorithm 1). The first node inserted becomes the entry point.
    pub fn insert(&self, i: u32) {
        self.insert_with(i, &Workers::unlimited())
            .expect("unlimited insert");
    }

    fn insert_with(&self, i: u32, workers: &Workers) -> Option<()> {
        let li = self.levels[i as usize] as usize;
        let Some((ep, top)) = self.entry() else {
            let first = (i as u64) << 8 | li as u64;
            if self
                .entry
                .compare_exchange(NO_ENTRY, first, Mem::AcqRel, Mem::Acquire)
                .is_ok()
            {
                return Some(());
            }
            // another node came first
            return self.insert_with(i, workers);
        };
        if ep == i {
            return Some(());
        }
        let n = self.levels.len();
        let space = self.space;
        let dist = |x: u32| space.dist(i, x);
        let mut eps = vec![Near(dist(ep), ep)];
        for l in (li + 1..=top).rev() {
            let links = |x: u32, out: &mut Vec<u32>| self.read_ahead(l, x, out);
            eps = workers.layer(n, &eps, 1, self.p.m, &dist, &links)?;
        }
        for l in (0..=li.min(top)).rev() {
            let links = |x: u32, out: &mut Vec<u32>| self.read_ahead(l, x, out);
            let mut w = workers.layer(n, &eps, self.p.ef_construction, self.p.m, &dist, &links)?;
            w.retain(|x| x.1 != i);
            let chosen = select_near(space, &w, self.p.cap(l));
            {
                let _g = self.locks[i as usize % self.locks.len()].lock();
                self.write(l, i, &chosen);
            }
            for e in &chosen {
                self.link(l, e.1, Near(e.0, i));
            }
            if !w.is_empty() {
                eps = w;
            }
        }
        if li > top {
            self.raise_entry(i, li);
        }
        Some(())
    }

    /// Add `i` (with its distance to `e`) to `e`'s links on layer `l`, shrinking them by
    /// the heuristic when full.
    fn link(&self, l: usize, e: u32, i: Near) {
        let cap = self.p.cap(l);
        let _g = self.locks[e as usize % self.locks.len()].lock();
        // Configured graphs have at most 2 * 128 neighbours. Permit
        // larger custom Params through the same selection on heap scratch.
        let mut local = [Near(0.0, 0); 257];
        let mut heap;
        let list = if cap < local.len() {
            &mut local[..]
        } else {
            heap = vec![Near(0.0, 0); cap + 1];
            &mut heap[..]
        };
        let (slots, dist) = self.slots_of(l, e);
        let count = (slots[0].load(Mem::Acquire) as usize).min(cap);
        for j in 1..=count {
            let id = slots[j].load(Mem::Relaxed);
            if id == i.1 {
                return;
            }
            list[j - 1] = Near(f32::from_bits(dist[j].load(Mem::Relaxed)), id);
        }
        list[count] = i;
        let list = &mut list[..=count];
        if count == cap {
            list.sort_unstable();
            // Keep selected candidates at the front. Pruned candidates
            // remain in nearest-first order behind them for backfill.
            let mut kept = 0;
            for j in 0..list.len() {
                let c = list[j];
                if kept < cap && list[..kept].iter().all(|r| self.space.dist(c.1, r.1) > c.0) {
                    list[kept..=j].rotate_right(1);
                    kept += 1;
                }
            }
        }
        self.write(l, e, list);
    }

    /// Insert `order`'s nodes: the first ones one at a time, so the parallel ones start
    /// from a graph, and all of them in order with `Params::sequential` (`false`:
    /// cancelled).
    pub fn insert_all(&self, order: &[u32], ctl: &Ctl<'_>) -> bool {
        self.insert_all_with(order, ctl, &Workers::unlimited())
    }

    pub(super) fn insert_all_with(&self, order: &[u32], ctl: &Ctl<'_>, workers: &Workers) -> bool {
        let done = AtomicUsize::new(0);
        let one = |&i: &u32| {
            self.insert_with(i, workers)?;
            let d = done.fetch_add(1, Mem::Relaxed) + 1;
            if d.is_multiple_of(4096) {
                (ctl.progress)(d);
            }
            if d.is_multiple_of(64) && (ctl.cancel)() {
                return None;
            }
            Some(())
        };
        let seq = if self.p.sequential {
            order.len()
        } else {
            order.len().min(512)
        };
        let (prefix, rest) = order.split_at(seq);
        prefix.iter().try_for_each(one).is_some()
            && workers
                .try_for_each(rest.len(), |_, i| one(&rest[i]))
                .is_some()
            && !(ctl.cancel)()
    }

    /// The packed graph.
    pub fn freeze(self) -> Graph {
        let n = self.levels.len();
        let (m0, m) = (self.p.cap(0), self.p.cap(1));
        let (entry, top) = self.entry().unwrap_or((0, 0));
        let level0: Vec<u32> = self.level0.into_iter().map(AtomicU32::into_inner).collect();
        let upper_words: Vec<u32> = self.upper.into_iter().map(AtomicU32::into_inner).collect();
        let mut upper: Vec<(Vec<u32>, Vec<u32>)> = vec![(Vec::new(), Vec::new()); top];
        for i in 0..n {
            let li = (self.levels[i] as usize).min(top);
            for l in 1..=li {
                let at = self.upper_at[i] + (l - 1) * (m + 1);
                let (ns, ls) = &mut upper[l - 1];
                ns.push(i as u32);
                ls.extend_from_slice(&upper_words[at..at + m + 1]);
            }
        }
        debug_assert_eq!(level0.len(), n * (m0 + 1));
        Graph {
            m,
            entry,
            top,
            nodes: n,
            level0: Slice::Owned(level0),
            upper: upper
                .into_iter()
                .map(|(a, b)| (Slice::Owned(a), Slice::Owned(b)))
                .collect(),
            quant: None,
        }
    }
}

impl Graph {
    /// Build a graph over every node of `space` (`None`: cancelled).
    pub fn build(space: &dyn Space, p: &Params, ctl: &Ctl<'_>) -> Option<Graph> {
        Self::build_with(space, p, ctl, &Workers::unlimited())
    }

    pub(super) fn build_with(
        space: &dyn Space,
        p: &Params,
        ctl: &Ctl<'_>,
        workers: &Workers,
    ) -> Option<Graph> {
        let n = space.len();
        let b = Builder::new(space, p, Builder::levels_of(n, p));
        let order: Vec<u32> = (0..n as u32).collect();
        b.insert_all_with(&order, ctl, workers).then(|| b.freeze())
    }

    /// Check that the packed links are consistent (after mapping a file): every count
    /// and link in range, using checked arithmetic so malformed metadata never panics.
    pub fn check(&self) -> bool {
        let (m, n) = (self.m, self.nodes);
        if !(2..=super::config::MAX_M).contains(&m)
            || self.top > MAX_LEVEL
            || self.upper.len() != self.top
        {
            return false;
        }
        let Some(stride0) = m.checked_mul(2).and_then(|x| x.checked_add(1)) else {
            return false;
        };
        let Some(stride_u) = m.checked_add(1) else {
            return false;
        };
        if n.checked_mul(stride0) != Some(self.level0.len()) {
            return false;
        }
        if n > 0 && self.entry as usize >= n {
            return false;
        }
        let ok = |s: &[u32], stride: usize| {
            s.chunks_exact(stride).all(|c| {
                (c[0] as usize) < stride
                    && c[1..1 + c[0] as usize].iter().all(|&x| (x as usize) < n)
            })
        };
        ok(&self.level0, stride0)
            && self.upper.iter().all(|(ns, ls)| {
                ns.len().checked_mul(stride_u) == Some(ls.len())
                    && ns.windows(2).all(|w| w[0] < w[1])
                    && ns.iter().all(|&x| (x as usize) < n)
                    && ok(ls, stride_u)
            })
    }

    /// Append node `x`'s links on layer `l` to `out`.
    pub fn links(&self, l: usize, x: u32, out: &mut Vec<u32>) {
        out.extend_from_slice(self.link_slice(l, x));
    }

    pub(super) fn link_slice(&self, l: usize, x: u32) -> &[u32] {
        if l == 0 {
            let s = (x as usize) * (2 * self.m + 1);
            let c = self.level0[s] as usize;
            &self.level0[s + 1..s + 1 + c]
        } else if let Some((ns, ls)) = self.upper.get(l - 1)
            && let Ok(j) = ns.binary_search(&x)
        {
            let s = j * (self.m + 1);
            let c = ls[s] as usize;
            &ls[s + 1..s + 1 + c]
        } else {
            &[]
        }
    }

    /// The level of every node: the highest upper layer that lists it.
    pub fn levels(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.nodes];
        for (l, (ns, _)) in self.upper.iter().enumerate() {
            for &x in ns.iter() {
                out[x as usize] = (l + 1) as u8;
            }
        }
        out
    }

    /// Bytes of the packed links (and optional resident SQ8 table).
    pub fn bytes(&self) -> u64 {
        4 * (self.level0.len()
            + self
                .upper
                .iter()
                .map(|(a, b)| a.len() + b.len())
                .sum::<usize>()) as u64
            + self.quant.as_ref().map_or(0, |q| q.bytes())
    }

    /// The `ef` nearest accepted nodes to a query whose distance to a node is `dist`,
    /// nearest first.
    pub fn search(
        &self,
        dist: &dyn Fn(u32) -> f32,
        ef: usize,
        accept: &dyn Fn(u32) -> bool,
    ) -> Vec<(f32, u32)> {
        search(self, dist, ef, accept)
    }
}

impl Layers for Graph {
    fn borrowed_links(&self, l: usize, x: u32) -> Option<&[u32]> {
        Some(self.link_slice(l, x))
    }

    fn len(&self) -> usize {
        self.nodes
    }

    fn entry(&self) -> Option<(u32, usize)> {
        (self.nodes > 0).then_some((self.entry, self.top))
    }

    fn links(&self, l: usize, x: u32, out: &mut Vec<u32>) {
        Graph::links(self, l, x, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_r2_all_admitted_tasks_take_work() {
        let threads = rayon::ThreadPoolBuilder::new()
            .num_threads(6)
            .build()
            .unwrap();
        let workers = Workers::reserve(&Default::default(), 341, 16, 4, 6, 0).unwrap();
        for len in [13, 341] {
            let counts = [const { AtomicUsize::new(0) }; 6];
            let visits: Vec<_> = (0..len).map(|_| AtomicUsize::new(0)).collect();
            threads.install(|| {
                workers
                    .try_for_each(len, |slot, i| {
                        counts[slot].fetch_add(1, Mem::Relaxed);
                        visits[i].fetch_add(1, Mem::Relaxed);
                        Some(())
                    })
                    .unwrap();
            });
            assert!(visits.iter().all(|n| n.load(Mem::Relaxed) == 1));
            assert!(
                counts.iter().all(|n| n.load(Mem::Relaxed) > 0),
                "{len} items: {counts:?}"
            );
        }
    }

    #[test]
    fn construction_frontier_growth_is_admitted_before_reallocation() {
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 2600).unwrap();
        let retained = crate::store::caches::Retained::default();
        retained.bind(&pool);
        let workers = Workers::reserve(&retained, 64, 1, 4, 16, 0).unwrap();
        assert_eq!(workers.slots, 1);
        let held = pool
            .retained_parent()
            .reserve(2600 - workers.bytes())
            .unwrap();
        let dist = |x: u32| 8.0 - x as f32;
        let links = |x: u32, out: &mut Vec<u32>| {
            if x == 0 {
                out.extend(1..=8)
            }
        };
        let eps = [Near(8., 0)];
        assert!(workers.layer(64, &eps, 1, 4, &dist, &links).is_none());
        assert!(workers.refused() > 0);
        drop(held);
        drop(workers);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
        let workers = Workers::reserve(&retained, 64, 1, 4, 1, 0).unwrap();
        let got = workers.layer(64, &eps, 1, 4, &dist, &links).unwrap();
        assert_eq!(got[0].1, 8);
        assert_eq!(pool.domain_stats().retained_reserved, workers.bytes());
    }

    struct Points(Vec<[f32; 4]>);

    impl Space for Points {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn dist(&self, a: u32, b: u32) -> f32 {
            l2(&self.0[a as usize], &self.0[b as usize])
        }
    }

    fn l2(a: &[f32; 4], b: &[f32; 4]) -> f32 {
        a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
    }

    fn points(n: usize, seed: u64) -> Vec<[f32; 4]> {
        (0..n as u64)
            .map(|i| {
                let r = |k: u64| (splitmix(seed ^ (i * 4 + k)) >> 40) as f32 / (1 << 24) as f32;
                [r(0), r(1), r(2), r(3)]
            })
            .collect()
    }

    fn ctl() -> Ctl<'static> {
        Ctl {
            progress: &|_| {},
            cancel: &|| false,
        }
    }

    /// recall@10 of `g` over `pts` for 200 random queries
    fn recall(g: &dyn Layers, pts: &[[f32; 4]], ef: usize) -> f64 {
        let queries = points(200, 99);
        let mut hits = 0;
        for q in &queries {
            let mut exact: Vec<(f32, u32)> = (0..pts.len() as u32)
                .map(|i| (l2(q, &pts[i as usize]), i))
                .collect();
            exact.sort_by(|a, b| a.0.total_cmp(&b.0));
            let got = search(g, &|x| l2(q, &pts[x as usize]), ef, &|_| true);
            assert!(got.windows(2).all(|w| w[0].0 <= w[1].0));
            hits += exact[..10]
                .iter()
                .filter(|e| got[..10].iter().any(|g| g.1 == e.1))
                .count();
        }
        hits as f64 / 2000.0
    }

    #[test]
    fn finds_nearest_neighbours() {
        let pts = Points(points(5000, 1));
        let p = Params {
            m: 8,
            ef_construction: 64,
            seed: 3,
            sequential: false,
        };
        let g = Graph::build(&pts, &p, &ctl()).unwrap();
        assert!(g.check());
        assert_eq!(g.nodes, 5000);
        let r = recall(&g, &pts.0, 32);
        assert!(r > 0.95, "{r}");
        // a filter: only even nodes
        let q = &points(1, 98)[0];
        let got = g.search(&|x| l2(q, &pts.0[x as usize]), 20, &|x| x % 2 == 0);
        assert_eq!(got.len(), 20);
        assert!(got.iter().all(|x| x.1 % 2 == 0));
        // the levels read back from the packed layers are the ones drawn
        assert_eq!(g.levels(), Builder::levels_of(5000, &p));
    }

    /// A sequential build gives the same graph every time, whatever runs beside it.
    #[test]
    fn sequential_builds_are_reproducible() {
        let pts = Points(points(3000, 5));
        let p = Params {
            m: 8,
            ef_construction: 32,
            seed: 7,
            sequential: true,
        };
        let a = Graph::build(&pts, &p, &ctl()).unwrap();
        let b = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap()
            .install(|| Graph::build(&pts, &p, &ctl()).unwrap());
        assert!(a.check());
        assert_eq!((a.entry, a.top, a.nodes), (b.entry, b.top, b.nodes));
        assert_eq!(&*a.level0, &*b.level0);
        assert_eq!(a.upper.len(), b.upper.len());
        for (x, y) in a.upper.iter().zip(&b.upper) {
            assert_eq!((&*x.0, &*x.1), (&*y.0, &*y.1));
        }
    }

    /// A builder seeded with a graph's links and given more nodes keeps the graph's
    /// quality: the frozen graph of the first nodes, carried into a builder over all of
    /// them, with the rest inserted.
    #[test]
    fn seeded_builders_extend_a_graph() {
        let all = points(6000, 4);
        let p = Params {
            m: 8,
            ef_construction: 64,
            seed: 3,
            // Keep the recall check independent of the insertion schedule.
            sequential: true,
        };
        let first = Points(all[..5000].to_vec());
        let g = Graph::build(&first, &p, &ctl()).unwrap();
        let pts = Points(all.clone());
        let mut levels = g.levels();
        levels.extend((5000..6000).map(|i| level_of(i, &p) as u8));
        let b = Builder::new(&pts, &p, levels.clone());
        let mut buf = Vec::new();
        for x in 0..5000u32 {
            for l in 0..=levels[x as usize] as usize {
                buf.clear();
                g.links(l, x, &mut buf);
                b.seed(l, x, &buf);
            }
        }
        b.set_entry(g.entry);
        let rest: Vec<u32> = (5000..6000).collect();
        assert!(b.insert_all(&rest, &ctl()));
        let h = b.freeze();
        assert!(h.check());
        assert_eq!(h.nodes, 6000);
        let r = recall(&h, &all, 32);
        assert!(r > 0.95, "{r}");
    }

    #[test]
    fn small_and_cancelled() {
        let pts = Points(points(3, 1));
        let p = Params {
            m: 4,
            ef_construction: 8,
            seed: 0,
            sequential: false,
        };
        let g = Graph::build(&pts, &p, &ctl()).unwrap();
        let mut got: Vec<u32> = g
            .search(&|_| 0.0, 10, &|_| true)
            .iter()
            .map(|x| x.1)
            .collect();
        got.sort_unstable();
        assert_eq!(got, [0, 1, 2]);
        let empty = Graph::build(&Points(vec![]), &p, &ctl()).unwrap();
        assert!(empty.search(&|_| 0.0, 10, &|_| true).is_empty());
        let big = Points(points(20_000, 2));
        let cancelled = Graph::build(
            &big,
            &p,
            &Ctl {
                progress: &|_| {},
                cancel: &|| true,
            },
        );
        assert!(cancelled.is_none());
    }

    #[test]
    fn acorn_filtered_recall_across_selectivities_and_correlated_subsets() {
        let n = 6_000usize;
        let pts = Points(points(n, 42));
        let p = Params {
            m: 12,
            ef_construction: 96,
            seed: 17,
            sequential: true,
        };
        let g = Graph::build(&pts, &p, &ctl()).unwrap();
        let queries = points(40, 123);

        // Uniform masks from 100% down to 1%, plus empty (0%).
        for step in [1usize, 2, 4, 10, 20, 50, 100] {
            let mut mask = NodeMask::new(n);
            for i in (0..n).step_by(step) {
                mask.set(i as u32);
            }
            let mut hits = 0usize;
            for q in &queries {
                let mut exact: Vec<(f32, u32)> = (0..n as u32)
                    .filter(|&i| mask.get(i))
                    .map(|i| (l2(q, &pts.0[i as usize]), i))
                    .collect();
                exact.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                let got = search_with_admit(
                    &g,
                    &|x| l2(q, &pts.0[x as usize]),
                    &|_| {},
                    64,
                    &|x| Ok(mask.get(x)),
                    Some(&mask),
                    g.m,
                    (2 * g.m).max(64),
                    &|| Ok(()),
                    &mut |_| Ok(()),
                )
                .unwrap();
                assert!(
                    got.iter().all(|(_, x)| mask.get(*x)),
                    "unauthorized node for step={step}"
                );
                assert!(got.windows(2).all(|w| w[0].0 <= w[1].0));
                hits += exact[..10]
                    .iter()
                    .filter(|e| got[..10.min(got.len())].iter().any(|x| x.1 == e.1))
                    .count();
            }
            let r = hits as f64 / (queries.len() * 10) as f64;
            assert!(r >= 0.95, "uniform step={step} recall@10={r:.4}");
        }

        // Spatially correlated subset: only nodes in one corner of the 4D hypercube (~3-6%).
        let mut corr = NodeMask::new(n);
        for (i, pt) in pts.0.iter().enumerate() {
            if pt[0] < 0.45 && pt[1] < 0.45 && pt[2] < 0.45 {
                corr.set(i as u32);
            }
        }
        assert!(corr.count() >= 50, "correlated count={}", corr.count());
        let mut corr_hits = 0usize;
        for q in &queries {
            let mut exact: Vec<(f32, u32)> = (0..n as u32)
                .filter(|&i| corr.get(i))
                .map(|i| (l2(q, &pts.0[i as usize]), i))
                .collect();
            exact.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let got = search_with_admit(
                &g,
                &|x| l2(q, &pts.0[x as usize]),
                &|_| {},
                64,
                &|x| Ok(corr.get(x)),
                Some(&corr),
                g.m,
                (2 * g.m).max(64),
                &|| Ok(()),
                &mut |_| Ok(()),
            )
            .unwrap();
            assert!(got.iter().all(|(_, x)| corr.get(*x)));
            corr_hits += exact[..10]
                .iter()
                .filter(|e| got[..10.min(got.len())].iter().any(|x| x.1 == e.1))
                .count();
        }
        let corr_r = corr_hits as f64 / (queries.len() * 10) as f64;
        assert!(corr_r >= 0.95, "correlated subset recall@10={corr_r:.4}");

        // Empty mask returns immediately.
        let empty_mask = NodeMask::new(n);
        let got = search_with_admit(
            &g,
            &|x| l2(&queries[0], &pts.0[x as usize]),
            &|_| {},
            64,
            &|x| Ok(empty_mask.get(x)),
            Some(&empty_mask),
            g.m,
            (2 * g.m).max(64),
            &|| Ok(()),
            &mut |_| Ok(()),
        )
        .unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn filtered_search_respects_cancellation_and_budget_admission() {
        let n = 2_000usize;
        let pts = Points(points(n, 99));
        let p = Params {
            m: 8,
            ef_construction: 48,
            seed: 5,
            sequential: true,
        };
        let g = Graph::build(&pts, &p, &ctl()).unwrap();
        let mut mask = NodeMask::new(n);
        for i in (0..n).step_by(10) {
            mask.set(i as u32);
        }
        let q = &points(1, 77)[0];

        // Cancellation stops search cleanly.
        let err = search_with_admit(
            &g,
            &|x| l2(q, &pts.0[x as usize]),
            &|_| {},
            64,
            &|x| Ok(mask.get(x)),
            Some(&mask),
            g.m,
            (2 * g.m).max(64),
            &|| Err(crate::error::Error::Cancelled),
            &mut |_| Ok(()),
        );
        assert!(matches!(err, Err(crate::error::Error::Cancelled)));

        // Admission charges visited marks + filtered scratch and stops on refusal.
        let mut peak = 0u64;
        let _ = search_with_admit(
            &g,
            &|x| l2(q, &pts.0[x as usize]),
            &|_| {},
            64,
            &|x| Ok(mask.get(x)),
            Some(&mask),
            g.m,
            (2 * g.m).max(64),
            &|| Ok(()),
            &mut |b| {
                peak = peak.max(b);
                Ok(())
            },
        )
        .unwrap();
        assert!(peak >= (n * size_of::<u32>()) as u64, "peak={peak}");

        let err = search_with_admit(
            &g,
            &|x| l2(q, &pts.0[x as usize]),
            &|_| {},
            64,
            &|x| Ok(mask.get(x)),
            Some(&mask),
            g.m,
            (2 * g.m).max(64),
            &|| Ok(()),
            &mut |b| {
                if b > 64 {
                    Err(crate::error::Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: 64,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(err, Err(crate::error::Error::BudgetExceeded(_))));
    }

    #[test]
    fn layer0_only_seed_search_grows_visited_arena_under_initial_reservation() {
        // Build both graphs on the parent thread so `Builder::insert_all` does not pre-grow
        // the test thread's TLS `VISITED` arena before the search under test runs.
        let p = Params {
            m: 4,
            ef_construction: 16,
            seed: 1,
            sequential: true,
        };
        let small_pts = Points(points(1024, 11));
        let small = Graph::build(&small_pts, &p, &ctl()).unwrap();

        let big_pts = Points(points(2048, 22));
        let b = Builder::new(&big_pts, &p, vec![0u8; 2048]);
        let order: Vec<u32> = (0..2048).collect();
        assert!(b.insert_all(&order, &ctl()));
        let big = b.freeze();
        assert_eq!(big.top, 0);

        // Run on a fresh thread so thread-local `VISITED` starts empty, warms to 1024 on
        // `small`, and then must grow 1024 -> 2048 under the initial reservation on `big`.
        std::thread::spawn(move || {
            let q = [0.5f32; 4];
            let _ = search_with_admit(
                &small,
                &|x| l2(&q, &small_pts.0[x as usize]),
                &|_| {},
                8,
                &|_| Ok(true),
                None,
                small.m,
                64,
                &|| Ok(()),
                &mut |_| Ok(()),
            )
            .unwrap();

            let mut mask = NodeMask::new(2048);
            for i in (0..2048).step_by(10) {
                mask.set(i as u32);
            }
            let mut admissions = Vec::new();
            let mut arena_caps = Vec::new();
            let _ = search_with_admit(
                &big,
                &|x| l2(&q, &big_pts.0[x as usize]),
                &|_| {},
                8,
                &|x| Ok(mask.get(x)),
                Some(&mask),
                big.m,
                64,
                &|| Ok(()),
                &mut |bytes| {
                    admissions.push(bytes);
                    VISITED.with(|v| arena_caps.push(v.try_borrow().ok().map(|b| b.0.capacity())));
                    Ok(())
                },
            )
            .unwrap();
            assert!(admissions.len() >= 2);
            // First admission covers both old (1024) and new (2048) visited buffers while
            // the arena is still at its pre-growth capacity (1024).
            assert_eq!(arena_caps[0], Some(1024));
            assert!(
                admissions[0] >= (1024 + 2048) * size_of::<u32>() as u64,
                "initial admission {} too small",
                admissions[0]
            );
            // By the second admission (seed allocation), the arena must ALREADY have grown
            // to >= 2048 so the old 1024-entry buffer is no longer live.
            assert!(
                arena_caps[1].is_some_and(|c| c >= 2048),
                "visited arena must grow before seed admission drops growth_bytes: caps={arena_caps:?}"
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn sparse_transition_keeps_both_flags_and_resets_between_layers() {
        for n in [SPARSE_FROM, 128, SPARSE_FROM + 1, 8192] {
            with_visit_state(n, |marks| {
                for i in 0..n.min(5000) as u32 {
                    assert!(marks.mark_scored(i));
                    if i % 2 == 0 {
                        assert!(marks.mark_two_hop(i));
                    }
                }
                for i in 0..n.min(5000) as u32 {
                    assert!(!marks.mark_scored(i));
                    assert_eq!(marks.mark_two_hop(i), i % 2 != 0);
                }
                assert!(!marks.mark_scored(n as u32));
            });
        }
    }

    #[test]
    fn seed_sampling_polls_cancellation_inside_large_sparse_mask() {
        let n = 1_000_000usize;
        let mut mask = NodeMask::new(n);
        mask.set((n - 1) as u32);
        let mut out = Vec::new();
        let polls = AtomicUsize::new(0);
        // Succeed on first poll, cancel on second poll while scanning empty words.
        let err = mask.sample_seeds(8, &mut out, &|| {
            if polls.fetch_add(1, Mem::Relaxed) >= 1 {
                Err(crate::error::Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(err, Err(crate::error::Error::Cancelled)));
        assert!(polls.load(Mem::Relaxed) >= 2);
    }

    #[test]
    fn retry_reuses_landing_and_filtered_seeds_but_widens_the_beam() {
        let pts = Points(points(1024, 148));
        let g = Graph::build(
            &pts,
            &Params {
                m: 8,
                ef_construction: 32,
                seed: 13,
                sequential: true,
            },
            &ctl(),
        )
        .unwrap();
        let mut mask = NodeMask::new(1024);
        for i in (0..1024).step_by(4) {
            mask.set(i);
        }
        for filter in [None, Some(&mask)] {
            let mut retry = Retry::default();
            let calls = std::cell::Cell::new(0);
            let dist = |x: u32| {
                calls.set(calls.get() + 1);
                l2(&[0.5; 4], &pts.0[x as usize])
            };
            let run = |ef, retry: &mut Retry| {
                calls.set(0);
                let result = search_retry(
                    &g,
                    &dist,
                    None,
                    &|_| {},
                    ef,
                    &|_| Ok(true),
                    filter,
                    8,
                    64,
                    &|| Ok(()),
                    &mut |_| Ok(()),
                    retry,
                )
                .unwrap();
                (result, calls.get())
            };
            let _ = run(4, &mut retry);
            let (wide, reused) = run(64, &mut retry);
            let (cold, fresh) = run(64, &mut Retry::default());
            assert_eq!(wide, cold);
            assert!(reused < fresh);
            assert!(retry.bytes() <= (FILTERED_SEEDS + 1) as u64 * size_of::<Near>() as u64);
        }
    }
}
