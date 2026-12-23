//! Nodes inserted into a built HNSW graph after its build: the rows that commits added
//! to an indexed predicate since the generation's base.
//!
//! A configured index's graph covers the base rows of its generation and is frozen (it
//! can be mapped from the index file). Rows inserted since sit in each snapshot's delta,
//! and a search scores them exactly, which costs a parse and a distance per row on every
//! query. A background task ([`catch_up`]) inserts them into a mutable layer of the
//! index, in commit order and after each commit is published, so writes never wait.
//!
//! * **Nodes.** A row's (subject, vector) pair becomes a node numbered after the frozen
//!   ones, as the rows of one pair in several graphs share a frozen node. The layer keeps
//!   its vector, its links per layer, and its key, by which a search finds the snapshot's
//!   rows of the pair.
//! * **Links.** New nodes are inserted by Algorithm 1 with the neighbour heuristic, in
//!   batches of up to [`BATCH`]: each batch member searches the graph as it stands and
//!   also considers the other members, its links are chosen by the heuristic, and the
//!   reverse links it adds are merged per target and shrunk by the heuristic when a list
//!   is full. A frozen node whose links change gets a replacement list in a side table,
//!   which searches read instead of the frozen one. The search and selection run in
//!   parallel against a pinned topology. Searches pin the same way. A writer
//!   updates an unshared layer in place or reserves a copy before replacing
//!   a pinned one. Without that headroom the rows remain pending.
//! * **Visibility.** The layer is shared by every snapshot of the generation. A search
//!   accepts a live node only when its own snapshot's delta holds a row of the pair, so
//!   it sees exactly its own rows: a row inserted later is not in its delta, a row
//!   deleted since is not either (the node stays and is still traversed), and a row in
//!   its delta that the layer lacks is still scored exactly. A row scores the same
//!   through the layer as exactly, because the layer keeps the vector parsed from the
//!   literal and its norm.
//! * **Lifetime.** The layer lives in memory with its build and is not written to the
//!   index file. Reopening a store inserts the delta's rows again, and a compaction
//!   carries the layer's nodes into the new generation's frozen graph (see
//!   [`super::index`]).

use super::hnsw::{self, Graph, Layers, Near, Params, Space};
use super::index::{Built, Segment};
use super::{Metric, graph_dist, norm};
use crate::index::Perm;
use crate::store::Snapshot;
use crate::store::keyset::KeySet;
use parking_lot::{RwLock, RwLockReadGuard};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_budget::sizes::{table_bytes_for, table_grown};
use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Rows inserted per batch.
pub const BATCH: usize = 512;

/// Bound the copied f32 payload and the all-pairs work of a publication
/// batch. Keep the original row limit through dimension 256.
fn batch_rows(dim: usize) -> usize {
    (512 * 1024 / size_of::<f32>() / dim.max(1)).clamp(1, BATCH)
}

/// Maximum delta rows scanned/buffered per catch-up iteration, bounding peak scratch
/// memory even when one `(s, o)` pair repeats across many graphs or millions of rows
/// change between commits.
const SCAN_BATCH: usize = 4096;

/// Maximum distinct graph IDs tracked in [`Caught::graphs`] for exact filtered caught-up
/// shortcuts.
const MAX_CAUGHT_GRAPHS: usize = 64;

/// The `by_key` value of a pair that was looked at but is no node: its vector cannot be
/// scored under the index's metric (a zero norm under cosine), or has another dimension.
const SKIPPED: u32 = u32::MAX;

/// A (subject, object) pair to insert and its vector (`None`: not a vector).
pub(crate) type Item = ((u64, u64), Option<Arc<[f32]>>);

/// The mutable layer of a built index.
#[derive(Default)]
pub struct Live {
    state: RwLock<LiveState>,
    /// Serializes budgeted batch insertions so deterministic node IDs (`first + j`) used
    /// to size reservations match the IDs assigned in [`Live::apply_insert`].
    insert_mu: parking_lot::Mutex<()>,
    /// Cumulative delta rows inspected by [`catch_up`] across all passes.
    catch_up_rows_scanned: AtomicU64,
    /// Cumulative delta rows scanned by [`overlay_split`] when not caught up.
    overlay_split_rows_scanned: AtomicU64,
}

/// The nodes inserted since the build.
#[derive(Clone, Default)]
pub struct LiveState {
    /// the frozen graph's node count: live node `i` is node `base + i`
    base: u32,
    dim: usize,
    graph: Arc<LiveGraph>,
    /// monotonic revision incremented whenever nodes/skipped keys or the caught-up
    /// watermark change (keyed into the vector result cache)
    revision: u64,
    /// Resource that stopped the previous batch, cleared on progress.
    budget_blocked_bytes: Option<Blocked>,
    /// the last snapshot whose rows were all looked at: a search of a snapshot with the
    /// same delta has no row to score exactly
    caught: Option<Caught>,
}

#[derive(Clone, Copy)]
enum Blocked {
    Growth(u64),
    Retained(u64),
    Pinned { growth: u64, retained: u64 },
}

/// A pinned topology is immutable until the last search using it exits.
/// The watermark is separate so metadata updates never copy vectors.
#[derive(Default)]
struct LiveGraph {
    /// (subject, object) per live node
    keys: Vec<(u64, u64)>,
    /// Small rows stay packed. Wide rows share the decoded immutable
    /// payload with readers of every pinned revision and the overlay.
    data: Vec<f32>,
    shared: Vec<Arc<[f32]>>,
    norms: Vec<f32>,
    levels: Vec<u8>,
    /// links per live node and layer (0..=level)
    links: Vec<Vec<Vec<u32>>>,
    /// the node of each pair looked at, or `SKIPPED`
    by_key: FxHashMap<(u64, u64), u32>,
    /// replacement links of frozen nodes, by (layer, node)
    side: FxHashMap<(u8, u32), Vec<u32>>,
    /// the entry point when a live node is above the frozen top (or the frozen graph is
    /// empty)
    entry: Option<(u32, usize)>,
    /// bytes of links in `links` and `side`
    link_bytes: u64,
    retired: std::sync::OnceLock<super::index::RetiredGraph>,
}

// The two append-only tables never remove a key. Record their sizes
// without holding the live lock across the generation budget lock.
#[derive(Clone, Copy)]
struct Tables {
    keys: (usize, usize),
    side: (usize, usize),
}

impl Tables {
    fn grown(self, keys: usize, side: usize) -> Self {
        let grow = |(len, cap), add| (len + add, table_grown(cap, len, add));
        Self {
            keys: grow(self.keys, keys),
            side: grow(self.side, side),
        }
    }

    fn bytes(self) -> u64 {
        table_bytes_for::<((u64, u64), u32)>(self.keys.1) as u64
            + table_bytes_for::<LinkUpdate>(self.side.1) as u64
    }
}

impl LiveGraph {
    fn tables(&self) -> Tables {
        Tables {
            keys: (self.by_key.len(), self.by_key.capacity()),
            side: (self.side.len(), self.side.capacity()),
        }
    }

    fn array_bytes(&self) -> u64 {
        (self.data.capacity() * size_of::<f32>()
            + self.shared.capacity() * HANDLE_BYTES
            + self.norms.capacity() * size_of::<f32>()
            + self.keys.capacity() * size_of::<(u64, u64)>()
            + self.levels.capacity()
            + self.links.capacity() * size_of::<Vec<Vec<u32>>>()) as u64
    }

    // The growth lease covers final minus current bytes. Keep the old
    // backing allocations covered as well until replacements are installed.
    fn overlap(&self, rows: usize, keys: usize, sides: usize) -> u64 {
        let mut bytes = if rows > 0 { self.array_bytes() } else { 0 };
        let old = self.tables();
        let new = old.grown(keys, sides);
        if old.keys.1 != new.keys.1 {
            bytes += table_bytes_for::<((u64, u64), u32)>(old.keys.1) as u64;
        }
        if old.side.1 != new.side.1 {
            bytes += table_bytes_for::<LinkUpdate>(old.side.1) as u64;
        }
        bytes
    }

    /// Allocate each replacement array once at its final capacity. Cloning
    /// a full Vec and then appending could double its retained payload.
    fn copy_for_append(&self, rows: usize, floats: usize, keys: usize, sides: usize) -> Self {
        fn copy<T: Clone>(src: &[T], additional: usize) -> Vec<T> {
            let mut out = Vec::with_capacity(src.len() + additional);
            out.extend_from_slice(src);
            out
        }
        let mut by_key = FxHashMap::default();
        by_key.reserve(self.by_key.len() + keys);
        by_key.extend(&self.by_key);
        let mut side = FxHashMap::default();
        side.reserve(self.side.len() + sides);
        side.extend(self.side.iter().map(|(&k, v)| (k, v.clone())));
        Self {
            keys: copy(&self.keys, rows),
            data: copy(&self.data, floats),
            shared: copy(&self.shared, if floats == 0 { rows } else { 0 }),
            norms: copy(&self.norms, rows),
            levels: copy(&self.levels, rows),
            links: copy(&self.links, rows),
            by_key,
            side,
            entry: self.entry,
            link_bytes: self.link_bytes,
            retired: Default::default(),
        }
    }
}

/// The snapshot a layer last caught up with.
#[derive(Clone)]
struct Caught {
    /// its commit
    commit: u64,
    /// its inserted rows under the predicate
    rows: u64,
    /// exact count of rows in `ins` under the predicate whose (s, o) is a live node, so
    /// `overlay_split` answers in O(log N) without rescanning when caught up
    indexed: u64,
    /// sorted unique graph IDs of the `indexed` live-node rows (`None` when > 64 graphs
    /// or after deletes narrowed the graph set without a full recount), enabling exact
    /// O(|graphs|) filtered caught-up coverage checks
    graphs: Option<Vec<u64>>,
    /// its inserted keys in PSO order, which identify the delta: a transaction's view at
    /// the same commit that changed the delta, or an access view that masks part of it,
    /// has another root. Holding the set keeps its root alive, so a later tree cannot
    /// reuse the address and match falsely.
    ins: KeySet,
}

/// Precomputed insertion plan with its exact net [`LiveState::bytes`] growth, built against
/// a pinned topology before mutating [`LiveState`].
struct PreparedInsert {
    first: u32,
    valid: Vec<(u64, u64)>,
    bdata: Vec<Arc<[f32]>>,
    bnorms: Vec<f32>,
    levels: Vec<u8>,
    skipped: Vec<(u64, u64)>,
    chosen: Vec<Vec<Vec<u32>>>,
    updates: Vec<LinkUpdate>,
    exact_bytes: u64,
    new_sides: usize,
}

// Share rows once the payload covers at least 16 times the handle and header.
// Odd dimensions can additionally need tail padding for the Arc allocation.
// Each revision conservatively pays for the full slice even when another
// pin or the overlay also owns it. Either owner can disappear first.
const HANDLE_BYTES: usize = size_of::<Arc<[f32]>>();
const HEADER_BYTES: usize = 2 * size_of::<usize>();
fn share_rows(dim: usize) -> bool {
    dim >= (HANDLE_BYTES + HEADER_BYTES) * 4
}

// ArcInner<[f32]> starts with two atomic counters and rounds the end
// of the slice up to the allocation alignment.
pub(super) fn shared_bytes(dim: usize) -> usize {
    (HEADER_BYTES + dim * size_of::<f32>()).next_multiple_of(align_of::<usize>())
}

fn row_bytes(dim: usize) -> u64 {
    if share_rows(dim) {
        (HANDLE_BYTES + shared_bytes(dim)) as u64
    } else {
        (dim * size_of::<f32>()) as u64
    }
}

