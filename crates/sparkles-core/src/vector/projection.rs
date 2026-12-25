//! Two-dimensional projections of a vector index (spec U11 §3.3).
//!
//! * **PCA.** The two leading principal components are found from a sample of up to
//!   [`MAX_SAMPLE`] vectors by randomized subspace iteration: a block of
//!   [`BLOCK`] directions is multiplied by the sample's covariance a few times and
//!   orthonormalized, and the small matrix of the block is then diagonalized exactly
//!   with Jacobi rotations. Every vector of the index is projected on the two components.
//!   Under the cosine metric the vectors are normalized first, so that direction alone
//!   places them.
//! * **Entities.** A subject with several vectors under the predicate, in several graphs or
//!   with several values, is placed at the mean of their projections.
//! * **Neighbour layout.** The index's HNSW graph links each vector to its near neighbours
//!   on its bottom layer. The layout starts from the PCA positions and moves each entity
//!   toward its neighbours and away from crowded cells of a grid, a simplified form of
//!   ForceAtlas2's attraction and repulsion. The steps are computed from the positions of
//!   the step before, so the result depends only on the seed.
//! * **Answers.** A projection keeps, per entity, its subject id, its position, its class
//!   and a sampling priority, 24 bytes in all. A region's points are those of lowest
//!   priority inside it, so zooming in keeps the points already shown and adds others.
//! * **Views.** A caller that reads part of the dataset gets a projection of its own,
//!   computed from the vectors its view reads and no others. The PCA, the positions, the
//!   counts and the classes then depend on nothing the view hides, which filtering the
//!   points of a full projection would not give. The neighbour layout is not offered to
//!   such a caller, because the links of the HNSW graph were chosen among all vectors.

use super::index::Segment;
use super::{Metric, from_key};
use crate::access::preparation::{CONTEXT_BYTES, Map};
use crate::access::triples::controlled::{bound_read_identity, read_identity};
use crate::access::{GraphAccess, Preparation, PreparedView, Reservation};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::Perm;
use crate::store::Chunk;
use crate::store::Snapshot;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// The most vectors the PCA learns its components from.
pub const MAX_SAMPLE: usize = 100_000;
/// The most points an answer holds.
pub const MAX_POINTS: usize = 50_000;
/// The cells of a side of the density grid.
pub const GRID: usize = 256;
/// The directions of the subspace iteration: the two components and six more, which make
/// the two leading ones converge in a few rounds.
pub const BLOCK: usize = 8;
/// Rounds of subspace iteration.
const ROUNDS: usize = 8;
/// No class, in [`Projection::classes`].
pub const NO_CLASS: u32 = u32::MAX;
/// Bytes a projection keeps per entity: subject, position, class and priority.
pub const BYTES_PER_POINT: u64 = 24;

/// The sizes a projection's working memory depends on, for [`working_bytes`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    /// every vector projected: the base rows and those inserted since
    pub rows: usize,
    /// the vectors read from the snapshot's delta rather than the index file
    pub inserted: usize,
    pub dim: usize,
    /// the vectors the PCA learns from, at most [`MAX_SAMPLE`]
    pub sample: usize,
    pub method: Option<ProjectionMethod>,
    /// the bottom-layer links of a graph node, `2M`
    pub links: usize,
    /// the live nodes the layout copies: at most the snapshot's inserted pairs
    pub live_nodes: usize,
    /// the threads the parallel steps run on
    pub threads: usize,
}

/// An upper bound of the bytes a projection's computation holds at once: the rows and
/// their projections, the sample the PCA learns from and its workspaces, the points, and
/// for the neighbour layout the copy of the live layer, the edges and the adjacency.
pub fn working_bytes(w: Work) -> u64 {
    let rows = w.rows as u64;
    let dim = w.dim as u64;
    let threads = w.threads.max(1) as u64;
    // a row, its projection, its order, its point and its place among the base rows
    let per_row = 32 + 16 + 8 + 4 + 8;
    // a point's subject, sums, position, priority and class
    let per_point = 8 + 24 + 8 + 4 + 4;
    let k = (BLOCK as u64).min(dim.max(1));
    let mut bytes = rows * (per_row + per_point)
        + w.inserted as u64 * dim * 4
        + (w.sample as u64).min(rows) * dim * 8
        // the PCA's blocks of directions and its accumulators, one per thread, and a row's
        // buffer per thread when every row is projected
        + (threads + 4) * k * dim * 8
        + threads * dim * 8
        + 64 * 64 * 8;
    if w.method == Some(ProjectionMethod::Neighbours) {
        let links = w.links as u64;
        // the inserted pairs, the copy of their live nodes and of the frozen nodes'
        // replacement links, an edge kept, both directions of the adjacency, and the
        // layout's positions and grid
        bytes += w.live_nodes as u64 * (32 + 16 + links * 4 + 32)
            + rows * links * 4
            + rows * (links * (8 + 8) + 32)
            + 512 * 512 * 12;
    }
    bytes
}

/// What a projection reads: every quad of its snapshot, or those of a view. The triples a
/// view hides are out of the snapshot it reads, so only the graphs are left to check.
#[derive(Clone, Default)]
pub struct Readable {
    /// the view, or `None` for a projection of the whole dataset
    view: Option<Arc<View>>,
    /// what the view's preparation admitted for the projection's points
    points: Option<Arc<Reservation>>,
}

/// A view prepared for a projection, with the credit of its storage. The storage precedes
/// the credit, so that it is freed first.
struct View {
    /// the readable graph ids, the default graph's among them, or `None` for every graph
    graphs: Option<FxHashMap<u64, ()>>,
    /// the key of the view (see [`view_key`]), whose text a cache can share
    key: Arc<str>,
    /// the bound policy and the mask, which own their credit
    prepared: PreparedView,
    /// the credit of `graphs` and `key`
    held: Reservation,
}