const ROW_ARRAYS: u64 =
    (size_of::<f32>() + size_of::<(u64, u64)>() + size_of::<u8>() + size_of::<Vec<Vec<u32>>>())
        as u64;
// The build owns one graph. Each additional pinned version has its own
// Arc allocation including the inline retirement reservation.
const PIN_BYTES: u64 = (HEADER_BYTES + size_of::<LiveGraph>()) as u64;

/// Exact net increase in [`LiveState::bytes`] caused by applying `(valid, skipped, chosen,
/// updates)` to `st`, assuming `valid` and `skipped` contain distinct pairs absent from
/// `st.graph.by_key`.
fn exact_insert_bytes(
    st: &LiveState,
    first: u32,
    dim: usize,
    valid_len: usize,
    skipped_len: usize,
    chosen: &[Vec<Vec<u32>>],
    updates: &[LinkUpdate],
) -> (u64, usize) {
    let mut delta = (valid_len as i64) * (row_bytes(dim) + ROW_ARRAYS) as i64;
    let mut new_sides = 0;
    for layers in chosen {
        for links in layers {
            delta += (links.len() as i64) * 4 + size_of::<Vec<u32>>() as i64;
        }
    }
    let base = st.base;
    for ((l, e), list) in updates {
        if *e < base {
            delta += (list.len() as i64) * 4;
            if let Some(old) = st.graph.side.get(&(*l, *e)) {
                delta -= (old.len() as i64) * 4;
            } else {
                new_sides += 1;
            }
        } else if *e < first {
            let i = (*e - base) as usize;
            let old_len = st.graph.links[i][*l as usize].len() as i64;
            delta += (list.len() as i64 - old_len) * 4;
        } else {
            let j = (*e - first) as usize;
            let old_len = chosen[j][*l as usize].len() as i64;
            delta += (list.len() as i64 - old_len) * 4;
        }
    }
    let tables = st.graph.tables();
    let extra = tables.grown(valid_len + skipped_len, new_sides).bytes() - tables.bytes();
    (delta.max(0) as u64 + extra, new_sides)
}

impl Live {
    /// An empty layer over a frozen graph of `base` nodes of dimension `dim`.
    pub fn new(base: usize, dim: usize) -> Live {
        Live {
            state: RwLock::new(LiveState {
                base: base as u32,
                dim,
                ..Default::default()
            }),
            insert_mu: parking_lot::Mutex::new(()),
            catch_up_rows_scanned: AtomicU64::new(0),
            overlay_split_rows_scanned: AtomicU64::new(0),
        }
    }

    /// Total delta rows scanned by [`catch_up`] over this layer's lifetime.
    pub fn catch_up_rows_scanned(&self) -> u64 {
        self.catch_up_rows_scanned.load(Ordering::Relaxed)
    }

    /// Total delta rows scanned by [`overlay_split`] over this layer's lifetime.
    pub fn overlay_split_rows_scanned(&self) -> u64 {
        self.overlay_split_rows_scanned.load(Ordering::Relaxed)
    }

    /// Read the layer briefly. Searches clone the state under this guard
    /// and keep its shared topology while they walk the graph.
    pub fn read(&self) -> RwLockReadGuard<'_, LiveState> {
        self.state.read()
    }

    /// Compute links and reverse updates for `items` from a pinned topology without mutating
    /// [`LiveState`], returning the exact byte growth of applying the batch. Caller must
    /// hold `self.insert_mu` so graph topology stays unchanged until [`Self::apply_insert`].
    fn prepare_insert(
        &self,
        b: &Built,
        items: Vec<Item>,
        p: &Params,
        workers: &hnsw::Workers,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Option<PreparedInsert> {
        let g = b.graph.as_deref()?;
        let st = self.state.read().clone();
        let metric = b.config.metric;
        let dim = st.dim;
        let mut skipped: Vec<(u64, u64)> = Vec::new();
        let (mut valid, mut bdata, mut bnorms) = (Vec::new(), Vec::new(), Vec::new());
        let mut batch_keys: FxHashSet<(u64, u64)> = FxHashSet::default();
        for (key, v) in items {
            if st.graph.by_key.contains_key(&key) || !batch_keys.insert(key) {
                continue;
            }
            match v {
                Some(v) if v.len() == dim => {
                    let n = norm(&v);
                    if metric == Metric::Cosine && n == 0.0 {
                        skipped.push(key);
                    } else {
                        valid.push(key);
                        bdata.push(v);
                        bnorms.push(n);
                    }
                }
                _ => skipped.push(key),
            }
        }
        let first = st.base + st.graph.keys.len() as u32;
        let nb = valid.len();
        let levels: Vec<u8> = (0..nb as u32)
            .map(|j| hnsw::level_of(first + j, p) as u8)
            .collect();
        let vecs = Vectors {
            seg: &b.segment,
            node_rows: &b.node_rows,
            live: &st,
            batch: &bdata,
            batch_norms: &bnorms,
            first,
            metric,
            len: first as usize + nb,
        };
        let view = View {
            graph: g,
            live: &st,
        };
        let chosen = choose(&vecs, &view, &levels, first, p, workers, cancel)?;
        let updates = reverse(&vecs, &view, &chosen, first, p, workers, cancel)?;
        if cancel() {
            return None;
        }
        let (exact_bytes, new_sides) = exact_insert_bytes(
            &st,
            first,
            dim,
            valid.len(),
            skipped.len(),
            &chosen,
            &updates,
        );
        Some(PreparedInsert {
            first,
            valid,
            bdata,
            bnorms,
            levels,
            skipped,
            chosen,
            updates,
            exact_bytes,
            new_sides,
        })
    }

    /// Writers are serialized by insert_mu. When a reader pins the old
    /// topology, charge its replacement before copying or publishing it.
    /// A refusal leaves the batch pending for exact scoring and later retry.
    fn apply_insert(
        &self,
        snap: &Snapshot,
        b: &Built,
        prep: PreparedInsert,
        budget: u64,
        transient: u64,
    ) -> Option<usize> {
        let g = b.graph.as_deref()?;
        let mut state = self.state.write();
        let base = state.base;
        debug_assert_eq!(base + state.nodes() as u32, prep.first);
        let before = state.bytes();
        let exact = prep.exact_bytes;
        let nb = prep.valid.len();
        let keys = nb + prep.skipped.len();
        let sides = prep.new_sides;
        let changed = keys != 0;
        let shared = share_rows(state.dim);
        let floats = if shared { 0 } else { nb * state.dim };
        let apply = |w: &mut LiveGraph| {
            let top = w.entry.or(Layers::entry(g)).map(|e| e.1);
            let mut best: Option<(u32, usize)> = None;
            if shared {
                w.shared.reserve_exact(nb);
                w.shared.extend(prep.bdata);
            } else {
                w.data.reserve_exact(floats);
                for v in prep.bdata {
                    w.data.extend_from_slice(&v);
                }
            }
            w.norms.reserve_exact(nb);
            w.keys.reserve_exact(nb);
            w.levels.reserve_exact(nb);
            w.links.reserve_exact(nb);
            w.by_key.reserve(keys);
            w.side.reserve(sides);
            w.norms.extend_from_slice(&prep.bnorms);
            for (j, (key, links)) in prep.valid.into_iter().zip(prep.chosen).enumerate() {
                let id = prep.first + j as u32;
                let l = prep.levels[j] as usize;
                w.keys.push(key);
                w.levels.push(prep.levels[j]);
                w.link_bytes += links
                    .iter()
                    .map(|x| x.len() as u64 * 4 + size_of::<Vec<u32>>() as u64)
                    .sum::<u64>();
                w.links.push(links);
                w.by_key.insert(key, id);
                if top.is_none_or(|t| l > t) && best.is_none_or(|b| l > b.1) {
                    best = Some((id, l));
                }
            }

            for key in prep.skipped {
                w.by_key.insert(key, SKIPPED);
            }

            for ((l, e), list) in prep.updates {
                if e < base {
                    w.link_bytes += list.len() as u64 * 4;
                    if let Some(old) = w.side.get_mut(&(l, e)) {
                        w.link_bytes -= old.len() as u64 * 4;
                        *old = list;
                    } else {
                        w.side.insert((l, e), list);
                    }
                } else {
                    let i = (e - base) as usize;
                    let old = std::mem::replace(&mut w.links[i][l as usize], list);
                    let new = w.links[i][l as usize].len() as u64;
                    w.link_bytes = w.link_bytes + new * 4 - old.len() as u64 * 4;
                }
            }
            if best.is_some() {
                w.entry = best;
            }
        };
        if let Some(unique) = Arc::get_mut(&mut state.graph) {
            let overlap = unique.overlap(nb, keys, sides);
            let Ok(_overlap) = snap.cache.retained.reserve(overlap) else {
                state.budget_blocked_bytes =
                    Some(Blocked::Retained(transient.saturating_add(overlap)));
                return None;
            };
            apply(unique);
        } else {
            let old = state.graph.clone();
            drop(state);
            let pinned = before.saturating_add(PIN_BYTES);
            let reservation = snap
                .generation
                .vectors
                .reserve_live_growth(
                    budget,
                    pinned,
                    |room| {
                        if room >= pinned { pinned } else { 0 }
                    },
                );
            let blocked = || {
                self.state.write().budget_blocked_bytes = Some(Blocked::Pinned {
                    growth: pinned.saturating_add(exact),
                    retained: pinned.saturating_add(transient),
                });
                None
            };
            if reservation.bytes != pinned {
                return blocked();
            }
            let Ok(lease) = snap.cache.retained.reserve(pinned) else {
                return blocked();
            };
            let mut next = old.copy_for_append(nb, floats, keys, sides);
            apply(&mut next);
            let next = Arc::new(next);
            let retired = reservation.retire(lease);
            state = self.state.write();
            debug_assert!(Arc::ptr_eq(&old, &state.graph));
            assert!(old.retired.set(retired).is_ok());
            state.graph = next;
            // Keep a reference until the publication lock is released.
            if changed {
                state.budget_blocked_bytes = None;
                state.revision = state.revision.wrapping_add(1);
            }
            debug_assert_eq!(state.bytes(), before.saturating_add(exact));
            drop(state);
            drop(old);
            return Some(nb);
        }
        if changed {
            state.budget_blocked_bytes = None;
            state.revision = state.revision.wrapping_add(1);
        }
        debug_assert_eq!(state.bytes(), before.saturating_add(exact));
        Some(nb)
    }
}

impl LiveState {
    /// Live nodes.
    pub fn nodes(&self) -> usize {
        self.graph.keys.len()
    }

    /// Monotonic revision of this live layer (increments on every node insert, skipped
    /// pair, or watermark update).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The node of pair (s, o), if it is one.
    #[inline]
    pub fn node_of(&self, s: u64, o: u64) -> Option<u32> {
        if self.graph.by_key.is_empty() {
            return None;
        }
        self.graph
            .by_key
            .get(&(s, o))
            .copied()
            .filter(|&x| x != SKIPPED)
    }

    /// Whether pair (s, o) was looked at (a node, or skipped).
    pub fn seen(&self, s: u64, o: u64) -> bool {
        self.graph.by_key.contains_key(&(s, o))
    }

    /// Whether the layer holds every row it can score of `snap`'s delta under the
    /// predicate, of which there are `rows`: the layer last caught up with a snapshot at
    /// the same commit, with as many rows and the same inserted keys. A transaction's
    /// view shares the published commit and may hold as many rows after a replacement,
    /// so the keys' identity tells it apart.
    pub fn is_caught_up(&self, snap: &Snapshot, rows: u64) -> bool {
        self.caught.as_ref().is_some_and(|c| {
            c.commit == snap.commit
                && c.rows == rows
                && c.ins.same(&snap.delta.ins[Perm::Pso.index()])
        })
    }

    /// When the layer has already caught up with `snap`'s exact delta `KeySet`, return
    /// the cached count of indexed rows under the predicate in O(1) without scanning.
    pub(crate) fn caught_up_indexed(&self, snap: &Snapshot, rows: u64) -> Option<u64> {
        self.caught.as_ref().and_then(|c| {
            (c.commit == snap.commit
                && c.rows == rows
                && c.ins.same(&snap.delta.ins[Perm::Pso.index()]))
            .then_some(c.indexed)
        })
    }

    /// When the layer has caught up with `snap`'s exact delta `KeySet` AND `graph` accepts
    /// every indexed live-node row's graph (or `indexed == 0`), return the exact count of
    /// covered rows in scope without walking the delta. Returns `None` if a graph filter
    /// excludes some inserted graphs (so the caller should count accepted rows directly).
    pub(crate) fn caught_up_for_graph(
        &self,
        snap: &Snapshot,
        rows: u64,
        graph: &dyn Fn(u64) -> bool,
    ) -> Option<u64> {
        let c = self.caught.as_ref()?;
        if c.commit != snap.commit
            || c.rows != rows
            || !c.ins.same(&snap.delta.ins[Perm::Pso.index()])
        {
            return None;
        }
        if c.indexed == 0 {
            return Some(0);
        }
        let gs = c.graphs.as_ref()?;
        gs.iter().all(|&g| graph(g)).then_some(c.indexed)
    }

    /// The first live node's number (the frozen graph's node count).
    pub fn base(&self) -> u32 {
        self.base
    }

    /// The (subject, object) pair of live node `x` (`x ≥ base`).
    pub fn key(&self, x: u32) -> (u64, u64) {
        self.graph.keys[(x - self.base) as usize]
    }

    /// The vector and norm of live node `x` (`x ≥ base`).
    #[inline]
    pub fn vector(&self, x: u32) -> (&[f32], f32) {
        let i = (x - self.base) as usize;
        let row = if share_rows(self.dim) {
            &self.graph.shared[i][..]
        } else {
            &self.graph.data[i * self.dim..(i + 1) * self.dim]
        };
        (row, self.graph.norms[i])
    }

    /// The level of live node `x`.
    pub fn level(&self, x: u32) -> usize {
        self.graph.levels[(x - self.base) as usize] as usize
    }

    /// The links of node `x` on layer `l` as the layer holds them: a live node's, or a
    /// frozen node's replacement list.
    pub fn links_of(&self, l: usize, x: u32) -> Option<&[u32]> {
        if x >= self.base {
            let i = (x - self.base) as usize;
            self.graph
                .links
                .get(i)
                .and_then(|v| v.get(l))
                .map(|v| v.as_slice())
        } else if self.graph.side.is_empty() {
            None
        } else {
            self.graph.side.get(&(l as u8, x)).map(|v| v.as_slice())
        }
    }

    /// The bottom layer as the projection's neighbour layout reads it: the frozen node
    /// count, the live nodes whose pair `visible` accepts with their links, and the
    /// replacement links of frozen nodes. A copy, so the layout does not hold the lock,
    /// and bounded by the pairs the projection's snapshot holds, however far the layer
    /// has grown since.
    pub fn layer0(&self, visible: &dyn Fn((u64, u64)) -> bool) -> Layer0 {
        let mut live = Vec::new();
        let mut links = FxHashMap::default();
        for (i, key) in self.graph.keys.iter().enumerate() {
            if visible(*key) {
                let x = self.base + i as u32;
                live.push((x, *key));
                links.insert(x, self.graph.links[i].first().cloned().unwrap_or_default());
            }
        }
        Layer0 {
            base: self.base,
            live,
            links,
            side: self
                .graph
                .side
                .iter()
                .filter(|((l, _), _)| *l == 0)
                .map(|((_, x), v)| (*x, v.clone()))
                .collect(),
        }
    }

    /// Heap bytes of the layer.
    pub fn bytes(&self) -> u64 {
        self.graph.array_bytes()
            + (self.graph.shared.len() * shared_bytes(self.dim)) as u64
            + self.graph.link_bytes
            + self.graph.tables().bytes()
            + if self.graph.retired.get().is_some() {
                PIN_BYTES
            } else {
                0
            }
    }
}

/// A copy of the bottom layer of a live layer ([`LiveState::layer0`]).
pub struct Layer0 {
    /// the frozen graph's node count
    pub base: u32,
    /// the live nodes copied, with their (subject, object) pairs
    pub live: Vec<(u32, (u64, u64))>,
    /// the bottom-layer links of each live node copied
    pub links: FxHashMap<u32, Vec<u32>>,
    /// replacement bottom-layer links of frozen nodes
    pub side: FxHashMap<u32, Vec<u32>>,
}

impl Layer0 {
    /// The bottom-layer links of node `x` with the frozen graph `g` below. A live node
    /// that was not copied has none.
    pub fn links(&self, g: &Graph, x: u32, out: &mut Vec<u32>) {
        if x >= self.base {
            if let Some(v) = self.links.get(&x) {
                out.extend_from_slice(v);
            }
        } else if let Some(v) = self.side.get(&x) {
            out.extend_from_slice(v);
        } else {
            g.links(0, x, out);
        }
    }
}

/// A frozen graph and its live layer, searched as one graph.
pub struct View<'a> {
    pub graph: &'a Graph,
    pub live: &'a LiveState,
}

impl Layers for View<'_> {
    fn borrowed_links(&self, l: usize, x: u32) -> Option<&[u32]> {
        Some(match self.live.links_of(l, x) {
            Some(row) => row,
            None if x < self.live.base => self.graph.link_slice(l, x),
            None => &[],
        })
    }

    fn len(&self) -> usize {
        self.graph.nodes + self.live.graph.keys.len()
    }

    fn entry(&self) -> Option<(u32, usize)> {
        self.live.graph.entry.or_else(|| Layers::entry(self.graph))
    }

    #[inline]
    fn links(&self, l: usize, x: u32, out: &mut Vec<u32>) {
        match self.live.links_of(l, x) {
            Some(v) => out.extend_from_slice(v),
            None if x < self.live.base => self.graph.links(l, x, out),
            None => {}
        }
    }
}

/// The vectors of every node a batch insertion meets: frozen ones in the segment, live
/// ones in the layer, and the batch's own.
struct Vectors<'a> {
    seg: &'a Segment,
    node_rows: &'a [u32],
    live: &'a LiveState,
    batch: &'a [Arc<[f32]>],
    batch_norms: &'a [f32],
    first: u32,
    metric: Metric,
    len: usize,
}

impl Vectors<'_> {
    #[inline]
    fn get(&self, x: u32) -> (&[f32], f32) {
        if x < self.live.base {
            let r = self.node_rows[x as usize] as usize;
            (self.seg.row(r), self.seg.norms[r])
        } else if x < self.first {
            self.live.vector(x)
        } else {
            let j = (x - self.first) as usize;
            (&self.batch[j], self.batch_norms[j])
        }
    }
}

impl Space for Vectors<'_> {
    fn len(&self) -> usize {
        self.len
    }

    fn dist(&self, a: u32, b: u32) -> f32 {
        let ((va, na), (vb, nb)) = (self.get(a), self.get(b));
        graph_dist(self.metric, va, na, vb, nb)
    }
}