impl Readable {
    /// What `access` reads of `head`: the snapshot without the triples it hides, and its
    /// graphs. The mask, the bound policy, the graph set and the key are admitted by
    /// `preparation` before they are allocated, and its controls stop the work. `head` has
    /// its evidence pinned, so that the mask and the key are of one configuration.
    pub(crate) fn of(
        access: &GraphAccess,
        head: &Arc<Snapshot>,
        preparation: &Preparation,
    ) -> Result<(Arc<Snapshot>, Readable)> {
        let mut held = preparation.reserve(std::mem::size_of::<View>() as u64 + 64)?;
        let prepared = access.masked_controlled_read_only(head, preparation)?;
        let bound = prepared.access();
        let (key, key_held) = read_identity(bound, head, preparation)?;
        // the counters of the shared text, and its padding
        held.merge(preparation.reserve(key.len() as u64 + 32)?);
        let shared: Arc<str> = key.as_str().into();
        drop(key);
        drop(key_held);
        let snap = prepared.snapshot_arc();
        let graphs = if bound.reads_all() {
            None
        } else {
            let mut ids = Map::new(preparation)?;
            if bound.read.default_graph() {
                ids.insert(Id::DEFAULT_GRAPH.0, ())?;
            }
            preparation.scan_graph_ids(&snap, |g| {
                if g != Id::DEFAULT_GRAPH
                    && preparation.with_term(&snap, g, |term| match term {
                        Some(term) => preparation.allows(&bound.read, Some(term)),
                        None => Ok(false),
                    })?
                {
                    ids.insert(g.0, ())?;
                }
                Ok(())
            })?;
            let (ids, ids_held) = ids.into_parts();
            held.merge(ids_held);
            Some(ids)
        };
        let view = View {
            graphs,
            key: shared,
            prepared,
            held,
        };
        Ok((
            snap,
            Readable {
                view: Some(Arc::new(view)),
                points: None,
            },
        ))
    }

    /// Whether quads of graph `g` count.
    pub fn reads(&self, g: u64) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.graphs.as_ref())
            .is_none_or(|ids| ids.contains_key(&g))
    }

    /// Whether a view chose what is read.
    pub fn restricted(&self) -> bool {
        self.view.is_some()
    }

    /// The bytes held for the view: its policy, its mask, its graph set, its key and the
    /// preparation that its credit keeps.
    fn held_bytes(&self) -> u64 {
        self.view.as_ref().map_or(0, |view| {
            CONTEXT_BYTES + view.prepared.held_bytes() + view.held.bytes()
        })
    }

    /// Keep `points`, the credit of the projection's own bytes, as long as the projection.
    pub(crate) fn retain(&mut self, points: Reservation) {
        self.points = Some(Arc::new(points));
    }
}

/// The key of what `access` reads at `head`, with the credit of its text. Two callers share
/// a projection of a commit only when their keys are equal. The guards of `access` are
/// decided and the evidence configuration is pinned as they are for a projection, so the
/// key equals [`Projection::view`] of one computed from the same state.
pub fn view_key(
    access: &GraphAccess,
    head: &Arc<Snapshot>,
    preparation: &Preparation,
) -> Result<(String, Reservation)> {
    bound_read_identity(access, &head.pin_live_evidence(), preparation)
}

/// The refusal of a view that reads no vector of index `name`. It is the same whether the
/// index is missing, is being built or holds only vectors the view hides.
pub(crate) fn unreadable(name: &str) -> Error {
    Error::NotFound(format!(
        "no vector index {name} with vectors that your access reads"
    ))
}

/// Called with the bytes a computation will hold before it allocates them: an error
/// refuses the computation.
pub type Admit<'a> = &'a (dyn Fn(u64) -> Result<()> + Sync);

/// The bottom-layer neighbours of a graph node, written to the vector given.
pub type Links<'a> = &'a (dyn Fn(u32, &mut Vec<u32>) + Sync);

/// The neighbour graph of an index for the neighbour layout: its frozen nodes, each the
/// first base row of a (subject, vector) pair, and the live nodes inserted since the
/// build, each known by its (subject, object) pair.
pub struct Neighbours<'a> {
    /// the bottom-layer links of any node, frozen or live, as searches read them
    pub links: Links<'a>,
    /// the first base row of each frozen node; nodes past its end are live
    pub node_rows: &'a [u32],
    /// the live nodes the snapshot holds a row of, with their (subject, object) pairs
    pub live: &'a [(u32, (u64, u64))],
}

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// How a projection places the vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectionMethod {
    /// the two leading principal components
    Pca,
    /// a force layout of the index's neighbour graph, seeded by the PCA
    Neighbours,
}

impl ProjectionMethod {
    pub fn name(self) -> &'static str {
        match self {
            ProjectionMethod::Pca => "pca",
            ProjectionMethod::Neighbours => "neighbours",
        }
    }

    pub fn parse(s: &str) -> Option<ProjectionMethod> {
        match s {
            "pca" => Some(ProjectionMethod::Pca),
            "neighbours" | "neighbors" => Some(ProjectionMethod::Neighbours),
            _ => None,
        }
    }
}

/// What a projection computes.
#[derive(Clone, Debug)]
pub struct ProjectionConfig {
    pub method: ProjectionMethod,
    /// vectors the PCA learns from, at most [`MAX_SAMPLE`]
    pub sample: usize,
    /// the seed of the sample, the first directions and the layout
    pub seed: u64,
    /// steps of the neighbour layout
    pub iterations: usize,
}

impl Default for ProjectionConfig {
    fn default() -> Self {
        ProjectionConfig {
            method: ProjectionMethod::Pca,
            sample: MAX_SAMPLE,
            seed: 0x5eed,
            iterations: 100,
        }
    }
}

/// A two-dimensional projection of an index's entities.
#[derive(Clone)]
pub struct Projection {
    pub index: String,
    pub method: ProjectionMethod,
    /// the index's predicate and metric when it was projected: an index replaced under
    /// the same name has others
    pub predicate: String,
    pub metric: Metric,
    /// the snapshot the projection read, whose dictionary names its subjects
    pub snapshot: Snapshot,
    /// vectors (rows) projected
    pub vectors: u64,
    /// the dimension of the vectors
    pub dimension: usize,
    /// the subject of each point, sorted
    pub subjects: Vec<u64>,
    pub xy: Vec<[f32; 2]>,
    /// the index into `class_ids` of each point's class, or [`NO_CLASS`]
    pub classes: Vec<u32>,
    /// the classes, by index
    pub class_ids: Vec<u64>,
    /// points per class, by index
    pub class_counts: Vec<u64>,
    /// the sampling priority of each point: lower is shown first
    pub priority: Vec<u32>,
    /// `[min x, min y, max x, max y]`
    pub bounds: [f32; 4],
    /// the share of the sample's variance on each component (PCA)
    pub explained: [f64; 2],
    pub built_ms: f64,
    /// what the projection read, which later reads of `snapshot` keep to as well. It holds
    /// the credit of a view's storage, so it is declared, and dropped, last.
    pub readable: Readable,
}

impl Projection {
    pub fn len(&self) -> usize {
        self.subjects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subjects.is_empty()
    }

    pub fn commit(&self) -> u64 {
        self.snapshot.commit
    }