/// Algorithm 1's search and selection for every batch member, in parallel: the links
/// per layer of member `j` (node `first + j`), from the graph and the other members.
fn choose(
    vecs: &Vectors<'_>,
    view: &View<'_>,
    levels: &[u8],
    first: u32,
    p: &Params,
    workers: &hnsw::Workers,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<Vec<Vec<u32>>>> {
    let nb = levels.len();
    let entry = view.entry();
    let n = view.len();
    let efc = p.ef_construction.max(p.m);
    workers.try_update((0..nb).map(|_| Vec::new()), |j, per| {
        if cancel() {
            return None;
        }
        let id = first + j as u32;
        let lj = levels[j] as usize;
        let dist = |x: u32| vecs.dist(id, x);
        // Batch mates are eligible for selection but never seed the
        // next graph search. Compute their distances just once.
        let mut mates = Vec::with_capacity(nb - 1);
        for (k, &level) in levels.iter().enumerate() {
            if j != k {
                let x = first + k as u32;
                mates.push((Near(dist(x), x), level as usize));
            }
        }
        let mut eps = Vec::new();
        if let Some((ep, top)) = entry {
            eps.push(Near(dist(ep), ep));
            for l in (lj + 1..=top).rev() {
                let links = |x: u32, out: &mut Vec<u32>| view.links(l, x, out);
                eps = workers.layer(n, &eps, 1, p.m, &dist, &links)?;
            }
        }
        // Keep only the entry beam and a reusable selection buffer.
        // Retaining a full ef-sized result for every upper layer can
        // exceed the per-worker reservation even on a tiny graph.
        let mut candidates = Vec::with_capacity(efc.min(n) + mates.len());
        per.reserve_exact(lj + 1);
        for l in (0..=lj).rev() {
            if cancel() {
                return None;
            }
            candidates.clear();
            if entry.is_some_and(|(_, top)| l <= top) {
                let links = |x: u32, out: &mut Vec<u32>| view.links(l, x, out);
                let w = workers.layer(n, &eps, efc, p.m, &dist, &links)?;
                if !w.is_empty() {
                    eps = w;
                    candidates.extend_from_slice(&eps);
                }
            }
            candidates.extend(mates.iter().filter(|m| m.1 >= l).map(|m| m.0));
            candidates.sort_unstable();
            candidates.truncate(efc);
            // Published lists are charged by length and cloned at that
            // exact length when a reader pins the previous topology.
            let mut selected = hnsw::select(vecs, &candidates, p.cap(l));
            selected.shrink_to_fit();
            per.push(selected);
        }
        per.reverse();
        Some(())
    })
}

type LinkUpdate = ((u8, u32), Vec<u32>);

/// The reverse links the members add: per (layer, target), the target's links with the
/// new nodes, shrunk by the heuristic when over the layer's cap.
fn reverse(
    vecs: &Vectors<'_>,
    view: &View<'_>,
    chosen: &[Vec<Vec<u32>>],
    first: u32,
    p: &Params,
    workers: &hnsw::Workers,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<LinkUpdate>> {
    let mut adds: FxHashMap<(u8, u32), Vec<u32>> = FxHashMap::default();
    for (j, layers) in chosen.iter().enumerate() {
        if j.is_multiple_of(32) && cancel() {
            return None;
        }
        for (l, links) in layers.iter().enumerate() {
            for &e in links {
                adds.entry((l as u8, e)).or_default().push(first + j as u32);
            }
        }
    }
    workers.try_update(adds.into_iter(), |i, row| {
        let ((l, e), ref mut new) = *row;
        if i.is_multiple_of(64) && cancel() {
            return None;
        }
        let cap = p.cap(l as usize);
        let mut cur: Vec<u32> = if e >= first {
            chosen[(e - first) as usize][l as usize].clone()
        } else {
            let mut v = Vec::new();
            view.links(l as usize, e, &mut v);
            v
        };
        for x in new.drain(..) {
            if x != e && !cur.contains(&x) {
                cur.push(x);
            }
        }
        if cur.len() > cap {
            let mut c: Vec<Near> = cur.iter().map(|&x| Near(vecs.dist(e, x), x)).collect();
            c.sort_unstable();
            cur = hnsw::select(vecs, &c, cap);
        }
        cur.shrink_to_fit();
        *new = cur;
        Some(())
    })
}

/// The build parameters of `b`'s graph.
pub(crate) fn params_of(b: &Built) -> Option<Params> {
    b.config.hnsw.map(|h| Params {
        m: h.m,
        ef_construction: h.ef_construction,
        seed: super::index::SEED,
        sequential: false,
    })
}

/// The id of `b`'s predicate in `snap`: the one the build found, or, when the predicate
/// had no row in the generation's base, the one the delta's vocabulary gave it since.
/// Delta ids are stable within a generation, so the id is valid for every later
/// snapshot of it.
pub(crate) fn pred_in(b: &Built, snap: &Snapshot) -> Option<u64> {
    b.pred
        .or_else(|| snap.lookup_iri(&b.config.predicate).map(|i| i.0))
}

fn record_caught_graph(graphs: &mut Option<Vec<u64>>, gid: u64) {
    if let Some(gs) = graphs.as_mut()
        && let Err(pos) = gs.binary_search(&gid)
    {
        if gs.len() < MAX_CAUGHT_GRAPHS {
            gs.insert(pos, gid);
        } else {
            *graphs = None;
        }
    }
}

fn is_scorable_vector(v: Option<&Arc<[f32]>>, dim: usize, metric: Metric) -> bool {
    v.is_some_and(|v| v.len() == dim && !(metric == Metric::Cosine && norm(v) == 0.0))
}

fn frozen_on_layer(g: &Graph, layer: usize) -> usize {
    if layer == 0 {
        g.nodes
    } else {
        g.upper.get(layer - 1).map_or(0, |(ns, _)| ns.len())
    }
}

/// The payload and array elements alone, before table growth and links.
fn node_min_bytes(dim: usize, level: usize) -> u64 {
    row_bytes(dim) + ROW_ARRAYS + ((level as u64) + 1) * size_of::<Vec<u32>>() as u64
}

/// Track the worst-case new table keys across a whole prefix. A single
/// insert can replace a large table, while many inserts may cost no new
/// buckets. Each selected edge can add one frozen list or one live link.
#[derive(Clone, Copy, Default)]
struct Growth {
    keys: usize,
    sides: usize,
    rows: u32,
    bytes: u64,
}

impl Growth {
    fn add(&mut self, g: &Graph, dim: usize, p: &Params, first: u32, valid: bool) {
        self.keys += 1;
        if !valid {
            return;
        }
        let level = hnsw::level_of(first + self.rows, p);
        self.rows += 1;
        self.bytes = self.bytes.saturating_add(node_min_bytes(dim, level));
        for layer in 0..=level {
            let cap = p.cap(layer);
            let frozen = cap.min(frozen_on_layer(g, layer));
            self.sides = self.sides.saturating_add(frozen);
            let slots = cap + frozen * cap + (cap - frozen);
            self.bytes = self.bytes.saturating_add(slots as u64 * 4);
        }
    }

    fn total(self, tables: Tables) -> u64 {
        self.bytes
            .saturating_add(tables.grown(self.keys, self.sides).bytes() - tables.bytes())
    }
}

// The insert mutex pins the graph searched by choose. Batch mates are
// scored separately. At the sparse threshold the older graph needs more
// visited storage than the one we are about to publish.
fn insert_workers(
    retained: &crate::store::caches::Retained,
    first: u32,
    count: usize,
    p: &Params,
) -> Result<hnsw::Workers, u64> {
    hnsw::Workers::reserve(
        retained,
        first as usize,
        p.ef_construction,
        p.m,
        rayon::current_num_threads().min(count),
        (count as u64).saturating_mul(64),
    )
}

/// Insert `keys` into `b`'s live layer within the vector memory budget, coordinating
/// cache eviction and growth reservation atomically with concurrent result-cache commits.
/// Reserves both the retained `by_key` bytes of skipped pairs and the worst-case link
/// growth (including frozen-node replacement lists in `side`) of valid nodes before
/// mutating `b.live`, and falls back to exact precomputed single-node admission at the
/// tight budget boundary so no valid headroom is wasted while never overshooting `budget`.
/// Returns `(nodes_added, budget_exhausted)`.
fn insert_batch_budgeted(
    snap: &Snapshot,
    b: &Built,
    p: &Params,
    keys: Vec<(u64, u64)>,
    budget: u64,
    cancel: &(dyn Fn() -> bool + Sync),
) -> (usize, bool) {
    let Some(g) = b.graph.as_deref() else {
        return (0, false);
    };
    let _insert_guard = b.live.insert_mu.lock();
    let gv = &snap.generation.vectors;
    let dim = b.segment.dim;
    let metric = b.config.metric;

    let refused = |added, bytes| {
        b.live.state.write().budget_blocked_bytes = Some(Blocked::Retained(bytes));
        (added, true)
    };
    // Never retain wrong-width payloads across a batch. Include the
    // decoded rows, keys and temporary lookup tables before parsing.
    let Some(batch) = (dim as u64)
        .checked_mul(4)
        .and_then(|n| n.checked_add(384))
        .and_then(|n| n.checked_mul(keys.len() as u64))
    else {
        return refused(0, u64::MAX);
    };
    let Ok(_batch) = snap.cache.retained.reserve(batch) else {
        return refused(0, batch);
    };
    // Filter already-seen and duplicate pairs up front so the sequence of `first + j`
    // node IDs computed for reservation matches `Live::apply_insert` exactly.
    let mut remaining: Vec<Item> = {
        let st = b.live.read().clone();
        let mut batch_keys: FxHashSet<(u64, u64)> = FxHashSet::default();
        keys.into_iter()
            .filter(|key| !st.graph.by_key.contains_key(key) && batch_keys.insert(*key))
            .map(|key| {
                (
                    key,
                    gv.overlay_vector(snap, key.1).filter(|v| v.len() == dim),
                )
            })
            .collect()
    };

    let valid = remaining
        .iter()
        .filter(|(_, v)| is_scorable_vector(v.as_ref(), dim, metric))
        .count();
    let nodes = g.nodes.saturating_add(b.live.read().nodes());
    if nodes.saturating_add(valid) >= SKIPPED as usize {
        return refused(0, u64::MAX);
    }
    // Size the worker group after reserving the batch's growth. Otherwise
    // extra workers can consume the very headroom needed to publish.
    let prepare = |first: u32, items: Vec<Item>, transient: u64| {
        let count = items.len().min(valid);
        let workers = match insert_workers(&snap.cache.retained, first, count, p) {
            Ok(w) => w,
            Err(bytes) => {
                refused(0, transient.saturating_add(bytes));
                return None;
            }
        };
        let prep = b.live.prepare_insert(b, items, p, &workers, cancel);
        if workers.refused() != 0 {
            refused(
                0,
                transient
                    .saturating_add(workers.bytes())
                    .saturating_add(workers.refused()),
            );
        }
        prep
    };
    let scratch = batch;
    let mut total_added = 0usize;
    while !remaining.is_empty() {
        if cancel() {
            return (total_added, true);
        }
        let (first, tables) = {
            let st = b.live.read();
            (st.base + st.graph.keys.len() as u32, st.graph.tables())
        };
        let mut bound = Growth::default();
        for (_, v) in &remaining {
            bound.add(
                g,
                dim,
                p,
                first,
                is_scorable_vector(v.as_ref(), dim, metric),
            );
        }
        let need = bound.total(tables);

        let mut items: Vec<Item> = Vec::with_capacity(remaining.len());
        let mut deferred: Vec<Item> = Vec::new();
        let batch = std::mem::take(&mut remaining);
        let mut last_room = 0u64;
        let reservation = gv.reserve_live_growth(budget, need, |room| {
            last_room = room;
            let mut used = Growth::default();
            let mut iter = batch.into_iter();
            while let Some((key, v)) = iter.next() {
                let mut next = used;
                next.add(
                    g,
                    dim,
                    p,
                    first,
                    is_scorable_vector(v.as_ref(), dim, metric),
                );
                if next.total(tables) > room {
                    deferred.push((key, v));
                    deferred.extend(iter);
                    break;
                }
                used = next;
                items.push((key, v));
            }
            used.total(tables)
        });

        // insert_mu serializes this build's catch-up. Reserve the worst
        // case first, then return the difference after the mutation.
        let before = b.live.read().bytes();
        let mut held = b.lease.lock();
        let base = held.as_ref().map_or(0, |l| l.bytes());
        let target = base.saturating_add(reservation.bytes);
        let transient = scratch.saturating_add(reservation.bytes);
        if snap.cache.retained.resize(&mut held, target).is_err() {
            return refused(total_added, transient);
        }
        let took_any = !items.is_empty();
        let added = if took_any {
            prepare(first, items, transient)
                .and_then(|prep| b.live.apply_insert(snap, b, prep, budget, transient))
        } else {
            Some(0)
        };
        let actual = b.live.read().bytes().saturating_sub(before);
        let _ = snap
            .cache
            .retained
            .resize(&mut held, base.saturating_add(actual));
        drop(held);
        reservation.finish(budget);
        let Some(added) = added else {
            return (total_added, true);
        };
        total_added += added;

        if deferred.is_empty() {
            return (total_added, false);
        }
        if took_any {
            // Worst-case reservation slack released by `finish` may let more deferred items
            // fit within `budget`; continue until all fit or the next item cannot fit.
            remaining = deferred;
            continue;
        }

        // Tight budget boundary: the next item did not fit under its worst-case upper
        // bound. For a skipped pair, table growth is already exact. For a valid
        // vector, compute its exact link + frozen-`side` byte cost before mutating
        // `LiveState` and admit it iff that exact cost fits under `budget_mu`.
        let next_item = deferred.remove(0);
        let key_growth = tables.grown(1, 0).bytes() - tables.bytes();
        if !is_scorable_vector(next_item.1.as_ref(), dim, metric) {
            b.live.state.write().budget_blocked_bytes = Some(Blocked::Growth(key_growth));
            return (total_added, true);
        }
        let next_level = hnsw::level_of(first, p);
        let min_cost = node_min_bytes(dim, next_level) + key_growth;
        if last_room < min_cost {
            b.live.state.write().budget_blocked_bytes = Some(Blocked::Growth(min_cost));
            return (total_added, true);
        }
        let Some(prep) = prepare(first, vec![next_item], scratch) else {
            return (total_added, true);
        };
        let exact = prep.exact_bytes;
        let mut admitted = false;
        let exact_res = gv.reserve_live_growth(budget, exact, |room| {
            if exact <= room {
                admitted = true;
                exact
            } else {
                0
            }
        });
        if admitted {
            let mut held = b.lease.lock();
            let target = held.as_ref().map_or(0, |l| l.bytes()).saturating_add(exact);
            let transient = scratch.saturating_add(exact);
            if snap.cache.retained.resize(&mut held, target).is_err() {
                return refused(total_added, transient);
            }
            let Some(added) = b.live.apply_insert(snap, b, prep, budget, transient) else {
                let _ = snap.cache.retained.resize(&mut held, target - exact);
                return (total_added, true);
            };
            drop(held);
            total_added += added;
            exact_res.finish(budget);
            remaining = deferred;
            continue;
        }
        exact_res.finish(budget);
        b.live.state.write().budget_blocked_bytes = Some(Blocked::Growth(exact));
        return (total_added, true);
    }
    (total_added, false)
}

/// Flush one bounded chunk of `(key, is_added)` diff entries from `symmetric_difference`.
/// Returns `(nodes_added, aborted)` where `aborted` means cancellation or budget refusal.
#[allow(clippy::too_many_arguments)]
fn flush_diff_chunk(
    snap: &Snapshot,
    b: &Built,
    p: &Params,
    chunk: &mut Vec<([u64; 4], bool)>,
    indexed: &mut u64,
    graphs: &mut Option<Vec<u64>>,
    cancel: &(dyn Fn() -> bool + Sync),
    budget: u64,
) -> (usize, bool) {
    if chunk.is_empty() {
        return (0, false);
    }
    let mut new_pairs: Vec<(u64, u64)> = Vec::new();
    let mut pending_added: Vec<(u64, u64, u64)> = Vec::new();
    let mut saw_removal = false;
    {
        let st = b.live.read();
        let mut batch_seen: FxHashSet<(u64, u64)> = FxHashSet::default();
        for &(k, is_added) in chunk.iter() {
            let pair = (k[1], k[2]);
            if is_added {
                if st.seen(pair.0, pair.1) {
                    if st.node_of(pair.0, pair.1).is_some() {
                        *indexed = indexed.saturating_add(1);
                        record_caught_graph(graphs, k[3]);
                    }
                } else {
                    pending_added.push((pair.0, pair.1, k[3]));
                    if batch_seen.insert(pair) {
                        new_pairs.push(pair);
                    }
                }
            } else if st.node_of(pair.0, pair.1).is_some() {
                *indexed = indexed.saturating_sub(1);
                saw_removal = true;
            }
        }
    }
    chunk.clear();
    if saw_removal && graphs.as_ref().is_some_and(|g| g.len() > 1) {
        *graphs = None;
    }

    let mut total = 0usize;
    for sub in new_pairs.chunks(batch_rows(b.segment.dim)) {
        if cancel() {
            return (total, true);
        }
        let (added, left) = insert_batch_budgeted(snap, b, p, sub.to_vec(), budget, cancel);
        total += added;
        if left {
            return (total, true);
        }
    }
    if cancel() {
        return (total, true);
    }
    if !pending_added.is_empty() {
        let st = b.live.read();
        for (i, (s, o, g)) in pending_added.into_iter().enumerate() {
            if i & 255 == 255 && cancel() {
                return (total, true);
            }
            if st.node_of(s, o).is_some() {
                *indexed = indexed.saturating_add(1);
                record_caught_graph(graphs, g);
            }
        }
    }
    if cancel() {
        return (total, true);
    }
    if *indexed == 0 {
        *graphs = Some(Vec::new());
    }
    (total, false)
}

/// Insert the rows of `snap`'s delta that `b`'s graph lacks, in batches, until none is
/// left, `cancel` says stop, or the next batch would pass the vector memory budget, which
/// the layer counts against. Returns the nodes added.
///
/// Incremental catch-up bounds both scan work and peak scratch memory:
/// 1. When a prior caught-up watermark (`Caught::ins`) exists,
///    [`KeySet::symmetric_difference_range_cancellable`] seeks directly to the predicate
///    range with O(tree height) leaf cursors, skips shared leaves while polling `cancel`,
///    and streams target-predicate changes in bounded chunks of at most [`SCAN_BATCH`] rows.
/// 2. On an initial cold pass (no watermark yet), a forward `Bound<[u64; 4]>` cursor
///    advances in chunks of at most [`SCAN_BATCH`] rows and [`BATCH`] unseen pairs, polling
///    cancellation during scanning, counting, and before watermark publication.
pub(crate) fn catch_up(snap: &Snapshot, b: &Built, cancel: &(dyn Fn() -> bool + Sync)) -> usize {
    catch_up_with_budget(snap, b, cancel, super::budget())
}

pub(crate) fn catch_up_with_budget(
    snap: &Snapshot,
    b: &Built,
    cancel: &(dyn Fn() -> bool + Sync),
    budget: u64,
) -> usize {
    let (Some(_), Some(pred), Some(p)) = (b.graph.as_ref(), pred_in(b, snap), params_of(b)) else {
        return 0;
    };
    let pi = Perm::Pso.index();
    let ins_set = &snap.delta.ins[pi];
    let (lo, hi) = ([pred, 0, 0, 0], [pred, u64::MAX, u64::MAX, u64::MAX]);

    let prev_caught = b.live.read().caught.clone();

    // Fast path 1: identical delta KeySet as the last caught-up pass -> zero rows scanned.
    if let Some(ref prev) = prev_caught
        && prev.ins.same(ins_set)
    {
        if prev.commit < snap.commit {
            if cancel() {
                return 0;
            }
            let mut st = b.live.state.write();
            if st.caught.as_ref().is_none_or(|c| c.commit <= snap.commit) {
                st.caught = Some(Caught {
                    commit: snap.commit,
                    rows: prev.rows,
                    indexed: prev.indexed,
                    graphs: prev.graphs.clone(),
                    ins: ins_set.clone(),
                });
                st.budget_blocked_bytes = None;
                st.revision = st.revision.wrapping_add(1);
            }
        }
        return 0;
    }

    // Fast path 2: streaming incremental diff against the previous caught-up watermark
    // using bounded O(height) leaf cursors scoped directly to `[lo, hi]`.
    if let Some(prev) = prev_caught {
        if cancel() {
            return 0;
        }
        let mut pred_scanned = 0u64;
        let mut total_added = 0usize;
        let mut indexed = prev.indexed;
        let mut graphs = prev.graphs.clone();
        let mut chunk: Vec<([u64; 4], bool)> = Vec::new();
        let mut aborted = false;

        let completed =
            ins_set.symmetric_difference_range_cancellable(&prev.ins, &lo, &hi, cancel, |k| {
                pred_scanned += 1;
                chunk.push((*k, ins_set.contains(k)));
                if chunk.len() >= SCAN_BATCH {
                    let (added, stop) = flush_diff_chunk(
                        snap,
                        b,
                        &p,
                        &mut chunk,
                        &mut indexed,
                        &mut graphs,
                        cancel,
                        budget,
                    );
                    total_added += added;
                    if stop {
                        aborted = true;
                        return false;
                    }
                }
                true
            });

        b.live
            .catch_up_rows_scanned
            .fetch_add(pred_scanned, Ordering::Relaxed);
        if !completed || aborted || cancel() {
            return total_added;
        }
        if !chunk.is_empty() {
            let (added, stop) = flush_diff_chunk(
                snap,
                b,
                &p,
                &mut chunk,
                &mut indexed,
                &mut graphs,
                cancel,
                budget,
            );
            total_added += added;
            if stop || cancel() {
                return total_added;
            }
        }
        let rows = ins_set.count_between(&lo, &hi) as u64;
        if cancel() {
            return total_added;
        }
        let mut st = b.live.state.write();
        if st.caught.as_ref().is_none_or(|c| c.commit <= snap.commit) {
            st.caught = Some(Caught {
                commit: snap.commit,
                rows,
                indexed,
                graphs,
                ins: ins_set.clone(),
            });
            st.budget_blocked_bytes = None;
            st.revision = st.revision.wrapping_add(1);
        }
        return total_added;
    }

    // Cold pass (no prior caught-up watermark): advance a forward cursor in bounded chunks
    // of at most `SCAN_BATCH` rows and `BATCH` unseen pairs, polling cancellation mid-scan.
    let mut total = 0usize;
    let mut indexed_total = 0u64;
    let mut graphs: Option<Vec<u64>> = Some(Vec::new());
    let mut cursor: Bound<[u64; 4]> = Bound::Included(lo);
    loop {
        if cancel() {
            return total;
        }
        let mut scanned = 0usize;
        let mut last_key: Option<[u64; 4]> = None;
        let mut unseen_rows: Vec<(u64, u64, u64)> = Vec::new();
        let mut cancelled = false;
        let keys: Vec<(u64, u64)> = {
            let st = b.live.read();
            let mut seen: FxHashSet<(u64, u64)> = FxHashSet::default();
            let mut out = Vec::new();
            for k in ins_set.range((cursor, Bound::Included(hi))) {
                if scanned & 255 == 255 && cancel() {
                    cancelled = true;
                    break;
                }
                scanned += 1;
                last_key = Some(*k);
                let key = (k[1], k[2]);
                if st.seen(key.0, key.1) {
                    if st.node_of(key.0, key.1).is_some() {
                        indexed_total += 1;
                        record_caught_graph(&mut graphs, k[3]);
                    }
                } else {
                    unseen_rows.push((key.0, key.1, k[3]));
                    if seen.insert(key) {
                        out.push(key);
                    }
                }
                if out.len() >= batch_rows(b.segment.dim) || scanned >= SCAN_BATCH {
                    break;
                }
            }
            out
        };
        b.live
            .catch_up_rows_scanned
            .fetch_add(scanned as u64, Ordering::Relaxed);
        if cancelled || cancel() {
            return total;
        }

        let hit_cap = keys.len() >= batch_rows(b.segment.dim) || scanned >= SCAN_BATCH;
        if !keys.is_empty() {
            let (added, left) = insert_batch_budgeted(snap, b, &p, keys, budget, cancel);
            total += added;
            if left {
                return total;
            }
        }
        if cancel() {
            return total;
        }
        if !unseen_rows.is_empty() {
            let st = b.live.read();
            for (i, (s, o, g)) in unseen_rows.into_iter().enumerate() {
                if i & 255 == 255 && cancel() {
                    return total;
                }
                if st.node_of(s, o).is_some() {
                    indexed_total += 1;
                    record_caught_graph(&mut graphs, g);
                }
            }
        }
        if cancel() {
            return total;
        }
        if hit_cap && let Some(lk) = last_key {
            cursor = Bound::Excluded(lk);
            continue;
        }
        let rows = ins_set.count_between(&lo, &hi) as u64;
        if cancel() {
            return total;
        }
        let mut st = b.live.state.write();
        if st.caught.as_ref().is_none_or(|c| c.commit <= snap.commit) {
            st.caught = Some(Caught {
                commit: snap.commit,
                rows,
                indexed: indexed_total,
                graphs,
                ins: ins_set.clone(),
            });
            st.budget_blocked_bytes = None;
            st.revision = st.revision.wrapping_add(1);
        }
        return total;
    }
}

/// Whether `b`'s live layer cannot take another node within the vector memory budget as
/// it stands now, so catch-up leaves the rows it lacks pending. Computed on each call
/// (ignoring evictable result-cache entries), so it turns false as soon as the budget is
/// raised or other indexes shrink.
pub(crate) fn at_budget(snap: &Snapshot, b: &Built) -> bool {
    let (Some(_), Some(p)) = (b.graph.as_deref(), params_of(b)) else {
        return false;
    };
    let (blocked, pinned) = {
        let st = b.live.read();
        let blocked = st.budget_blocked_bytes.unwrap_or_else(|| {
            let next_id = st.base + st.graph.keys.len() as u32;
            Blocked::Growth(node_min_bytes(b.segment.dim, hnsw::level_of(next_id, &p)))
        });
        (blocked, Arc::strong_count(&st.graph) > 1)
    };
    // Retry a retained refusal against today's free pool credit, including
    // the scratch that was released when the attempt returned.
    let next_cost = match blocked {
        Blocked::Growth(n) => n,
        Blocked::Retained(n) => return n == u64::MAX || snap.cache.retained.reserve(n).is_err(),
        Blocked::Pinned { growth, retained } => {
            if !pinned {
                return false;
            }
            if snap.cache.retained.reserve(retained).is_err() {
                return true;
            }
            growth
        }
    };
    // A writer can reserve all remaining room temporarily. Reporting
    // that reservation as exhaustion would release waiters before the
    // batch commits and returns its unused credit.
    snap.generation
        .vectors
        .installed_bytes()
        .saturating_add(next_cost)
        > super::budget()
}

/// The rows of `snap`'s delta under `b`'s predicate that its graph holds, and those
/// still pending (vectors of the index's dimension it can score but does not hold yet).
pub(crate) fn overlay_split(snap: &Snapshot, b: &Built) -> (u64, u64) {
    let (Some(_), Some(pred)) = (b.graph.as_ref(), pred_in(b, snap)) else {
        return (0, 0);
    };
    let pi = Perm::Pso.index();
    let (lo, hi) = ([pred, 0, 0, 0], [pred, u64::MAX, u64::MAX, u64::MAX]);
    let rows = snap.delta.ins[pi].count_between(&lo, &hi) as u64;
    if rows == 0 {
        return (0, 0);
    }
    let st = b.live.read().clone();
    if let Some(indexed) = st.caught_up_indexed(snap, rows) {
        return (indexed, 0);
    }
    let gv = &snap.generation.vectors;
    let (mut indexed, mut pending, mut scanned) = (0u64, 0u64, 0u64);
    for k in snap.delta.ins[pi].range(lo..=hi) {
        scanned += 1;
        if st.node_of(k[1], k[2]).is_some() {
            indexed += 1;
        } else if !st.seen(k[1], k[2])
            && gv.overlay_vector(snap, k[2]).is_some_and(|v| {
                v.len() == b.segment.dim && !(b.config.metric == Metric::Cosine && norm(&v) == 0.0)
            })
        {
            pending += 1;
        }
    }
    b.live
        .overlay_split_rows_scanned
        .fetch_add(scanned, Ordering::Relaxed);
    (indexed, pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use crate::vector::{HnswConfig, VectorIndexConfig};
    use oxrdfio::RdfFormat;

    fn review_live_store() -> Store {
        review_live_store_dim(128)
    }

    fn review_live_store_dim(dim: usize) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store.pause_vector_catch_up(true);
        store.sequential_vector_builds(true);
        review_add_dim(&store, 0, 1, dim);
        store.compact().unwrap();
        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 4,
                ef_construction: 16,
                ef_search: 16,
            }),
            ..VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        store
    }

    fn review_add(store: &Store, start: usize, n: usize) {
        review_add_dim(store, start, n, 128);
    }

    fn review_add_dim(store: &Store, start: usize, n: usize, dim: usize) {
        let mut data = String::new();
        let v = crate::vector::canonical(&vec![1.; dim]);
        for i in start..start + n {
            data.push_str(&format!(
                "<urn:d:{i}> <urn:emb> \"{v}\"^^<urn:x-sparkles:vector> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
    }

    /// Manual scheduling comparison, run alone with --ignored --nocapture.
    /// Use the same total worker count in each arm and alternate arm order.
    #[test]
    #[ignore = "requires an idle host for the concurrent catch-up comparison"]
    fn sustained_catch_up_pool_comparison() {
        use crate::sparql::query;
        use std::sync::Barrier;
        use std::time::Instant;

        fn vector(i: usize) -> String {
            let values: [f32; 32] =
                std::array::from_fn(|d| ((i * 37 + d * 11 + i * d) as f32 * 0.013).sin());
            crate::vector::canonical(&values)
        }

        fn insert(store: &Store, start: usize, n: usize) {
            let mut data = String::new();
            for i in start..start + n {
                data.push_str(&format!(
                    "<urn:d:{i}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                    vector(i)
                ));
            }
            store
                .load(&[Source::from_bytes(
                    data.into_bytes(),
                    RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
        }

        for dedicated in [false, true, true, false, false, true] {
            let store = Store::in_memory(StoreOptions::default());
            store.pause_vector_catch_up(true);
            store.sequential_vector_builds(true);
            insert(&store, 0, 512);
            store.compact().unwrap();
            store
                .create_vector_index(
                    "emb",
                    VectorIndexConfig {
                        hnsw: Some(HnswConfig {
                            m: 8,
                            ef_construction: 32,
                            ef_search: 32,
                        }),
                        exact_threshold: 0,
                        ..VectorIndexConfig::new("urn:emb", 32)
                    },
                )
                .unwrap();
            assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
            let pool = |n| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(n)
                    .build()
                    .unwrap()
            };
            let readers = pool(if dedicated { 4 } else { 6 });
            let background = dedicated.then(|| pool(2));
            let workers = background.as_ref().unwrap_or(&readers);
            let barrier = Barrier::new(5);
            let (mut times, writes) = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for client in 0..4 {
                    let (barrier, store, readers) = (&barrier, &store, &readers);
                    handles.push(scope.spawn(move || {
                        let mut times = Vec::new();
                        barrier.wait();
                        for n in 0..256 {
                            let v = vector(5000 + 256 * client + n);
                            let q = format!(r#"SELECT ?s {{ ?s <urn:x-sparkles:vectorSearch> (<urn:emb> "{v}"^^<urn:x-sparkles:vector> 10) }}"#);
                            let t = Instant::now();
                            let count = readers.install(|| query(store.snapshot(), &q, &Default::default()).unwrap().rows().unwrap().len());
                            times.push(t.elapsed().as_micros());
                            assert_eq!(count, 10);
                        }
                        times
                    }));
                }
                barrier.wait();
                let t = Instant::now();
                for batch in 0..32 {
                    insert(&store, 512 + 64 * batch, 64);
                    let snap = store.snapshot();
                    let built = snap.generation.vectors.built("emb").unwrap();
                    assert_eq!(workers.install(|| catch_up(&snap, &built, &|| false)), 64);
                    assert_eq!(overlay_split(&snap, &built), ((batch as u64 + 1) * 64, 0));
                }
                let writes = t.elapsed();
                (
                    handles
                        .into_iter()
                        .flat_map(|h| h.join().unwrap())
                        .collect::<Vec<_>>(),
                    writes,
                )
            });
            times.sort_unstable();
            eprintln!(
                "dedicated={dedicated} writes_us={} query_p50_us={} query_p95_us={}",
                writes.as_micros(),
                times[times.len() / 2],
                times[times.len() * 95 / 100]
            );
        }
    }

    #[test]
    fn insert_crossing_sparse_threshold_admits_the_searched_graph() {
        let p = Params {
            m: 2,
            ef_construction: 16,
            seed: 0,
            sequential: true,
        };
        let pool =
            crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 64 * 1024).unwrap();
        let retained = crate::store::caches::Retained::default();
        retained.bind(&pool);
        // A single insert crosses the threshold, but the pinned dense
        // view alone needs 65535 four-byte marks on a cold worker.
        assert!(matches!(insert_workers(&retained, 65535, 1, &p), Err(need) if need >= 65535 * 4));
        assert_eq!(pool.domain_stats().retained_reserved, 0);
        let next = insert_workers(&retained, 65536, 1, &p).unwrap();
        assert!(next.bytes() <= 64 * 1024);
        drop(next);
        assert_eq!(pool.domain_stats().retained_reserved, 0);
    }

    #[test]
    fn review_r2_live_layers_fit_one_worker() {
        let store = Store::in_memory(StoreOptions::default());
        store.pause_vector_catch_up(true);
        store.sequential_vector_builds(true);
        review_add(&store, 0, 43);
        store.compact().unwrap();
        let cfg = VectorIndexConfig {
            hnsw: Some(HnswConfig {
                m: 2,
                ef_construction: 4096,
                ef_search: 16,
            }),
            ..VectorIndexConfig::new("urn:emb", 128)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        let snap = store.snapshot();
        let b = snap.generation.vectors.built("emb").unwrap();
        let p = params_of(&b).unwrap();
        let graph = b.graph.as_deref().unwrap();
        assert_eq!(graph.nodes, 43);
        let live = b.live.read().clone();
        let view = View { graph, live: &live };
        let v = [1.; 128];
        let norms = [norm(&v)];
        let vecs = Vectors {
            seg: &b.segment,
            node_rows: &b.node_rows,
            live: &live,
            batch: &[Arc::from(v)],
            batch_norms: &norms,
            first: 43,
            metric: b.config.metric,
            len: 44,
        };
        let level = hnsw::level_of(43, &p);
        assert!(level >= 4);
        let cap = 166_144;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, cap).unwrap();
        let retained = crate::store::caches::Retained::default();
        retained.bind(&pool);
        let workers = hnsw::Workers::reserve(&retained, 44, 4096, 2, 1, 64).unwrap();
        assert_eq!(workers.bytes(), cap);
        // One Rayon thread keeps every layer on the allocation observer's thread.
        let threads = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (chosen, stats) = threads.install(|| {
            crate::test_alloc::record_alloc_stats(|| {
                choose(&vecs, &view, &[level as u8], 43, &p, &workers, &|| false)
            })
        });
        let chosen = chosen.unwrap();
        assert_eq!(chosen[0].len(), level + 1);
        assert!(!chosen[0][0].is_empty());
        eprintln!("live worker peak={} credit={cap}", stats.peak_live);
        assert!(stats.peak_live as u64 <= cap, "{stats:?} exceeded {cap}");
    }

    #[test]
    fn review_r2_skipped_table_charges_allocated_buckets() {
        let store = review_live_store();
        let snap = store.snapshot();
        let b = snap.generation.vectors.built("emb").unwrap();
        let p = params_of(&b).unwrap();
        let first = b.live.read().base;
        let workers = insert_workers(&snap.cache.retained, first, 0, &p).unwrap();
        let prep = b
            .live
            .prepare_insert(&b, vec![((1, 1), None)], &p, &workers, &|| false)
            .unwrap();
        let exact = prep.exact_bytes;
        let (added, stats) = crate::test_alloc::record_alloc_stats(|| {
            b.live.apply_insert(&snap, &b, prep, u64::MAX, exact)
        });
        assert_eq!(added, Some(0));
        assert_eq!(stats.total_alloc as u64, exact);
    }

    #[test]
    fn review_r2_shared_row_layout() {
        for dim in [128, 129, 131] {
            let data = vec![1.0f32; dim];
            let (row, stats) = crate::test_alloc::record_alloc_stats(|| Arc::<[f32]>::from(&*data));
            assert_eq!(row.len(), dim);
            assert_eq!(
                row_bytes(dim),
                (stats.total_alloc + HANDLE_BYTES) as u64,
                "dim={dim}"
            );
        }
    }

    #[test]
    fn review_pinned_live_append_accounts_for_capacity() {
        for dim in [128, 129, 131] {
            let store = review_live_store_dim(dim);
            review_add_dim(&store, 1, 16, dim);
            let snap = store.snapshot();
            let gv = &snap.generation.vectors;
            let b = gv.built("emb").unwrap();
            let cap = 8 << 20;
            let pool = crate::sparql::pool::QueryPool::with_retained_capacity(cap, cap).unwrap();
            store.bind_bulk_pool(&pool);
            assert_eq!(catch_up(&snap, &b, &|| false), 16);
            let pin = b.live.read().clone();
            gv.evict_overlay();
            assert_eq!(pin.vector(pin.base).0, vec![1.; dim]);
            review_add_dim(&store, 17, 1, dim);
            assert_eq!(catch_up(&store.snapshot(), &b, &|| false), 1);
            gv.evict_overlay();
            let after = b.live.read().clone();
            assert_eq!(after.graph.data.capacity(), 0);
            assert_eq!(after.graph.shared.capacity(), 17);
            for (i, row) in pin.graph.shared.iter().enumerate() {
                assert!(Arc::ptr_eq(row, &after.graph.shared[i]));
                let x = pin.base + i as u32;
                assert_eq!(pin.vector(x), after.vector(x));
            }
            assert_eq!(after.graph.norms.capacity(), 17);
            assert_eq!(gv.index_used_bytes(), b.bytes() + pin.bytes());
            let reserved = pool.domain_stats().retained_reserved;
            let retired = pin.bytes();
            drop(pin);
            assert_eq!(pool.domain_stats().retained_reserved + retired, reserved);
            assert_eq!(gv.index_used_bytes(), b.bytes());
            assert_eq!(after.vector(after.base).0, vec![1.; dim]);
        }
    }

    #[test]
    fn review_r2_publication_overlap_refusal_and_retry() {
        // Supply prepared lists directly to isolate publication allocations
        // from search scratch and from the allocations moved into the graph.
        for pinned in [false, true] {
            for skipped in [false, true] {
                let store = review_live_store();
                let snap = store.snapshot();
                let b = snap.generation.vectors.built("emb").unwrap();
                let cap = 1 << 20;
                let pool =
                    crate::sparql::pool::QueryPool::with_retained_capacity(cap, cap).unwrap();
                store.bind_bulk_pool(&pool);
                let prepare = |i: u32| {
                    let st = b.live.read();
                    let first = st.base + st.nodes() as u32;
                    let key = (i as u64, 1);
                    let mut prep = PreparedInsert {
                        first,
                        valid: vec![],
                        bdata: vec![],
                        bnorms: vec![],
                        levels: vec![],
                        skipped: vec![],
                        chosen: vec![],
                        updates: vec![],
                        exact_bytes: 0,
                        new_sides: 0,
                    };
                    if skipped {
                        prep.skipped.push(key);
                    } else {
                        prep.valid.push(key);
                        prep.bdata.push(Arc::from([1.; 128]));
                        prep.bnorms.push(1.);
                        prep.levels.push(0);
                        prep.chosen.push(vec![vec![0]]);
                        prep.updates.push(((i as u8, 0), vec![first]));
                    }
                    (prep.exact_bytes, prep.new_sides) = exact_insert_bytes(
                        &st,
                        first,
                        128,
                        prep.valid.len(),
                        prep.skipped.len(),
                        &prep.chosen,
                        &prep.updates,
                    );
                    prep
                };
                // Grow to a full table and force the next insert to rehash.
                for i in 0..7 {
                    let prep = prepare(i);
                    let _credit = snap.cache.retained.reserve(prep.exact_bytes).unwrap();
                    assert!(b.live.apply_insert(&snap, &b, prep, u64::MAX, 0).is_some());
                }
                let pin = pinned.then(|| b.live.read().clone());
                let prep = prepare(7);
                let exact = prep.exact_bytes;
                let (before, revision, overlap) = {
                    let st = b.live.read();
                    assert_eq!(st.graph.by_key.capacity(), 7);
                    if !skipped {
                        assert_eq!(st.graph.side.capacity(), 7);
                    }
                    let extra = if pinned {
                        st.bytes() + PIN_BYTES
                    } else {
                        st.graph.overlap(prep.valid.len(), 1, prep.new_sides)
                    };
                    (st.bytes(), st.revision(), extra)
                };
                let retained = &snap.cache.retained;
                let _old = retained.reserve(before).unwrap();
                let _growth = retained.reserve(exact).unwrap();
                let held = retained
                    .reserve(cap - before - exact - overlap + 1)
                    .unwrap();
                let baseline = pool.domain_stats().retained_reserved;
                assert_eq!(b.live.apply_insert(&snap, &b, prep, u64::MAX, exact), None);
                assert_eq!(b.live.read().revision(), revision);
                assert_eq!(b.live.read().bytes(), before);
                assert_eq!(b.live.read().graph.by_key.capacity(), 7);
                assert_eq!(pool.domain_stats().retained_reserved, baseline);
                drop(held);
                let prep = prepare(7);
                let (added, stats) = crate::test_alloc::record_alloc_stats(|| {
                    b.live.apply_insert(&snap, &b, prep, u64::MAX, exact)
                });
                assert_eq!(added, Some(usize::from(!skipped)));
                assert!(
                    stats.total_alloc as u64 <= exact + overlap,
                    "{stats:?} {exact} {overlap}"
                );
                assert_eq!(b.live.read().bytes(), before + exact);
                assert_eq!(b.live.read().graph.by_key.capacity(), 14);
                drop(pin);
                assert_eq!(pool.domain_stats().retained_reserved, before + exact);
            }
        }
    }

    #[test]
    fn review_live_scratch_refusal_is_visible_and_retryable() {
        let store = review_live_store();
        review_add(&store, 1, 8);
        let snap = store.snapshot();
        let b = snap.generation.vectors.built("emb").unwrap();
        let cap = 1 << 20;
        let pool = crate::sparql::pool::QueryPool::with_retained_capacity(cap, cap).unwrap();
        store.bind_bulk_pool(&pool);
        let g = b.graph.as_ref().unwrap();
        let p = params_of(&b).unwrap();
        let mut bound = Growth::default();
        for _ in 0..8 {
            bound.add(g, 128, &p, g.nodes as u32, true);
        }
        let growth = bound.total(b.live.read().graph.tables());
        let batch = 8 * (128 * 4 + 384);
        let held = pool
            .retained_parent()
            .reserve(cap - batch - growth - 1024)
            .unwrap();
        assert_eq!(catch_up(&snap, &b, &|| false), 0);
        assert!(b.live.read().budget_blocked_bytes.is_some());
        assert!(store.vector_index("emb").unwrap().overlay.over_budget);
        assert_eq!(overlay_split(&snap, &b), (0, 8));
        drop(held);
        let held = pool
            .retained_parent()
            .reserve(cap - batch - growth - 5000)
            .unwrap();
        assert!(!at_budget(&snap, &b));
        assert_eq!(catch_up(&snap, &b, &|| false), 8);
        drop(held);
        assert!(!at_budget(&snap, &b));
        assert_eq!(overlay_split(&snap, &b), (8, 0));
    }

    #[test]
    fn incremental_catch_up_scans_only_new_rows_and_skips_caught_up_overlay_walk() {
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        store.pause_vector_catch_up(true);

        // Load base vectors and build index.
        let mut base = String::new();
        for i in 0..64usize {
            let v = [1.0, (i as f32) * 0.01, 0.2, 0.3];
            base.push_str(&format!(
                "<urn:b:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                base.into_bytes(),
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
            ..VectorIndexConfig::new("urn:emb", 4)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        // Commit 1: insert 1,200 new vectors (> 2 * BATCH = 1024) into the delta.
        let mut c1 = String::new();
        for i in 0..1_200usize {
            let v = [(i as f32 * 0.03).cos(), (i as f32 * 0.03).sin(), 0.5, 0.1];
            c1.push_str(&format!(
                "<urn:d1:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                c1.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let snap1 = store.snapshot();
        let built = snap1.generation.vectors.built("emb").unwrap();
        let added1 = catch_up(&snap1, &built, &|| false);
        assert_eq!(added1, 1_200);
        // Forward cursor scans each row exactly once (1,200), NOT 512 + 1024 + 1200 = 2,736!
        assert_eq!(
            built.live.catch_up_rows_scanned(),
            1_200,
            "cold cursor catch-up must scan each delta row once"
        );

        // Once caught up, overlay_split answers in O(log N) with zero rows scanned.
        assert_eq!(overlay_split(&snap1, &built), (1_200, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // Repeat catch_up on the exact same snapshot: 0 additional rows scanned.
        assert_eq!(catch_up(&snap1, &built, &|| false), 0);
        assert_eq!(built.live.catch_up_rows_scanned(), 1_200);

        // Commit 2: add just 25 new vectors on top of the 1,200 existing delta vectors.
        let mut c2 = String::new();
        for i in 0..25usize {
            let v = [(i as f32 * 0.11).cos(), (i as f32 * 0.11).sin(), 0.8, 0.2];
            c2.push_str(&format!(
                "<urn:d2:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                c2.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let snap2 = store.snapshot();
        let before_scan = built.live.catch_up_rows_scanned();
        let added2 = catch_up(&snap2, &built, &|| false);
        let delta_scanned = built.live.catch_up_rows_scanned() - before_scan;
        assert_eq!(added2, 25);
        assert_eq!(
            delta_scanned, 25,
            "incremental watermark diff must inspect only the 25 newly added keys, not rescan all 1,225"
        );
        assert_eq!(overlay_split(&snap2, &built), (1_225, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);
    }

    #[test]
    fn incremental_catch_up_handles_deletes_multi_graph_churn_and_cancel_retry() {
        use std::sync::atomic::AtomicUsize;

        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        store.pause_vector_catch_up(true);

        // Base vectors and HNSW index.
        let mut base = String::new();
        for i in 0..48usize {
            let v = [1.0, (i as f32) * 0.02, 0.3, 0.4];
            base.push_str(&format!(
                "<urn:base:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                base.into_bytes(),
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
            ..VectorIndexConfig::new("urn:emb", 4)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        // 1) Insert 200 delta vectors in <urn:g:0> and catch up.
        let mut ins1 = String::new();
        for i in 0..200usize {
            let v = [(i as f32 * 0.05).cos(), (i as f32 * 0.05).sin(), 0.5, 0.1];
            ins1.push_str(&format!(
                "<urn:del:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                ins1.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap1 = store.snapshot();
        let built = snap1.generation.vectors.built("emb").unwrap();
        assert_eq!(catch_up(&snap1, &built, &|| false), 200);
        assert_eq!(overlay_split(&snap1, &built), (200, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // 2) Delete 50 of those delta quads -> incremental diff must decrement `indexed`
        // cleanly and still serve O(log N) overlay_split with 0 scanned rows.
        let mut del_q = String::from("DELETE DATA { GRAPH <urn:g:0> {\n");
        for i in 0..50usize {
            let v = [(i as f32 * 0.05).cos(), (i as f32 * 0.05).sin(), 0.5, 0.1];
            del_q.push_str(&format!(
                "  <urn:del:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        del_q.push_str("} }");
        crate::sparql::update::update(&store, &del_q, &crate::sparql::QueryOptions::default())
            .unwrap();
        let snap2 = store.snapshot();
        assert_eq!(catch_up(&snap2, &built, &|| false), 0);
        assert_eq!(overlay_split(&snap2, &built), (150, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // 3) Insert the SAME (s, o) pair across 80 distinct graphs (> MAX_CAUGHT_GRAPHS=64).
        let shared_v = [0.25, 0.5, 0.75, 0.1];
        let mut mg = String::new();
        for g in 0..80usize {
            mg.push_str(&format!(
                "<urn:multi:one> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:mg:{g:03}> .\n",
                crate::vector::canonical(&shared_v)
            ));
        }
        store
            .load(&[Source::from_bytes(mg.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let snap3 = store.snapshot();
        assert_eq!(catch_up(&snap3, &built, &|| false), 1);
        assert_eq!(overlay_split(&snap3, &built), (230, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // 4) Unrelated-predicate churn (600 triples on <urn:aaa_other>): range-scoped
        // leaf cursor seeks directly to <urn:emb> without scanning unrelated predicates.
        let mut other = String::new();
        for i in 0..600usize {
            other.push_str(&format!("<urn:o:{i:04}> <urn:aaa_other> \"val-{i}\" .\n"));
        }
        store
            .load(&[Source::from_bytes(
                other.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap4 = store.snapshot();
        let scan_before_other = built.live.catch_up_rows_scanned();
        assert_eq!(catch_up(&snap4, &built, &|| false), 0);
        assert_eq!(
            built.live.catch_up_rows_scanned() - scan_before_other,
            0,
            "unrelated-predicate churn must scan 0 target rows"
        );
        assert_eq!(overlay_split(&snap4, &built), (230, 0));

        // 5) Large multi-chunk diff (> SCAN_BATCH = 4096 rows): cancel mid-chunk, verify
        // partial progress does not corrupt watermark, and retry finishes with exact counts.
        let mut big = String::new();
        for i in 0..5_000usize {
            let v = [
                (i as f32 * 0.013).cos(),
                (i as f32 * 0.013).sin(),
                (i as f32 * 0.007).cos(),
                0.2,
            ];
            big.push_str(&format!(
                "<urn:big:{i:05}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
                crate::vector::canonical(&v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                big.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap5 = store.snapshot();
        let big_polls = AtomicUsize::new(0);
        let cancel_mid_big = || big_polls.fetch_add(1, Ordering::Relaxed) >= 10;
        let partial = catch_up(&snap5, &built, &cancel_mid_big);
        assert!(
            partial < 5_000,
            "mid-stream cancel must stop before indexing all 5,000 rows (got {partial})"
        );
        // Watermark must still be at snap4, not snap5, so retry indexes the remainder.
        let rest = catch_up(&snap5, &built, &|| false);
        assert_eq!(partial + rest, 5_000);
        assert_eq!(overlay_split(&snap5, &built), (5_230, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // 6) Cancellation during a shared-leaf run BEFORE any changed key is yielded:
        //    5,230 rows span > 80 leaves under `<urn:emb>`. Insert 1 trailing vector so
        //    all leading leaves are shared; cancel trips on the 3rd poll (inside the
        //    shared-leaf skip loop) before the single new key is ever delivered!
        let tail_nq = format!(
            "<urn:tail:one> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
            crate::vector::canonical(&[0.9, 0.1, 0.2, 0.3])
        );
        store
            .load(&[Source::from_bytes(
                tail_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap6 = store.snapshot();
        let shared_polls = AtomicUsize::new(0);
        let before_shared_scan = built.live.catch_up_rows_scanned();
        let added_shared = catch_up(&snap6, &built, &|| {
            shared_polls.fetch_add(1, Ordering::Relaxed) >= 2
        });
        assert_eq!(
            added_shared, 0,
            "cancellation inside shared-leaf run must abort before indexing trailing key"
        );
        assert_eq!(
            built.live.catch_up_rows_scanned() - before_shared_scan,
            0,
            "must cancel during shared-leaf skip before yielding any changed key"
        );
        assert!(shared_polls.load(Ordering::Relaxed) >= 2);
        // Watermark stayed at snap5; retry indexes the 1 trailing key and catches up.
        assert_eq!(catch_up(&snap6, &built, &|| false), 1);
        assert_eq!(overlay_split(&snap6, &built), (5_231, 0));
        assert_eq!(built.live.overlay_split_rows_scanned(), 0);

        // 7) Cold pass final short-batch cancellation BEFORE watermark publication:
        //    build a fresh store with 16 delta rows (< BATCH), trip cancel right after
        //    batch insertion (before publishing `st.caught`), and verify `st.caught`
        //    stays `None` until retry succeeds.
        let store2 = Store::in_memory(StoreOptions::default());
        store2.sequential_vector_builds(true);
        store2.pause_vector_catch_up(true);
        let mut base2 = String::new();
        for i in 0..16usize {
            base2.push_str(&format!(
                "<urn:c2b:{i:02}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&[1.0, i as f32 * 0.1, 0.2, 0.3])
            ));
        }
        store2
            .load(&[Source::from_bytes(
                base2.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store2.compact().unwrap();
        store2
            .create_vector_index(
                "emb",
                VectorIndexConfig {
                    hnsw: Some(HnswConfig {
                        m: 8,
                        ef_construction: 32,
                        ef_search: 32,
                    }),
                    exact_threshold: 0,
                    ..VectorIndexConfig::new("urn:emb", 4)
                },
            )
            .unwrap();
        assert_eq!(store2.wait_vector_index("emb").unwrap().state, "ready");
        let mut short_d = String::new();
        for i in 0..16usize {
            short_d.push_str(&format!(
                "<urn:c2d:{i:02}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&[0.5, i as f32 * 0.1, 0.7, 0.1])
            ));
        }
        store2
            .load(&[Source::from_bytes(
                short_d.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap_c2 = store2.snapshot();
        let built2 = snap_c2.generation.vectors.built("emb").unwrap();
        // Interrupt link construction, then interrupt after insertion
        // but before watermark publication. Neither stop can lose rows.
        let cold_polls = AtomicUsize::new(0);
        assert_eq!(
            catch_up(&snap_c2, &built2, &|| {
                cold_polls.fetch_add(1, Ordering::Relaxed) >= 5
            }),
            0
        );
        assert_eq!(built2.live.read().nodes(), 0);
        assert!(built2.live.read().caught.is_none());
        let added_c2 = catch_up(&snap_c2, &built2, &|| built2.live.read().nodes() == 16);
        assert_eq!(added_c2, 16);
        assert!(
            built2.live.read().caught.is_none(),
            "cancellation after final short-batch insertion must not publish cold watermark"
        );
        // Retry publishes the watermark cleanly without re-inserting already-seen nodes.
        assert_eq!(catch_up(&snap_c2, &built2, &|| false), 0);
        assert!(built2.live.read().caught.is_some());
        assert_eq!(overlay_split(&snap_c2, &built2), (16, 0));
        assert_eq!(built2.live.overlay_split_rows_scanned(), 0);
    }

    #[test]
    fn catch_up_budget_reserves_skipped_pairs_and_frozen_side_links_with_empty_cache() {
        let make_single_frozen_store = || {
            let store = Store::in_memory(StoreOptions::default());
            store.sequential_vector_builds(true);
            store.pause_vector_catch_up(true);
            let base = format!(
                "<urn:b0> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&[1.0, 0.0])
            );
            store
                .load(&[Source::from_bytes(
                    base.into_bytes(),
                    RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            store.compact().unwrap();
            let cfg = VectorIndexConfig {
                hnsw: Some(HnswConfig {
                    m: 2,
                    ef_construction: 8,
                    ef_search: 8,
                }),
                exact_threshold: 0,
                ..VectorIndexConfig::new("urn:emb", 2)
            };
            store.create_vector_index("emb", cfg).unwrap();
            assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
            store
        };

        // Case A: Skipped pairs (wrong-dimension vector and plain literal) at the exact
        // budget boundary with an empty result cache must not push used_bytes over budget.
        let store_skip = make_single_frozen_store();
        let snap0 = store_skip.snapshot();
        let gv_skip = &snap0.generation.vectors;
        assert_eq!(gv_skip.result_cache().used_bytes(), 0);
        let base_used = gv_skip.used_bytes();

        let bad_rows = format!(
            "<urn:bad1> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n\
             <urn:bad2> <urn:emb> \"not-a-vector\" .\n",
            crate::vector::canonical(&[1.0, 2.0, 3.0])
        );
        store_skip
            .load(&[Source::from_bytes(
                bad_rows.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap_skip = store_skip.snapshot();
        let built_skip = snap_skip.generation.vectors.built("emb").unwrap();

        // A pending batch can occupy all free bytes until it publishes.
        // Enforce the reservation for admission without declaring catch-up
        // finished in the middle of the write.
        let cap = crate::vector::budget();
        let in_flight = gv_skip.reserve_live_growth(cap, cap, |room| room);
        assert_eq!(gv_skip.index_used_bytes(), cap);
        assert!(!at_budget(&snap_skip, &built_skip));
        drop(in_flight);
        assert_eq!(gv_skip.index_used_bytes(), base_used);

        // Exact cap (0 bytes headroom): neither skipped pair may be inserted.
        let added = catch_up_with_budget(&snap_skip, &built_skip, &|| false, base_used);
        assert_eq!(added, 0);
        assert_eq!(
            snap_skip.generation.vectors.used_bytes(),
            base_used,
            "skipped pairs must not grow live layer past exact budget with empty cache"
        );
        assert!(built_skip.live.read().caught.is_none());

        // The initial table holds three entries. One byte short cannot
        // install either key. At capacity both fit with no second allocation.
        let table = table_bytes_for::<((u64, u64), u32)>(3) as u64;
        catch_up_with_budget(&snap_skip, &built_skip, &|| false, base_used + table - 1);
        assert_eq!(gv_skip.used_bytes(), base_used);
        catch_up_with_budget(&snap_skip, &built_skip, &|| false, base_used + table);
        assert_eq!(gv_skip.used_bytes(), base_used + table);
        assert!(built_skip.live.read().caught.is_some());

        // The third key fits without growth but copying a pinned table
        // needs independent credit. Retry in place after releasing the pin.
        let pin = built_skip.live.read().clone();
        store_skip
            .load(&[Source::from_bytes(
                b"<urn:bad3> <urn:emb> \"bad\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let latest = store_skip.snapshot();
        catch_up_with_budget(&latest, &built_skip, &|| false, base_used + table);
        assert_eq!(gv_skip.used_bytes(), base_used + table);
        assert_eq!(built_skip.live.read().revision(), pin.revision());
        drop(pin);
        catch_up_with_budget(&latest, &built_skip, &|| false, base_used + table);
        assert_eq!(gv_skip.used_bytes(), base_used + table);
        assert!(built_skip.live.read().is_caught_up(&latest, 3));

        // Case B: Valid vector linking to the frozen node (`m = 2`) with an empty cache.
        // Include both complete hash tables as well as both link lists.
        let store_valid = make_single_frozen_store();
        let snap_v0 = store_valid.snapshot();
        assert_eq!(snap_v0.generation.vectors.result_cache().used_bytes(), 0);
        let base_v = snap_v0.generation.vectors.used_bytes();

        let good_row = format!(
            "<urn:d0> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&[0.0, 1.0])
        );
        store_valid
            .load(&[Source::from_bytes(
                good_row.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap_v1 = store_valid.snapshot();
        let built_v = snap_v1.generation.vectors.built("emb").unwrap();
        let p = params_of(&built_v).unwrap();
        let g = built_v.graph.as_deref().unwrap();
        let level = hnsw::level_of(g.nodes as u32, &p);
        let shared_layers = level.min(g.top) + 1;
        let side =
            table_bytes_for::<LinkUpdate>(sparkles_budget::sizes::table_capacity(shared_layers))
                as u64;
        let exact_cost = node_min_bytes(2, level) + table + side + shared_layers as u64 * 8;

        for headroom in [0u64, 73, 100, exact_cost - 1] {
            let cap = base_v + headroom;
            let added = catch_up_with_budget(&snap_v1, &built_v, &|| false, cap);
            assert_eq!(
                added, 0,
                "headroom {headroom} below exact node cost {exact_cost} must refuse insert"
            );
            assert!(
                snap_v1.generation.vectors.used_bytes() <= cap,
                "used_bytes {} exceeded budget {cap}",
                snap_v1.generation.vectors.used_bytes()
            );
        }

        // At `base_v + exact_cost`, the valid node is admitted to the exact byte with zero overshoot.
        let cap_ok = base_v + exact_cost;
        let added = catch_up_with_budget(&snap_v1, &built_v, &|| false, cap_ok);
        assert_eq!(added, 1);
        let final_used = snap_v1.generation.vectors.used_bytes();
        assert_eq!(
            final_used, cap_ok,
            "expected exact growth including outgoing + frozen side list ({exact_cost} B)"
        );
        assert!(built_v.live.read().caught.is_some());
    }

    #[test]
    fn wide_batches_bound_the_copied_payload() {
        assert_eq!(batch_rows(16), BATCH);
        for dim in [256, 384, 768, 1536, crate::vector::MAX_DIM] {
            let rows = batch_rows(dim);
            assert!((1..=BATCH).contains(&rows));
            assert!(rows * dim * size_of::<f32>() <= 512 * 1024);
        }
    }
}