    pub fn generation(&self) -> &str {
        &self.snapshot.generation.name
    }

    /// The bytes it keeps, besides the snapshot it shares with the store.
    pub fn bytes(&self) -> u64 {
        self.len() as u64 * BYTES_PER_POINT + self.class_ids.len() as u64 * 16
    }

    /// The bytes keeping it holds: its own, and those of the view it was computed for,
    /// which are the mask with its hidden quads, the bound policy, the readable graphs and
    /// the key. A server accounts for these and shows a caller [`bytes`](Self::bytes),
    /// since the difference tells how much the view hides.
    pub fn held_bytes(&self) -> u64 {
        self.bytes() + self.readable.held_bytes()
    }

    /// The key of the view it was computed for (see [`view_key`]), or `None` when it
    /// covers the whole dataset.
    /// A cache that keys by it shares the text, whose bytes
    /// [`held_bytes`](Self::held_bytes) counts.
    pub fn view(&self) -> Option<&Arc<str>> {
        self.readable.view.as_ref().map(|view| &view.key)
    }

    /// The point of `subject`, if it has one.
    pub fn point_of(&self, subject: u64) -> Option<usize> {
        self.subjects.binary_search(&subject).ok()
    }

    /// The points inside `bbox` (`[min x, min y, max x, max y]`, all of them when `None`),
    /// and how many there are: at most `max`, those of lowest priority, in point order.
    pub fn points_in(&self, bbox: Option<[f32; 4]>, max: usize) -> (Vec<usize>, usize) {
        let inside = |p: &[f32; 2]| match bbox {
            None => true,
            Some([x0, y0, x1, y1]) => p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1,
        };
        let mut all: Vec<usize> = (0..self.len()).filter(|&i| inside(&self.xy[i])).collect();
        let total = all.len();
        if all.len() > max {
            if max == 0 {
                return (Vec::new(), total);
            }
            all.select_nth_unstable_by_key(max - 1, |&i| (self.priority[i], i));
            all.truncate(max);
            all.sort_unstable();
        }
        (all, total)
    }

    /// The counts of points in a `GRID` by `GRID` grid over `bbox` (the bounds when
    /// `None`), row by row from the minimum y.
    pub fn density(&self, bbox: Option<[f32; 4]>) -> Vec<u32> {
        let [x0, y0, x1, y1] = bbox.unwrap_or(self.bounds);
        let (w, h) = (
            (x1 - x0).max(f32::MIN_POSITIVE),
            (y1 - y0).max(f32::MIN_POSITIVE),
        );
        let mut grid = vec![0u32; GRID * GRID];
        for p in &self.xy {
            if p[0] < x0 || p[0] > x1 || p[1] < y0 || p[1] > y1 {
                continue;
            }
            let cx = (((p[0] - x0) / w) * GRID as f32) as usize;
            let cy = (((p[1] - y0) / h) * GRID as f32) as usize;
            grid[cy.min(GRID - 1) * GRID + cx.min(GRID - 1)] += 1;
        }
        grid
    }
}

/// One vector of the index to project: its subject and its values.
struct Row<'a> {
    s: u64,
    v: std::borrow::Cow<'a, [f32]>,
}

/// How many rows a loop passes between two calls of `check`.
const CHECK_ROWS: usize = 1 << 14;

/// Call `check` at every [`CHECK_ROWS`]th row.
fn tick(row: usize, check: &(dyn Fn() -> Result<()> + Sync)) -> Result<()> {
    if row.is_multiple_of(CHECK_ROWS) {
        check()?;
    }
    Ok(())
}

/// The keys of `pred` in the snapshot's PSO delta.
pub(crate) fn keys_of(pred: u64) -> std::ops::RangeInclusive<[u64; 4]> {
    [pred, 0, 0, 0]..=[pred, u64::MAX, u64::MAX, u64::MAX]
}

/// The rows a projection reads, counted before it allocates anything for them.
pub(crate) struct Rows {
    /// the base rows
    pub base: usize,
    /// the vectors inserted since the index was built
    pub inserted: usize,
    /// the deletions held aside while the base rows are read
    pub deleted: usize,
}

impl Rows {
    /// Count the rows of `pred` that `readable` reads. The base rows of a view are the ones
    /// it reads, so that its charge depends on no other. Without a view they are all of
    /// `seg`'s.
    pub fn count(
        snap: &Snapshot,
        readable: &Readable,
        pred: u64,
        seg: &Segment,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Rows> {
        check()?;
        let pi = Perm::Pso.index();
        let mut inserted = 0;
        for (i, k) in snap.delta.ins[pi].range(keys_of(pred)).enumerate() {
            tick(i, check)?;
            inserted += readable.reads(k[3]) as usize;
        }
        let mut deleted = 0;
        for (i, k) in snap.delta.del[pi].range(keys_of(pred)).enumerate() {
            tick(i, check)?;
            deleted += readable.reads(k[3]) as usize;
        }
        let mut base = seg.rows();
        if readable.restricted() {
            base = 0;
            for (i, [s, o, g]) in seg.ids.iter().enumerate() {
                tick(i, check)?;
                if readable.reads(*g) && !snap.delta.del[pi].contains(&[pred, *s, *o, *g]) {
                    base += 1;
                }
            }
        }
        Ok(Rows {
            base,
            inserted,
            deleted,
        })
    }
}

/// The vector that the inserted quad `k` adds to a projection: a literal in a graph the view
/// reads whose value is a vector of the index's dimension. The object of any other quad of
/// the predicate is no vector of the index, though [`Rows::count`] counts it as room.
fn inserted_vector(
    snap: &Snapshot,
    readable: &Readable,
    k: &[u64; 4],
    dim: usize,
) -> Option<Vec<f32>> {
    if !readable.reads(k[3]) {
        return None;
    }
    from_key(&snap.key(Id(k[2]))?).filter(|v| v.len() == dim)
}

/// Whether [`project_readable`] finds a vector of `pred` to project for a view. It stops at
/// the first one.
pub(crate) fn any_row(
    snap: &Snapshot,
    readable: &Readable,
    pred: u64,
    seg: &Segment,
    check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<bool> {
    if seg.dim == 0 {
        return Ok(false);
    }
    let pi = Perm::Pso.index();
    for (i, k) in snap.delta.ins[pi].range(keys_of(pred)).enumerate() {
        tick(i, check)?;
        if inserted_vector(snap, readable, k, seg.dim).is_some() {
            return Ok(true);
        }
    }
    for (i, [s, o, g]) in seg.ids.iter().enumerate() {
        tick(i, check)?;
        if readable.reads(*g) && !snap.delta.del[pi].contains(&[pred, *s, *o, *g]) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An upper bound of the bytes of a set of `n` deletions allocated at once: keys of 24
/// bytes and a control byte each, in a table at most seven eighths full whose size is a
/// power of two.
pub(crate) fn deletion_bytes(n: usize) -> u64 {
    if n == 0 {
        return 0;
    }
    (n as u64)
        .saturating_mul(2)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX)
        .max(8)
        .saturating_mul(24 + 1)
        .saturating_add(64)
}

/// Compute the projection of `seg` (the base rows of index `name` over predicate `pred`)
/// and the vectors that `snap` inserted, minus those it deleted. `neighbours` is the
/// index's graph, for the neighbour layout. A live node counts only when `snap`'s delta
/// holds its pair, as a search would see it. `check` is called now and then, and its error
/// stops the work; `progress` hears the share done.
#[allow(clippy::too_many_arguments)]
pub fn project(
    snap: &Snapshot,
    name: &str,
    pred: u64,
    seg: &Segment,
    metric: Metric,
    cfg: &ProjectionConfig,
    neighbours: Option<&Neighbours<'_>>,
    check: &(dyn Fn() -> Result<()> + Sync),
    progress: &(dyn Fn(f64) + Sync),
) -> Result<Projection> {
    let readable = Readable::default();
    let counted = Rows::count(snap, &readable, pred, seg, check)?;
    project_readable(
        snap, &readable, counted, name, pred, seg, metric, cfg, neighbours, check, progress,
    )
}

/// [`project`] of the rows that `readable` reads, which `counted` counted. Rows outside
/// its graphs count nowhere.
#[allow(clippy::too_many_arguments)]
pub(crate) fn project_readable(
    snap: &Snapshot,
    readable: &Readable,
    counted: Rows,
    name: &str,
    pred: u64,
    seg: &Segment,
    metric: Metric,
    cfg: &ProjectionConfig,
    neighbours: Option<&Neighbours<'_>>,
    check: &(dyn Fn() -> Result<()> + Sync),
    progress: &(dyn Fn(f64) + Sync),
) -> Result<Projection> {
    let started = std::time::Instant::now();
    if cfg.sample == 0 || cfg.sample > MAX_SAMPLE {
        return Err(Error::invalid(format!(
            "sample must be from 1 to {MAX_SAMPLE}"
        )));
    }
    let dim = seg.dim;
    let pi = Perm::Pso.index();
    // the whole table at once, so that growing it never holds two
    let mut deleted: rustc_hash::FxHashSet<[u64; 3]> =
        rustc_hash::FxHashSet::with_capacity_and_hasher(counted.deleted, Default::default());
    for (i, k) in snap.delta.del[pi].range(keys_of(pred)).enumerate() {
        tick(i, check)?;
        if readable.reads(k[3]) {
            deleted.insert([k[1], k[2], k[3]]);
        }
    }
    // the base rows that are still there, and the inserted ones of the index's dimension
    let kept = |i: usize| readable.reads(seg.ids[i][2]) && !deleted.contains(&seg.ids[i]);
    let mut rows: Vec<Row<'_>> = Vec::with_capacity(counted.base + counted.inserted);
    for i in 0..seg.rows() {
        tick(i, check)?;
        if kept(i) {
            rows.push(Row {
                s: seg.ids[i][0],
                v: std::borrow::Cow::Borrowed(seg.row(i)),
            });
        }
    }
    let mut based: Vec<usize> = Vec::new();
    if neighbours.is_some() {
        // the row index of each base row kept, for the graph's nodes
        based = vec![usize::MAX; seg.rows()];
        let mut k = 0;
        for (i, b) in based.iter_mut().enumerate() {
            tick(i, check)?;
            if kept(i) {
                *b = k;
                k += 1;
            }
        }
    }
    // the row of each inserted pair, for the graph's live nodes
    let mut inserted: rustc_hash::FxHashMap<(u64, u64), usize> = Default::default();
    for (i, k) in snap.delta.ins[pi].range(keys_of(pred)).enumerate() {
        tick(i, check)?;
        if let Some(v) = inserted_vector(snap, readable, k, dim) {
            if neighbours.is_some() {
                inserted.insert((k[1], k[2]), rows.len());
            }
            rows.push(Row {
                s: k[1],
                v: std::borrow::Cow::Owned(v),
            });
        }
    }
    if readable.restricted() && (dim == 0 || rows.is_empty()) {
        return Err(unreadable(name));
    }
    if dim == 0 || rows.is_empty() {
        return Err(Error::invalid(format!(
            "vector index {name} has no vectors to project"
        )));
    }
    let unit = metric == Metric::Cosine;
    let value = |r: &Row<'_>, out: &mut [f64]| {
        let n = if unit {
            let n =
                r.v.iter()
                    .map(|x| (*x as f64) * (*x as f64))
                    .sum::<f64>()
                    .sqrt();
            if n > 0.0 { n } else { 1.0 }
        } else {
            1.0
        };
        for (o, x) in out.iter_mut().zip(r.v.iter()) {
            *o = *x as f64 / n;
        }
    };
    check()?;
    // the sample: evenly spaced rows
    let n = rows.len();
    let m = cfg.sample.min(n);
    let mut sample = vec![0f64; m * dim];
    sample
        .par_chunks_mut(dim)
        .enumerate()
        .for_each(|(j, out)| value(&rows[(j as u128 * n as u128 / m as u128) as usize], out));
    let mut mean = vec![0f64; dim];
    for row in sample.chunks(dim) {
        for (a, x) in mean.iter_mut().zip(row) {
            *a += x;
        }
    }
    mean.iter_mut().for_each(|a| *a /= m as f64);
    sample.par_chunks_mut(dim).for_each(|row| {
        for (x, a) in row.iter_mut().zip(&mean) {
            *x -= a;
        }
    });
    let (components, explained) = principal(&sample, dim, cfg.seed, check)?;
    drop(sample);
    progress(0.3);
    check()?;
    // every row on the two components, then the mean per subject
    let proj: Vec<[f64; 2]> = rows
        .par_iter()
        .map(|r| {
            let mut buf = vec![0f64; dim];
            value(r, &mut buf);
            let mut p = [0f64; 2];
            for (k, c) in components.iter().enumerate() {
                p[k] = buf
                    .iter()
                    .zip(&mean)
                    .zip(c)
                    .map(|((x, a), w)| (x - a) * w)
                    .sum();
            }
            p
        })
        .collect();
    check()?;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| rows[i].s);
    check()?;
    let mut subjects: Vec<u64> = Vec::new();
    let mut sums: Vec<[f64; 3]> = Vec::new();
    let mut point_of_row = vec![0u32; n];
    for &i in &order {
        let s = rows[i].s;
        if subjects.last() != Some(&s) {
            subjects.push(s);
            sums.push([0.0; 3]);
        }
        let last = sums.last_mut().expect("pushed");
        last[0] += proj[i][0];
        last[1] += proj[i][1];
        last[2] += 1.0;
        point_of_row[i] = (subjects.len() - 1) as u32;
    }
    let mut xy: Vec<[f32; 2]> = sums
        .iter()
        .map(|s| [(s[0] / s[2]) as f32, (s[1] / s[2]) as f32])
        .collect();
    progress(0.4);
    if cfg.method == ProjectionMethod::Neighbours {
        let g = neighbours.ok_or_else(|| {
            Error::invalid(format!(
                "vector index {name} has no neighbour graph ready: the neighbour layout needs its HNSW graph"
            ))
        })?;
        let edges = layout_edges(g, &based, &inserted, &point_of_row);
        layout(&mut xy, &edges, cfg, check, progress)?;
    }
    progress(0.9);
    let classes_of = classes(snap, readable, &subjects, check)?;
    let (classes, mut class_ids, mut class_counts) = classes_of;
    // a kept projection is accounted by its lengths
    subjects.shrink_to_fit();
    class_ids.shrink_to_fit();
    class_counts.shrink_to_fit();
    let priority: Vec<u32> = subjects
        .iter()
        .map(|&s| (mix(s ^ cfg.seed) >> 32) as u32)
        .collect();
    let bounds = bounds_of(&xy);
    Ok(Projection {
        index: name.to_string(),
        method: cfg.method,
        predicate: snap
            .term(Id(pred))
            .map(|t| match t {
                oxrdf::Term::NamedNode(n) => n.into_string(),
                t => t.to_string(),
            })
            .unwrap_or_default(),
        metric,
        snapshot: snap.clone(),
        vectors: n as u64,
        dimension: dim,
        subjects,
        xy,
        classes,
        class_ids,
        class_counts,
        priority,
        bounds,
        explained,
        built_ms: started.elapsed().as_secs_f64() * 1e3,
        readable: readable.clone(),
    })
}

/// The entity edges of the graph's bottom layer, sorted and without repeats. A frozen
/// node stands for its first base row when `based` kept it, and a live node for the row of
/// its pair in `inserted`, so nodes outside the snapshot drop out with their links.
fn layout_edges(
    g: &Neighbours<'_>,
    based: &[usize],
    inserted: &rustc_hash::FxHashMap<(u64, u64), usize>,
    point_of_row: &[u32],
) -> Vec<(u32, u32)> {
    let frozen = g.node_rows.len();
    let live: rustc_hash::FxHashMap<u32, (u64, u64)> = g.live.iter().copied().collect();
    let row_of = |x: u32| -> Option<usize> {
        if (x as usize) < frozen {
            based
                .get(g.node_rows[x as usize] as usize)
                .copied()
                .filter(|&k| k != usize::MAX)
        } else {
            live.get(&x).and_then(|key| inserted.get(key).copied())
        }
    };
    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut out = Vec::new();
    let nodes = (0..frozen as u32).chain(g.live.iter().map(|(x, _)| *x));
    for x in nodes {
        let Some(a) = row_of(x) else {
            continue;
        };
        out.clear();
        (g.links)(x, &mut out);
        for &y in &out {
            let Some(b) = row_of(y) else {
                continue;
            };
            let (pa, pb) = (point_of_row[a], point_of_row[b]);
            if pa != pb {
                edges.push((pa.min(pb), pa.max(pb)));
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

pub(super) fn bounds_of(xy: &[[f32; 2]]) -> [f32; 4] {
    if xy.is_empty() {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in xy {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    b
}

/// splitmix64
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The two leading principal directions of the centred `sample` (rows of `dim`), and the
/// share of the variance on each.
pub fn principal(
    sample: &[f64],
    dim: usize,
    seed: u64,
    check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<([Vec<f64>; 2], [f64; 2])> {
    let m = sample.len() / dim.max(1);
    let k = BLOCK.min(dim);
    let total: f64 = sample.iter().map(|x| x * x).sum::<f64>() / m.max(1) as f64;
    // the first directions: a seeded pseudo-random block
    let mut q: Vec<Vec<f64>> = (0..k)
        .map(|j| {
            (0..dim)
                .map(|d| {
                    let z = mix(seed ^ ((j as u64) << 32) ^ d as u64);
                    (z >> 11) as f64 / (1u64 << 53) as f64 - 0.5
                })
                .collect()
        })
        .collect();
    orthonormalize(&mut q);
    // Z = Xᵀ X Q, a pass over the sample per round, in one part per thread so that at
    // most that many accumulators are alive at once
    let parts = rayon::current_num_threads().clamp(1, m.max(1));
    let per = m.div_ceil(parts).max(1);
    let times = |q: &[Vec<f64>]| -> Vec<Vec<f64>> {
        let sums: Vec<Vec<Vec<f64>>> = sample
            .par_chunks(per * dim.max(1))
            .map(|part| {
                let mut acc = vec![vec![0f64; dim]; q.len()];
                for row in part.chunks(dim.max(1)) {
                    for (a, c) in acc.iter_mut().zip(q) {
                        let y: f64 = row.iter().zip(c).map(|(x, w)| x * w).sum();
                        for (t, x) in a.iter_mut().zip(row) {
                            *t += y * x;
                        }
                    }
                }
                acc
            })
            .collect();
        let mut it = sums.into_iter();
        let mut total = it.next().unwrap_or_else(|| vec![vec![0f64; dim]; q.len()]);
        for b in it {
            for (x, y) in total.iter_mut().zip(b) {
                for (s, t) in x.iter_mut().zip(y) {
                    *s += t;
                }
            }
        }
        total
    };
    for _ in 0..ROUNDS {
        check()?;
        q = times(&q);
        orthonormalize(&mut q);
    }
    // B = Qᵀ (Xᵀ X / m) Q, then its eigenvectors
    let z = times(&q);
    let mut b = vec![vec![0f64; k]; k];
    for i in 0..k {
        for j in 0..k {
            b[i][j] = q[i].iter().zip(&z[j]).map(|(x, y)| x * y).sum::<f64>() / m.max(1) as f64;
        }
    }
    let (values, vectors) = jacobi(b);
    let mut idx: Vec<usize> = (0..k).collect();
    idx.sort_by(|&a, &c| values[c].total_cmp(&values[a]));
    let mut comps: [Vec<f64>; 2] = [vec![0f64; dim], vec![0f64; dim]];
    let mut explained = [0f64; 2];
    for (slot, &e) in idx.iter().take(2).enumerate() {
        for (d, x) in comps[slot].iter_mut().enumerate() {
            *x = (0..k).map(|i| vectors[i][e] * q[i][d]).sum();
        }
        // a fixed sign: the largest coordinate is positive
        let big = comps[slot]
            .iter()
            .copied()
            .max_by(|a, c| a.abs().total_cmp(&c.abs()))
            .unwrap_or(0.0);
        if big < 0.0 {
            comps[slot].iter_mut().for_each(|x| *x = -*x);
        }
        explained[slot] = if total > 0.0 {
            values[e].max(0.0) / total
        } else {
            0.0
        };
    }
    Ok((comps, explained))
}

/// Gram-Schmidt, twice for accuracy; a direction that vanishes becomes zero.
fn orthonormalize(q: &mut [Vec<f64>]) {
    for _ in 0..2 {
        for i in 0..q.len() {
            for j in 0..i {
                let (a, b) = q.split_at_mut(i);
                let d: f64 = b[0].iter().zip(&a[j]).map(|(x, y)| x * y).sum();
                for (x, y) in b[0].iter_mut().zip(&a[j]) {
                    *x -= d * y;
                }
            }
            let n = q[i].iter().map(|x| x * x).sum::<f64>().sqrt();
            if n > 1e-300 {
                q[i].iter_mut().for_each(|x| *x /= n);
            } else {
                q[i].iter_mut().for_each(|x| *x = 0.0);
            }
        }
    }
}

/// The eigenvalues and eigenvectors (columns) of the symmetric matrix `a`, by cyclic
/// Jacobi rotations.
#[allow(clippy::needless_range_loop)]
pub fn jacobi(mut a: Vec<Vec<f64>>) -> (Vec<f64>, Vec<Vec<f64>>) {
    let n = a.len();
    let mut v = vec![vec![0f64; n]; n];
    for (i, row) in v.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for _ in 0..100 {
        let off: f64 = (0..n)
            .flat_map(|i| (0..n).filter(move |&j| j != i).map(move |j| (i, j)))
            .map(|(i, j)| a[i][j] * a[i][j])
            .sum();
        if off < 1e-24 {
            break;
        }
        for p in 0..n {
            for r in p + 1..n {
                if a[p][r].abs() < 1e-300 {
                    continue;
                }
                let theta = (a[r][r] - a[p][p]) / (2.0 * a[p][r]);
                let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
                let t = if theta == 0.0 { 1.0 } else { t };
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..n {
                    let (akp, akr) = (a[k][p], a[k][r]);
                    a[k][p] = c * akp - s * akr;
                    a[k][r] = s * akp + c * akr;
                }
                for k in 0..n {
                    let (apk, ark) = (a[p][k], a[r][k]);
                    a[p][k] = c * apk - s * ark;
                    a[r][k] = s * apk + c * ark;
                }
                for row in v.iter_mut() {
                    let (vp, vr) = (row[p], row[r]);
                    row[p] = c * vp - s * vr;
                    row[r] = s * vp + c * vr;
                }
            }
        }
    }
    ((0..n).map(|i| a[i][i]).collect(), v)
}

/// A force layout of `edges` from the positions `xy`: each step moves an entity toward
/// the mean of its neighbours and away from the mass of its grid cell's neighbourhood,
/// with a step size that cools linearly.
fn layout(
    xy: &mut [[f32; 2]],
    edges: &[(u32, u32)],
    cfg: &ProjectionConfig,
    check: &(dyn Fn() -> Result<()> + Sync),
    progress: &(dyn Fn(f64) + Sync),
) -> Result<()> {
    let n = xy.len();
    if n < 2 {
        return Ok(());
    }
    // the positions in a unit square, kept there
    let b = bounds_of(xy);
    let span = (b[2] - b[0]).max(b[3] - b[1]).max(f32::MIN_POSITIVE);
    let mut pos: Vec<[f32; 2]> = xy
        .iter()
        .map(|p| [(p[0] - b[0]) / span, (p[1] - b[1]) / span])
        .collect();
    // adjacency in compressed rows
    let mut deg = vec![0u32; n + 1];
    for &(a, c) in edges {
        deg[a as usize + 1] += 1;
        deg[c as usize + 1] += 1;
    }
    for i in 0..n {
        deg[i + 1] += deg[i];
    }
    let mut adj = vec![0u32; deg[n] as usize];
    let mut fill = deg.clone();
    for &(a, c) in edges {
        adj[fill[a as usize] as usize] = c;
        fill[a as usize] += 1;
        adj[fill[c as usize] as usize] = a;
        fill[c as usize] += 1;
    }
    let g = ((n as f64).sqrt() / 2.0).clamp(4.0, 512.0) as usize;
    let iterations = cfg.iterations.clamp(1, 1000);
    for it in 0..iterations {
        check()?;
        let cool = 1.0 - it as f32 / iterations as f32;
        // the mass and centre of each cell
        let mut mass = vec![0f32; g * g];
        let mut centre = vec![[0f32; 2]; g * g];
        let cell = |p: &[f32; 2]| {
            let cx = ((p[0].clamp(0.0, 1.0)) * g as f32) as usize;
            let cy = ((p[1].clamp(0.0, 1.0)) * g as f32) as usize;
            (cx.min(g - 1), cy.min(g - 1))
        };
        for p in &pos {
            let (cx, cy) = cell(p);
            mass[cy * g + cx] += 1.0;
            centre[cy * g + cx][0] += p[0];
            centre[cy * g + cx][1] += p[1];
        }
        for (c, m) in centre.iter_mut().zip(&mass) {
            if *m > 0.0 {
                c[0] /= m;
                c[1] /= m;
            }
        }
        let crowd = n as f32 / (g * g) as f32;
        let next: Vec<[f32; 2]> = (0..n)
            .into_par_iter()
            .map(|i| {
                let p = pos[i];
                let mut f = [0f32; 2];
                // attraction toward the neighbours' mean
                let (lo, hi) = (deg[i] as usize, deg[i + 1] as usize);
                if hi > lo {
                    let mut m = [0f32; 2];
                    for &j in &adj[lo..hi] {
                        m[0] += pos[j as usize][0];
                        m[1] += pos[j as usize][1];
                    }
                    let k = (hi - lo) as f32;
                    f[0] += (m[0] / k - p[0]) * 0.5;
                    f[1] += (m[1] / k - p[1]) * 0.5;
                }
                // repulsion from the crowded cells around
                let (cx, cy) = cell(&p);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (x, y) = (cx as i64 + dx, cy as i64 + dy);
                        if x < 0 || y < 0 || x >= g as i64 || y >= g as i64 {
                            continue;
                        }
                        let c = y as usize * g + x as usize;
                        if mass[c] <= crowd {
                            continue;
                        }
                        let (ddx, ddy) = (p[0] - centre[c][0], p[1] - centre[c][1]);
                        let d2 = ddx * ddx + ddy * ddy + 1e-6;
                        let push = (mass[c] - crowd) / (n as f32) * 0.05 / d2.sqrt();
                        f[0] += ddx / d2.sqrt() * push;
                        f[1] += ddy / d2.sqrt() * push;
                    }
                }
                let step = 0.1 * cool;
                let len = (f[0] * f[0] + f[1] * f[1]).sqrt();
                let scale = if len > step { step / len } else { 1.0 };
                [
                    (p[0] + f[0] * scale).clamp(0.0, 1.0),
                    (p[1] + f[1] * scale).clamp(0.0, 1.0),
                ]
            })
            .collect();
        pos = next;
        progress(0.4 + 0.5 * (it + 1) as f64 / iterations as f64);
    }
    for (o, p) in xy.iter_mut().zip(pos) {
        *o = p;
    }
    Ok(())
}

/// The class of each subject (its first `rdf:type` in key order), the classes by index
/// and their counts.
fn classes(
    snap: &Snapshot,
    readable: &Readable,
    subjects: &[u64],
    check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Vec<u32>, Vec<u64>, Vec<u64>)> {
    let mut of = vec![NO_CLASS; subjects.len()];
    let mut ids: Vec<u64> = Vec::new();
    let mut counts: Vec<u64> = Vec::new();
    let mut index: FxHashMap<u64, u32> = FxHashMap::default();
    let Some(ty) = snap.lookup_iri(RDF_TYPE) else {
        return Ok((of, ids, counts));
    };
    let mut seen = 0u64;
    let mut visit = |k: &[u64; 4]| {
        let (s, o) = (k[1], k[2]);
        if readable.reads(k[3])
            && let Ok(i) = subjects.binary_search(&s)
            && of[i] == NO_CLASS
        {
            let c = *index.entry(o).or_insert_with(|| {
                ids.push(o);
                counts.push(0);
                (ids.len() - 1) as u32
            });
            of[i] = c;
            counts[c as usize] += 1;
        }
    };
    snap.scan(Perm::Pso, &[ty.0], |c| {
        match c {
            Chunk::Block(b, lo, hi) => (lo..hi).for_each(|i| visit(&b.key(i))),
            Chunk::Row(k) => visit(&k),
        }
        seen += 1;
        if seen.is_multiple_of(64) {
            check()?;
        }
        Ok(true)
    })?;
    Ok((of, ids, counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Result<()> {
        Ok(())
    }

    const TRIG: &str = r#"
        <urn:ga> { <urn:a> a <urn:C> ; <urn:emb> "[1, 0, 0]"^^<urn:x-sparkles:vector> .
                   <urn:b> a <urn:C> ; <urn:emb> "[0, 2, 0]"^^<urn:x-sparkles:vector> . }
        <urn:gb> { <urn:c> <urn:emb> "[0, 1, 4]"^^<urn:x-sparkles:vector> . }
    "#;

    /// A store with the index `v` over the vectors of [`TRIG`] and of `extra`, all of them
    /// in the delta.
    fn store(extra: &str) -> crate::store::Store {
        let store = crate::store::Store::in_memory(Default::default());
        let data = format!("{TRIG}{extra}");
        store
            .load(&[crate::io::Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let mut cfg = crate::vector::VectorIndexConfig::new("urn:emb", 3);
        cfg.metric = Metric::Euclidean;
        store.create_vector_index("v", cfg).unwrap();
        assert_eq!(store.wait_vector_index("v").unwrap().state, "ready");
        store
    }

    /// Reads of the graphs that match `pattern`.
    fn reads(pattern: &str) -> GraphAccess {
        GraphAccess::graphs(
            crate::access::Graphs::Only(crate::access::GraphRule {
                patterns: vec![pattern.into()],
                ..Default::default()
            }),
            crate::access::Graphs::none(),
        )
    }

    fn of_view(
        store: &crate::store::Store,
        access: &GraphAccess,
        preparation: &Preparation,
    ) -> Result<Projection> {
        store.vector_projection_for(
            "v",
            &ProjectionConfig::default(),
            access,
            preparation,
            &|_| {},
        )
    }

    /// A view's projection is paid for before it is allocated, its graph set included, a
    /// refusal gives everything back, and a kept projection holds what it retains.
    #[test]
    fn a_small_pool_admits_the_view_of_a_projection() {
        use crate::sparql::pool::QueryPool;
        use crate::task::Control;
        // a graph set of 20,000 ids takes more than 1 MiB, and the three vectors do not
        let mut extra = String::new();
        for i in 0..20_000 {
            extra.push_str(&format!("<urn:g{i}> {{ <urn:x> <urn:p> {i} . }}\n"));
        }
        let store = store(&extra);
        let pool = QueryPool::new(1 << 20);
        let prepare = || {
            Preparation::with_grant(Control::none(), u64::MAX, Arc::new(pool.empty_grant()))
                .unwrap()
        };
        let preparation = prepare();
        let refused = of_view(&store, &reads("urn:g*"), &preparation).err();
        assert!(
            matches!(refused, Some(Error::BudgetExceeded(_))),
            "{refused:?}"
        );
        drop(preparation);
        assert_eq!(pool.granted(), 0);

        // the same pool holds the projection of a view of one graph
        let preparation = prepare();
        let access = reads("urn:ga");
        let projection = of_view(&store, &access, &preparation).unwrap();
        assert_eq!(projection.vectors, 2);
        assert!(projection.held_bytes() > projection.bytes());
        assert_eq!(preparation.used(), projection.held_bytes());
        // the credit outlives the preparation, and every clone shares it
        drop(preparation);
        let clone = projection.clone();
        drop(projection);
        assert!(pool.granted() >= clone.held_bytes());
        drop(clone);
        assert_eq!(pool.granted(), 0);

        // a larger pool holds the large view, whose graph set counts among its bytes
        let preparation = Preparation::new(Control::none(), 1 << 30).unwrap();
        let projection = of_view(&store, &reads("urn:g*"), &preparation).unwrap();
        assert_eq!(projection.vectors, 3);
        assert!(projection.held_bytes() >= 20_000 * 8);
    }

    /// The key of a view equals the one its projection was computed under, and differs
    /// from another view's.
    #[test]
    fn a_projection_carries_the_key_of_its_view() {
        use crate::task::Control;
        let store = store("");
        let preparation = Preparation::new(Control::none(), 1 << 30).unwrap();
        let access = reads("urn:ga");
        let projection = of_view(&store, &access, &preparation).unwrap();
        let head = store.snapshot();
        let (key, _held) = view_key(&access, &head, &preparation).unwrap();
        assert_eq!(projection.view().map(|key| &**key), Some(key.as_str()));
        let (other, _held) = view_key(&reads("urn:gb"), &head, &preparation).unwrap();
        assert_ne!(key, other);
    }

    /// Cancelling stops the preparation of a view, the counting of the rows and every
    /// later step.
    #[test]
    fn a_projection_stops_at_every_check() {
        use crate::task::{Cancel, Control, Progress};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let store = store("");
        let flag = Arc::new(AtomicBool::new(false));
        let raise = flag.clone();
        let control = Control {
            cancel: Cancel::from_flag(flag),
            progress: Progress::new(move |_, stage| {
                if stage == "preparing permission view" {
                    raise.store(true, Ordering::SeqCst);
                }
            }),
            ..Control::none()
        };
        let preparation = Preparation::new(control, 1 << 30).unwrap();
        let stopped = of_view(&store, &reads("urn:ga"), &preparation).err();
        assert!(matches!(stopped, Some(Error::Cancelled)), "{stopped:?}");

        // the counting comes before the admission, so its first check stops it unpaid
        let admitted = AtomicUsize::new(0);
        let run = |allowed: usize| {
            let calls = AtomicUsize::new(0);
            store.vector_projection(
                "v",
                &ProjectionConfig::default(),
                &|_| {
                    admitted.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                &|| {
                    if calls.fetch_add(1, Ordering::SeqCst) < allowed {
                        Ok(())
                    } else {
                        Err(Error::Cancelled)
                    }
                },
                &|_| {},
            )
        };
        assert!(matches!(run(0).err(), Some(Error::Cancelled)));
        assert_eq!(admitted.load(Ordering::SeqCst), 0);
        let mut allowed = 1;
        while let Err(e) = run(allowed) {
            assert!(matches!(e, Error::Cancelled), "{e:?}");
            allowed += 1;
        }
        // the counting, the rows, the sample, the iteration and the classes each check
        assert!(allowed > ROUNDS + 4, "{allowed}");
    }

    /// The layout's edges join live nodes to the rows of their pairs in the snapshot, and
    /// leave out nodes whose rows the snapshot lacks: a deleted base row, or a live node
    /// inserted after the snapshot.
    #[test]
    fn layout_edges_include_live_nodes_of_the_snapshot() {
        // frozen nodes 0 and 1 are base rows 0 and 1, and base row 1 was deleted; live
        // nodes 2 and 3 are pairs (7, 70) and (8, 80), and only (7, 70) is in the snapshot
        let links: [&[u32]; 4] = [&[1, 2], &[0, 3], &[0, 3], &[1, 2]];
        let f = |x: u32, out: &mut Vec<u32>| out.extend_from_slice(links[x as usize]);
        let g = Neighbours {
            links: &f,
            node_rows: &[0, 1],
            live: &[(2, (7, 70)), (3, (8, 80))],
        };
        let based = vec![0, usize::MAX];
        let mut inserted = rustc_hash::FxHashMap::default();
        inserted.insert((7, 70), 1);
        // rows 0 and 1 are points 0 and 1
        let edges = layout_edges(&g, &based, &inserted, &[0, 1]);
        assert_eq!(edges, vec![(0, 1)]);
    }

    #[test]
    fn subspace_iteration_matches_the_exact_eigenvectors() {
        // 2,000 points in 6 dimensions with known variances along mixed axes
        let dim = 6;
        let mut sample = Vec::new();
        for i in 0..2000u64 {
            let r = |k: u64| (mix(i * 31 + k) >> 11) as f64 / (1u64 << 53) as f64 - 0.5;
            let (a, b, c) = (r(1) * 10.0, r(2) * 4.0, r(3) * 0.5);
            let v = [a + b, a - b, c, b * 0.5, a * 0.2 + c, c - b * 0.1];
            sample.extend_from_slice(&v);
        }
        let m = 2000.0;
        let mut mean = vec![0f64; dim];
        for row in sample.chunks(dim) {
            for (a, x) in mean.iter_mut().zip(row) {
                *a += x / m;
            }
        }
        for row in sample.chunks_mut(dim) {
            for (x, a) in row.iter_mut().zip(&mean) {
                *x -= a;
            }
        }
        let (comps, explained) = principal(&sample, dim, 7, &none).unwrap();
        // the reference: the exact covariance's eigenvectors
        let mut cov = vec![vec![0f64; dim]; dim];
        for row in sample.chunks(dim) {
            for i in 0..dim {
                for j in 0..dim {
                    cov[i][j] += row[i] * row[j] / m;
                }
            }
        }
        let total: f64 = (0..dim).map(|i| cov[i][i]).sum();
        let (values, vectors) = jacobi(cov);
        let mut idx: Vec<usize> = (0..dim).collect();
        idx.sort_by(|&a, &b| values[b].total_cmp(&values[a]));
        for (slot, &e) in idx.iter().take(2).enumerate() {
            let dot: f64 = (0..dim).map(|d| vectors[d][e] * comps[slot][d]).sum();
            assert!(
                dot.abs() > 0.9999,
                "component {slot}: |cos| = {}",
                dot.abs()
            );
            assert!((explained[slot] - values[e] / total).abs() < 1e-6);
        }
    }

    #[test]
    fn jacobi_diagonalizes_a_small_matrix() {
        let (values, v) = jacobi(vec![vec![2.0, 1.0], vec![1.0, 2.0]]);
        let mut sorted = values.clone();
        sorted.sort_by(f64::total_cmp);
        assert!((sorted[0] - 1.0).abs() < 1e-12 && (sorted[1] - 3.0).abs() < 1e-12);
        let dot = v[0][0] * v[0][1] + v[1][0] * v[1][1];
        assert!(dot.abs() < 1e-12);
    }
}
