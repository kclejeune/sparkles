//! Top-k search over a snapshot: the base rows of a segment (scanned exactly, through
//! the HNSW graph of a configured index, or only those of candidate subjects), minus the
//! snapshot's deleted quads, plus its inserted ones scored exactly.
//!
//! Every path scores with the same kernel ([`super::score`]), so a row's score does not
//! depend on the path. The graph only chooses which base rows are scored: with it, the
//! result is the best rows among the graph's candidates and the inserted rows.

use super::config::SearchMode;
use super::hnsw::{self, NodeMask};
use super::index::{Built, Segment};
use super::live::{LiveState, View};
use super::quant::Sq8Table;
use super::{Metric, budget, graph_dist, norm, score};
use crate::error::{Error, Result};
use crate::index::Perm;
use crate::store::Snapshot;
use rustc_hash::FxHashSet;
use sparkles_budget::sizes::{table_bytes, table_capacity, table_grown, vec_grown};
use std::collections::BinaryHeap;
use std::sync::Arc;

/// One search hit.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub s: u64,
    pub o: u64,
    pub g: u64,
    pub score: f32,
}

/// Total order: best first, ties by ascending (s, o, g).
fn better(m: Metric, a: &Hit, b: &Hit) -> std::cmp::Ordering {
    let by = if m.higher_is_better() {
        b.score.total_cmp(&a.score)
    } else {
        a.score.total_cmp(&b.score)
    };
    by.then_with(|| (a.s, a.o, a.g).cmp(&(b.s, b.o, b.g)))
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct WorstHigher(Hit);

impl PartialEq for WorstHigher {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for WorstHigher {}
impl PartialOrd for WorstHigher {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for WorstHigher {
    /// Worst hit is greatest so `BinaryHeap::peek()` always holds the eviction threshold.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .0
            .score
            .total_cmp(&self.0.score)
            .then_with(|| (self.0.s, self.0.o, self.0.g).cmp(&(other.0.s, other.0.o, other.0.g)))
    }
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct WorstLower(Hit);

impl PartialEq for WorstLower {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for WorstLower {}
impl PartialOrd for WorstLower {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for WorstLower {
    /// Worst hit is greatest so `BinaryHeap::peek()` always holds the eviction threshold.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .score
            .total_cmp(&other.0.score)
            .then_with(|| (self.0.s, self.0.o, self.0.g).cmp(&(other.0.s, other.0.o, other.0.g)))
    }
}

/// Fixed-capacity top-k max-heap keeping the `k` best [`Hit`]s under [`better`].
enum BoundedTopK {
    Higher {
        k: usize,
        heap: BinaryHeap<WorstHigher>,
    },
    Lower {
        k: usize,
        heap: BinaryHeap<WorstLower>,
    },
}

impl BoundedTopK {
    fn bytes_for(k: usize) -> Option<u64> {
        (k as u64).checked_mul(size_of::<Hit>() as u64)
    }

    fn new(metric: Metric, k: usize) -> Self {
        if metric.higher_is_better() {
            BoundedTopK::Higher {
                k,
                heap: BinaryHeap::new(),
            }
        } else {
            BoundedTopK::Lower {
                k,
                heap: BinaryHeap::new(),
            }
        }
    }

    fn bytes(&self) -> u64 {
        let cap = match self {
            BoundedTopK::Higher { heap, .. } => heap.capacity(),
            BoundedTopK::Lower { heap, .. } => heap.capacity(),
        };
        (cap as u64).saturating_mul(size_of::<Hit>() as u64)
    }

    #[inline]
    fn push(&mut self, hit: Hit) {
        match self {
            BoundedTopK::Higher { k, heap } => {
                if *k == 0 {
                    return;
                }
                let item = WorstHigher(hit);
                if heap.len() < *k {
                    if heap.len() == heap.capacity() {
                        let next =
                            vec_grown(heap.capacity(), heap.len(), 1, size_of::<Hit>()).min(*k);
                        heap.reserve_exact(next - heap.len());
                    }
                    heap.push(item);
                } else if let Some(mut worst) = heap.peek_mut()
                    && item < *worst
                {
                    *worst = item;
                }
            }
            BoundedTopK::Lower { k, heap } => {
                if *k == 0 {
                    return;
                }
                let item = WorstLower(hit);
                if heap.len() < *k {
                    if heap.len() == heap.capacity() {
                        let next =
                            vec_grown(heap.capacity(), heap.len(), 1, size_of::<Hit>()).min(*k);
                        heap.reserve_exact(next - heap.len());
                    }
                    heap.push(item);
                } else if let Some(mut worst) = heap.peek_mut()
                    && item < *worst
                {
                    *worst = item;
                }
            }
        }
    }

    #[inline]
    fn push_charged(&mut self, hit: Hit, admit: &mut dyn FnMut(u64) -> Result<()>) -> Result<()> {
        match self {
            BoundedTopK::Higher { k, heap } => {
                if *k == 0 {
                    return Ok(());
                }
                let item = WorstHigher(hit);
                if heap.len() < *k {
                    if heap.len() == heap.capacity() {
                        let old = heap.capacity();
                        let next = vec_grown(old, heap.len(), 1, size_of::<Hit>()).min(*k);
                        let charge = (old.saturating_add(next) as u64)
                            .saturating_mul(size_of::<Hit>() as u64);
                        admit(charge)?;
                        heap.reserve_exact(next - heap.len());
                    }
                    heap.push(item);
                } else if let Some(mut worst) = heap.peek_mut()
                    && item < *worst
                {
                    *worst = item;
                }
            }
            BoundedTopK::Lower { k, heap } => {
                if *k == 0 {
                    return Ok(());
                }
                let item = WorstLower(hit);
                if heap.len() < *k {
                    if heap.len() == heap.capacity() {
                        let old = heap.capacity();
                        let next = vec_grown(old, heap.len(), 1, size_of::<Hit>()).min(*k);
                        let charge = (old.saturating_add(next) as u64)
                            .saturating_mul(size_of::<Hit>() as u64);
                        admit(charge)?;
                        heap.reserve_exact(next - heap.len());
                    }
                    heap.push(item);
                } else if let Some(mut worst) = heap.peek_mut()
                    && item < *worst
                {
                    *worst = item;
                }
            }
        }
        Ok(())
    }

    fn into_hits(self) -> Vec<Hit> {
        match self {
            BoundedTopK::Higher { heap, .. } => heap.into_vec().into_iter().map(|w| w.0).collect(),
            BoundedTopK::Lower { heap, .. } => heap.into_vec().into_iter().map(|w| w.0).collect(),
        }
    }
}

/// Advance `start` to the first row `i >= start` in `ids` with `ids[i][0] >= target`.
#[inline]
fn gallop_segment_subject(ids: &[[u64; 3]], start: usize, target: u64) -> usize {
    let n = ids.len();
    if start >= n || ids[start][0] >= target {
        return start;
    }
    let mut lo = start;
    let mut step = 1usize;
    while let Some(next) = lo.checked_add(step)
        && next < n
        && ids[next][0] < target
    {
        lo = next;
        step = step.saturating_mul(2);
    }
    let hi = lo.saturating_add(step).min(n);
    lo + 1 + ids[lo + 1..hi].partition_point(|r| r[0] < target)
}

/// Advance `start` to the first node `x >= start` with `seg.ids[node_rows[x]][0] >= target`.
#[inline]
fn gallop_node_subject(seg: &Segment, node_rows: &[u32], start: usize, target: u64) -> usize {
    let n = node_rows.len();
    if start >= n || seg.ids[node_rows[start] as usize][0] >= target {
        return start;
    }
    let mut lo = start;
    let mut step = 1usize;
    while let Some(next) = lo.checked_add(step)
        && next < n
        && seg.ids[node_rows[next] as usize][0] < target
    {
        lo = next;
        step = step.saturating_mul(2);
    }
    let hi = lo.saturating_add(step).min(n);
    lo + 1 + node_rows[lo + 1..hi].partition_point(|&r| seg.ids[r as usize][0] < target)
}

/// Parameters of one search.
pub struct Search<'a> {
    pub pred: u64,
    pub query: &'a [f32],
    pub k: usize,
    pub metric: Metric,
    /// accepts a graph id
    pub graph: &'a (dyn Fn(u64) -> bool + Sync),
    /// merge rows with the same (s, o) from different graphs
    pub dedup: bool,
    /// at most one row (the best) per subject
    pub distinct_subject: bool,
    /// only rows of these subjects (sorted ids): `candidates:join`
    pub subjects: Option<&'a [u64]>,
    pub mode: SearchMode,
}

/// How a search was answered (for EXPLAIN).
#[derive(Clone, Debug, Default)]
pub struct SearchInfo {
    /// `exact`, `hnsw` or `candidates`
    pub method: &'static str,
    /// why the graph was not used, when an index has one
    pub reason: Option<&'static str>,
    /// the configured index that answered
    pub index: Option<String>,
    pub ef: usize,
    /// base rows of the predicate and dimension
    pub rows: u64,
    /// base rows scored
    pub scored: u64,
    /// rows the snapshot inserted since the generation's base, in scope. When the graph's
    /// live layer has caught up with the snapshot, this is every inserted row of the
    /// predicate, not only those in the search's graph scope, because counting in scope
    /// would cost the walk over the rows that the caught-up layer lets the search skip.
    pub inserted: u64,
    /// of those, the rows scored exactly because the graph does not hold them yet (all
    /// of them unless the graph answered)
    pub pending: u64,
    pub deleted: u64,
}

/// Where the base rows come from.
enum Base {
    Implicit(Arc<super::PredicateVectors>),
    Index(Arc<Built>),
}

impl Base {
    fn segment(&self, dim: usize) -> Option<&Segment> {
        match self {
            Base::Implicit(p) => p.by_dim.get(&dim),
            Base::Index(b) => (b.segment.dim == dim).then_some(&*b.segment),
        }
    }
}

/// The `k` best rows of predicate `q.pred` whose vectors have the query's dimension, in
/// `snap` (its base rows minus deleted quads, plus inserted ones), best first.
pub fn search(
    snap: &Snapshot,
    q: &Search<'_>,
    check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<(Vec<Hit>, SearchInfo)> {
    search_with_admit(snap, q, check, &mut |_| Ok(()))
}

/// [`search`] with pre-admission of query-owned scratch (`deleted`, pending `inserted`
/// rows, and candidate buffers) through `admit` before allocation and growth.
pub(crate) fn search_with_admit(
    snap: &Snapshot,
    q: &Search<'_>,
    check: &(dyn Fn() -> Result<()> + Sync),
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<(Vec<Hit>, SearchInfo)> {
    let dim = q.query.len();
    let qnorm = norm(q.query);
    if q.metric == Metric::Cosine && qnorm == 0.0 {
        return Err(Error::invalid(
            "cosine is undefined for a zero query vector",
        ));
    }
    let gv = &snap.generation.vectors;
    let mut info = SearchInfo {
        method: "exact",
        ..Default::default()
    };
    // a configured index fixes the predicate's dimension
    let configured = gv.configured_for(snap, q.pred);
    if let Some((name, c)) = &configured {
        if c.dimension != dim {
            return Err(Error::invalid(format!(
                "dimension mismatch: <{}> is indexed with dimension {} (index {name}); query has {dim}",
                c.predicate, c.dimension
            )));
        }
        info.index = Some(name.clone());
    }
    let base = match configured.as_ref().and_then(|(n, _)| gv.built(n)) {
        Some(b) if b.segment.dim == dim => Base::Index(b),
        _ => Base::Implicit(gv.predicate(snap, q.pred, budget())?),
    };
    // the snapshot's changes to this predicate
    let pi = Perm::Pso.index();
    let lo = [q.pred, 0, 0, 0];
    let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
    let del_count = snap.delta.del[pi].count_between(&lo, &hi);
    let del_est_bytes = table_bytes(table_capacity(del_count), size_of::<[u64; 3]>()) as u64;
    admit(del_est_bytes)?;
    let mut deleted: FxHashSet<[u64; 3]> = FxHashSet::default();
    let mut deleted_in_graph = 0u64;
    if del_count > 0 {
        deleted.reserve(del_count);
        for (i, k) in snap.delta.del[pi].range(lo..=hi).enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            if deleted.insert([k[1], k[2], k[3]]) && (q.graph)(k[3]) {
                deleted_in_graph += 1;
            }
        }
    }
    let del_bytes = table_bytes(deleted.capacity(), size_of::<[u64; 3]>()) as u64;
    admit(del_bytes)?;
    info.deleted = deleted.len() as u64;
    let seg = base.segment(dim);
    let ctx = Ctx {
        snap,
        q,
        qnorm,
        deleted: &deleted,
    };
    // Whether the graph answers, decided before the inserted rows are read: the rows its
    // live layer holds are then found through it and not scored here.
    let mut live_guard = None;
    let mut plan: Option<std::result::Result<AnnPlan, Option<&'static str>>> = None;
    if let (Base::Index(b), Some(seg)) = (&base, seg) {
        match ann_eligible(snap, b, q) {
            Err(reason) => plan = Some(Err(reason)),
            Ok(h) => {
                let guard = b.live.read();
                let planned = plan_ann(
                    &ctx,
                    b,
                    seg,
                    &guard,
                    h,
                    deleted_in_graph,
                    del_bytes,
                    check,
                    admit,
                )?;
                if planned.is_ok() {
                    live_guard = Some(guard);
                }
                plan = Some(planned);
            }
        }
    }
    let mask_bytes = plan
        .as_ref()
        .and_then(|p| p.as_ref().ok())
        .map_or(0, AnnPlan::mask_bytes);
    let mut ins_dims: FxHashSet<usize> = FxHashSet::default();
    let (mut inserted, covered, pending) = inserted_rows_charged(
        snap,
        q,
        qnorm,
        live_guard.as_deref(),
        &mut ins_dims,
        check,
        del_bytes.saturating_add(mask_bytes),
        admit,
    )?;
    info.inserted = pending.saturating_add(covered);
    info.pending = pending;
    if seg.is_none() && pending == 0 && covered == 0 {
        let dims_cap = ins_dims.len().saturating_add(match &base {
            Base::Implicit(p) => p.by_dim.len(),
            Base::Index(_) => 0,
        });
        admit(
            del_bytes
                .saturating_add(dimension_bytes(&ins_dims))
                .saturating_add((dims_cap as u64).saturating_mul(size_of::<usize>() as u64)),
        )?;
        let mut dims: Vec<usize> = match &base {
            Base::Implicit(p) => p.by_dim.keys().copied().chain(ins_dims).collect(),
            Base::Index(_) => ins_dims.into_iter().collect(),
        };
        dims.sort_unstable();
        dims.dedup();
        if !dims.is_empty() && configured.is_none() {
            return Err(Error::invalid(format!(
                "dimension mismatch: the predicate has vectors of dimension {}; query has {dim}",
                dims.iter()
                    .map(|d| d.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        drop(dims);
        drop(deleted);
        admit(0)?;
        return Ok((Vec::new(), info));
    }
    info.rows = seg.map_or(0, |s| s.rows() as u64);
    let overlay_bytes = |inserted: &Vec<Hit>, dims: &FxHashSet<usize>, mask_b: u64| {
        del_bytes
            .saturating_add(mask_b)
            .saturating_add(hit_bytes(inserted))
            .saturating_add(dimension_bytes(dims))
    };
    let mut cand: Vec<Hit> = match seg {
        None => Vec::new(),
        Some(seg) => match (&base, plan) {
            (Base::Index(b), Some(Ok(ann_plan))) => {
                info.method = "hnsw";
                info.ef = ann_plan.ef;
                let mb = ann_plan.mask_bytes();
                let ann_res = {
                    let live = live_guard.as_deref().expect("read with the plan");
                    ctx.ann(
                        b,
                        live,
                        covered,
                        &ann_plan,
                        &mut info,
                        check,
                        &mut |bytes| {
                            admit(overlay_bytes(&inserted, &ins_dims, mb).saturating_add(bytes))
                        },
                    )?
                };
                drop(ann_plan);
                drop(live_guard);
                match ann_res {
                    Some(h) => h,
                    None => {
                        // The graph found too few rows: fall back, scoring every inserted
                        // row and scanning the exact base (or subject candidates).
                        info.reason = Some("the graph found fewer than k rows");
                        drop(inserted);
                        let (ins, _, pend) = inserted_rows_charged(
                            snap,
                            q,
                            qnorm,
                            None,
                            &mut ins_dims,
                            check,
                            del_bytes,
                            admit,
                        )?;
                        inserted = ins;
                        info.pending = pend;
                        if let Some(subjects) = q.subjects {
                            info.method = "candidates";
                            ctx.subjects(seg, subjects, &mut info, check, &mut |bytes| {
                                admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                            })?
                        } else {
                            info.method = "exact";
                            ctx.exact(seg, &mut info, check, &mut |bytes| {
                                admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                            })?
                        }
                    }
                }
            }
            (_, Some(Err(reason))) => {
                drop(live_guard);
                info.reason = reason;
                if let Some(subjects) = q.subjects {
                    info.method = "candidates";
                    ctx.subjects(seg, subjects, &mut info, check, &mut |bytes| {
                        admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                    })?
                } else {
                    ctx.exact(seg, &mut info, check, &mut |bytes| {
                        admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                    })?
                }
            }
            (_, _) => {
                drop(live_guard);
                if let Some(subjects) = q.subjects {
                    info.method = "candidates";
                    ctx.subjects(seg, subjects, &mut info, check, &mut |bytes| {
                        admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                    })?
                } else {
                    ctx.exact(seg, &mut info, check, &mut |bytes| {
                        admit(overlay_bytes(&inserted, &ins_dims, 0).saturating_add(bytes))
                    })?
                }
            }
        },
    };
    let overlay = overlay_bytes(&inserted, &ins_dims, 0);
    let hit_size = size_of::<Hit>();
    let next = vec_grown(cand.capacity(), cand.len(), inserted.len(), hit_size);
    let old = if next > cand.capacity() {
        cand.capacity()
    } else {
        0
    };
    admit(overlay.saturating_add((next.saturating_add(old)) as u64 * hit_size as u64))?;
    cand.extend(inserted);
    drop(deleted);
    drop(ins_dims);
    let mut out = finish(q, cand, admit)?;
    if out.len() < out.capacity() {
        admit((out.capacity().saturating_add(out.len())) as u64 * hit_size as u64)?;
        out.shrink_to_fit();
    }
    admit(hit_bytes(&out))?;
    Ok((out, info))
}

fn hit_bytes(hits: &Vec<Hit>) -> u64 {
    hits.capacity() as u64 * size_of::<Hit>() as u64
}

fn dimension_bytes(dims: &FxHashSet<usize>) -> u64 {
    table_bytes(dims.capacity(), size_of::<usize>()) as u64
}

/// The snapshot's inserted rows of the predicate in scope, scored exactly into a bounded
/// top-k heap, together with the number of rows in scope covered by `live` and the total
/// pending rows scored. When `live` has caught up with a snapshot of the same delta, it
/// holds every row it can score, so the rows are counted without reading them. `ins_dims`
/// collects the dimensions of the rows read.
#[allow(clippy::too_many_arguments)]
fn inserted_rows_charged(
    snap: &Snapshot,
    q: &Search<'_>,
    qnorm: f32,
    live: Option<&LiveState>,
    ins_dims: &mut FxHashSet<usize>,
    check: &(dyn Fn() -> Result<()> + Sync),
    base_bytes: u64,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<(Vec<Hit>, u64, u64)> {
    let gv = &snap.generation.vectors;
    let pi = Perm::Pso.index();
    let lo = [q.pred, 0, 0, 0];
    let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
    let ins_count = snap.delta.ins[pi].count_between(&lo, &hi);
    if ins_count == 0 {
        return Ok((Vec::new(), 0, 0));
    }
    if let Some(l) = live
        && l.is_caught_up(snap, ins_count as u64)
    {
        return Ok((Vec::new(), ins_count as u64, 0));
    }
    let mut top = BoundedTopK::new(q.metric, q.k.min(ins_count));
    let mut covered = 0u64;
    let mut pending = 0u64;
    let mut prev_so: Option<(u64, u64)> = None;
    let mut run_best: Option<Hit> = None;
    for (idx, k) in snap.delta.ins[pi].range(lo..=hi).enumerate() {
        if idx.is_multiple_of(4096) {
            check()?;
        }
        if q.subjects.is_some_and(|s| s.binary_search(&k[1]).is_err()) {
            continue;
        }
        if let Some(l) = live
            && l.node_of(k[1], k[2]).is_some()
        {
            covered += (q.graph)(k[3]) as u64;
            continue;
        }
        let Some(v) = gv.overlay_vector(snap, k[2]) else {
            continue;
        };
        if !ins_dims.contains(&v.len()) {
            let next = table_grown(ins_dims.capacity(), ins_dims.len(), 1);
            if next != ins_dims.capacity() {
                admit(
                    base_bytes
                        .saturating_add(top.bytes())
                        .saturating_add(dimension_bytes(ins_dims))
                        .saturating_add(table_bytes(next, size_of::<usize>()) as u64),
                )?;
            }
            ins_dims.insert(v.len());
        }
        if v.len() != q.query.len() || !(q.graph)(k[3]) {
            continue;
        }
        if let Some(sc) = score(q.metric, q.query, qnorm, &v, norm(&v)) {
            pending += 1;
            if q.dedup {
                if prev_so == Some((k[1], k[2])) {
                    continue;
                }
                prev_so = Some((k[1], k[2]));
            }
            let hit = Hit {
                s: k[1],
                o: k[2],
                g: k[3],
                score: sc,
            };
            if q.distinct_subject {
                match run_best {
                    Some(r) if r.s == hit.s => {
                        if better(q.metric, &hit, &r).is_lt() {
                            run_best = Some(hit);
                        }
                    }
                    Some(r) => {
                        top.push_charged(r, &mut |b| {
                            admit(
                                base_bytes
                                    .saturating_add(dimension_bytes(ins_dims))
                                    .saturating_add(b),
                            )
                        })?;
                        run_best = Some(hit);
                    }
                    None => run_best = Some(hit),
                }
            } else {
                top.push_charged(hit, &mut |b| {
                    admit(
                        base_bytes
                            .saturating_add(dimension_bytes(ins_dims))
                            .saturating_add(b),
                    )
                })?;
            }
        }
    }
    if let Some(r) = run_best {
        top.push_charged(r, &mut |b| {
            admit(
                base_bytes
                    .saturating_add(dimension_bytes(ins_dims))
                    .saturating_add(b),
            )
        })?;
    }
    Ok((top.into_hits(), covered, pending))
}

/// Sort, deduplicate and cut the candidates.
fn finish(
    q: &Search<'_>,
    mut cand: Vec<Hit>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Vec<Hit>> {
    // Equal sort keys have identical Hit fields.
    cand.sort_unstable_by(|a, b| better(q.metric, a, b));
    let seen = cand.len().min(q.k);
    if q.distinct_subject {
        admit(
            hit_bytes(&cand)
                .saturating_add(table_bytes(table_capacity(seen), size_of::<u64>()) as u64),
        )?;
        let mut subjects = FxHashSet::default();
        subjects.reserve(seen);
        cand.retain(|h| subjects.len() < seen && subjects.insert(h.s));
    } else if q.dedup {
        admit(
            hit_bytes(&cand)
                .saturating_add(table_bytes(table_capacity(seen), size_of::<(u64, u64)>()) as u64),
        )?;
        let mut pairs = FxHashSet::default();
        pairs.reserve(seen);
        cand.retain(|h| pairs.len() < seen && pairs.insert((h.s, h.o)));
    }
    cand.truncate(q.k);
    Ok(cand)
}

/// Execution plan for an HNSW search, including optional predicate bitmask.
struct AnnPlan {
    ef: usize,
    mask: Option<NodeMask>,
    mask_bytes: u64,
    /// Upper bound on rows the graph holds in scope (when `mask` is `Some`, includes both
    /// frozen and live nodes; when `mask` is `None`, base rows only before `covered`).
    accepted_rows: u64,
    /// Exact count of distinct accepted subjects in the graph when `mask` is built for
    /// `distinct_subject` queries.
    accepted_subjects: Option<usize>,
}

impl AnnPlan {
    fn mask_bytes(&self) -> u64 {
        self.mask_bytes
    }
}

/// Static HNSW eligibility checks that do not require locking `live` or scanning rows.
fn ann_eligible(
    snap: &Snapshot,
    b: &Built,
    q: &Search<'_>,
) -> std::result::Result<super::config::HnswConfig, Option<&'static str>> {
    let Some(h) = b.config.hnsw else {
        return Err(None);
    };
    if q.mode.exact {
        return Err(Some("exact:true"));
    }
    if snap.historical {
        return Err(Some("a past state is searched exactly"));
    }
    if b.graph.is_none() {
        return Err(Some("the graph is being built"));
    }
    if q.metric != b.config.metric {
        return Err(Some("the query's metric is not the index's"));
    }
    if q.k == 0 {
        return Err(Some("few rows"));
    }
    Ok(h)
}

/// Selectivity-aware HNSW planner: routes medium/high selectivity (`>= 1%` and above
/// `exact_threshold`) through filtered HNSW with a compact `NodeMask`, and routes very
/// low selectivity (`< 1%` or `<= exact_threshold`) to exact parallel candidate scan.
///
/// Subject-filtered queries (`candidates:join`) stay exact by default per F04 unless the
/// caller explicitly opts into HNSW expansion via `mode.ef`.
#[allow(clippy::too_many_arguments)]
fn plan_ann(
    ctx: &Ctx<'_>,
    b: &Built,
    seg: &Segment,
    live: &LiveState,
    h: super::config::HnswConfig,
    deleted_in_graph: u64,
    base_bytes: u64,
    check: &(dyn Fn() -> Result<()> + Sync),
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<std::result::Result<AnnPlan, Option<&'static str>>> {
    let q = ctx.q;
    let g = b.graph.as_ref().expect("checked in ann_eligible");
    let total_nodes = g.nodes.saturating_add(live.nodes());
    let ef = q.mode.ef.unwrap_or(h.ef_search).max(q.k);
    let min_nodes = b.config.exact_threshold.max(q.k);

    if let Some(subjects) = q.subjects {
        if q.mode.ef.is_none() {
            // F04 contract: default `candidates:join` always ranks bound subjects exactly.
            return Ok(Err(Some("candidates:join")));
        }
        if subjects.is_empty() {
            return Ok(Err(Some("no candidate subjects")));
        }
        // Fast pre-check when `subjects` is small so low-selectivity queries avoid
        // allocating a full-graph bitmask.
        let precheck_limit = min_nodes.max(total_nodes.div_ceil(100).saturating_sub(1));
        if subjects.len() <= precheck_limit {
            let mut matched = 0usize;
            let mut xi = 0usize;
            let mut prev_s: Option<u64> = None;
            let mut examined = 0usize;
            for &s in subjects {
                if examined & 4095 == 4095 {
                    check()?;
                }
                examined += 1;
                if prev_s == Some(s) {
                    continue;
                }
                prev_s = Some(s);
                xi = gallop_node_subject(seg, &b.node_rows, xi, s);
                while xi < g.nodes && seg.ids[b.node_rows[xi] as usize][0] == s {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    matched += 1;
                    xi += 1;
                    if matched > precheck_limit {
                        break;
                    }
                }
                if matched > precheck_limit {
                    break;
                }
            }
            if matched <= precheck_limit && live.nodes() > 0 {
                let base_id = live.base();
                for j in 0..live.nodes() {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    let (s, _) = live.key(base_id + j as u32);
                    if subjects.binary_search(&s).is_ok() {
                        matched += 1;
                        if matched > precheck_limit {
                            break;
                        }
                    }
                }
            }
            if matched == 0 {
                return Ok(Err(Some("no candidate subjects")));
            }
            if matched <= min_nodes {
                return Ok(Err(Some("few rows")));
            }
            if matched.saturating_mul(100) < total_nodes {
                return Ok(Err(Some("selective subject filter")));
            }
        }

        let mask_bytes = NodeMask::bytes_for(total_nodes).unwrap_or(u64::MAX);
        admit(base_bytes.saturating_add(mask_bytes))?;
        let mut mask = NodeMask::new(total_nodes);
        let mut xi = 0usize;
        let mut prev_s: Option<u64> = None;
        let mut accepted_rows = 0u64;
        let mut accepted_subjects = 0usize;
        let mut examined = 0usize;
        for &s in subjects {
            if examined & 4095 == 4095 {
                check()?;
            }
            examined += 1;
            if prev_s == Some(s) {
                continue;
            }
            prev_s = Some(s);
            xi = gallop_node_subject(seg, &b.node_rows, xi, s);
            let mut subject_hit = false;
            while xi < g.nodes {
                let r = b.node_rows[xi] as usize;
                if seg.ids[r][0] != s {
                    break;
                }
                let rows_ok = ctx.count_run_accepted(seg, r, q.dedup, &mut examined, check)?;
                if rows_ok > 0 {
                    mask.set(xi as u32);
                    accepted_rows += rows_ok;
                    subject_hit = true;
                }
                xi += 1;
            }
            if subject_hit {
                accepted_subjects += 1;
            }
        }
        let base_id = live.base();
        let mut live_subjects: FxHashSet<u64> = FxHashSet::default();
        for j in 0..live.nodes() {
            if examined & 4095 == 4095 {
                check()?;
            }
            examined += 1;
            let x = base_id + j as u32;
            let (s, _) = live.key(x);
            if subjects.binary_search(&s).is_err() {
                continue;
            }
            let rows_ok = ctx.count_live_accepted(live, x, q.dedup, &mut examined, check)?;
            if rows_ok > 0 {
                mask.set(x);
                accepted_rows += rows_ok;
                if q.distinct_subject {
                    let frozen_has = {
                        let p = gallop_node_subject(seg, &b.node_rows, 0, s);
                        let mut found = false;
                        let mut k = p;
                        while k < g.nodes && seg.ids[b.node_rows[k] as usize][0] == s {
                            if examined & 4095 == 4095 {
                                check()?;
                            }
                            examined += 1;
                            if mask.get(k as u32) {
                                found = true;
                                break;
                            }
                            k += 1;
                        }
                        found
                    };
                    if !frozen_has && !live_subjects.contains(&s) {
                        let next = table_grown(live_subjects.capacity(), live_subjects.len(), 1);
                        if next != live_subjects.capacity() {
                            admit(
                                base_bytes
                                    .saturating_add(mask_bytes)
                                    .saturating_add(table_bytes(
                                        live_subjects.capacity(),
                                        size_of::<u64>(),
                                    ) as u64)
                                    .saturating_add(table_bytes(next, size_of::<u64>()) as u64),
                            )?;
                        }
                        live_subjects.insert(s);
                        accepted_subjects += 1;
                    }
                }
            }
        }
        let count = mask.count();
        if count == 0 {
            return Ok(Err(Some("no candidate subjects")));
        }
        if count <= min_nodes {
            return Ok(Err(Some("few rows")));
        }
        if count.saturating_mul(100) < total_nodes {
            return Ok(Err(Some("selective subject filter")));
        }
        return Ok(Ok(AnnPlan {
            ef,
            mask: Some(mask),
            mask_bytes,
            accepted_rows,
            accepted_subjects: q.distinct_subject.then_some(accepted_subjects),
        }));
    }

    // No subject filter: classify graph and deletion selectivity strictly in node units
    // so multi-graph quad copies and deletions in excluded graphs cannot skew routing.
    let pi = Perm::Pso.index();
    let inserted = ctx.snap.delta.ins[pi]
        .count_between(&[q.pred, 0, 0, 0], &[q.pred, u64::MAX, u64::MAX, u64::MAX])
        as u64;
    let all_graphs_accepted = b.graph_rows.iter().all(|(gid, _)| (q.graph)(*gid));
    if all_graphs_accepted {
        let min_surviving_nodes = (g.nodes as u64).saturating_sub(deleted_in_graph);
        if min_surviving_nodes.saturating_mul(2) >= g.nodes as u64 {
            let accepted_rows = b.rows_in(q.graph).saturating_sub(deleted_in_graph);
            if accepted_rows.saturating_add(inserted) as usize <= min_nodes {
                return Ok(Err(Some("few rows")));
            }
            return Ok(Ok(AnnPlan {
                ef,
                mask: None,
                mask_bytes: 0,
                accepted_rows,
                accepted_subjects: None,
            }));
        }
    }

    // Some graph is excluded or deletions in accepted graphs may exceed 50% of nodes:
    // confirm exact node-level selectivity with a NodeMask before choosing traversal.
    let rows_in_scope = b.rows_in(q.graph).saturating_sub(deleted_in_graph);
    if rows_in_scope == 0 && live.nodes() == 0 {
        if inserted as usize <= min_nodes {
            return Ok(Err(Some("few rows")));
        }
        return Ok(Err(Some("the active graph holds few of the rows")));
    }

    let mask_bytes = NodeMask::bytes_for(total_nodes).unwrap_or(u64::MAX);
    admit(base_bytes.saturating_add(mask_bytes))?;
    let mut mask = NodeMask::new(total_nodes);
    let mut accepted_rows = 0u64;
    let mut examined = 0usize;
    for (xi, &r_u32) in b.node_rows.iter().enumerate() {
        let rows_ok = ctx.count_run_accepted(seg, r_u32 as usize, q.dedup, &mut examined, check)?;
        if rows_ok > 0 {
            mask.set(xi as u32);
            accepted_rows += rows_ok;
        }
    }
    let base_id = live.base();
    for j in 0..live.nodes() {
        let x = base_id + j as u32;
        let rows_ok = ctx.count_live_accepted(live, x, q.dedup, &mut examined, check)?;
        if rows_ok > 0 {
            mask.set(x);
            accepted_rows += rows_ok;
        }
    }
    let node_count = mask.count();
    if accepted_rows.saturating_add(inserted) as usize <= min_nodes {
        return Ok(Err(Some("few rows")));
    }
    if node_count == 0 || node_count.saturating_mul(100) < total_nodes {
        return Ok(Err(Some("the active graph holds few of the rows")));
    }
    Ok(Ok(AnnPlan {
        ef,
        mask: Some(mask),
        mask_bytes,
        accepted_rows,
        accepted_subjects: None,
    }))
}

struct Ctx<'a> {
    snap: &'a Snapshot,
    q: &'a Search<'a>,
    qnorm: f32,
    deleted: &'a FxHashSet<[u64; 3]>,
}

impl Ctx<'_> {
    fn accepted(&self, seg: &Segment, i: usize) -> bool {
        (self.q.graph)(seg.ids[i][2]) && !self.deleted.contains(&seg.ids[i])
    }

    /// Count accepted rows in the `(s, o)` run starting at `start`, polling `check` by
    /// rows examined (including rejected rows) so large rejected runs remain cancellable.
    fn count_run_accepted(
        &self,
        seg: &Segment,
        start: usize,
        dedup: bool,
        examined: &mut usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<u64> {
        let [s, o, _] = seg.ids[start];
        let mut i = start;
        let mut ok = 0u64;
        while i < seg.rows() && seg.ids[i][0] == s && seg.ids[i][1] == o {
            if *examined & 4095 == 4095 {
                check()?;
            }
            *examined += 1;
            if self.accepted(seg, i) {
                ok += 1;
                if dedup {
                    break;
                }
            }
            i += 1;
        }
        Ok(ok)
    }

    /// Whether the `(s, o)` run starting at `start` holds at least one accepted row,
    /// polling `check` every 4,096 rows examined.
    fn has_run_accepted(
        &self,
        seg: &Segment,
        start: usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        let mut examined = 0usize;
        Ok(self.count_run_accepted(seg, start, true, &mut examined, check)? > 0)
    }

    /// Count accepted delta rows of live node `x`, polling `check` by delta rows examined
    /// (including rows in excluded graphs).
    fn count_live_accepted(
        &self,
        live: &LiveState,
        x: u32,
        dedup: bool,
        examined: &mut usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<u64> {
        let (s, o) = live.key(x);
        let p = self.q.pred;
        let mut ok = 0u64;
        for k in self.snap.delta.ins[Perm::Pso.index()].range([p, s, o, 0]..=[p, s, o, u64::MAX]) {
            if *examined & 4095 == 4095 {
                check()?;
            }
            *examined += 1;
            if (self.q.graph)(k[3]) {
                ok += 1;
                if dedup {
                    break;
                }
            }
        }
        Ok(ok)
    }

    /// Whether live node `x` holds at least one accepted delta row, polling `check` every
    /// 4,096 delta rows examined.
    fn has_live_accepted(
        &self,
        live: &LiveState,
        x: u32,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        let mut examined = 0usize;
        Ok(self.count_live_accepted(live, x, true, &mut examined, check)? > 0)
    }

    /// Visit accepted graph IDs of live node `x`, polling `check` by delta rows examined.
    /// Stops early if `f` returns `Ok(false)`.
    fn for_each_live_accepted(
        &self,
        live: &LiveState,
        x: u32,
        examined: &mut usize,
        check: &dyn Fn() -> Result<()>,
        mut f: impl FnMut(u64) -> Result<bool>,
    ) -> Result<()> {
        let (s, o) = live.key(x);
        let p = self.q.pred;
        for k in self.snap.delta.ins[Perm::Pso.index()].range([p, s, o, 0]..=[p, s, o, u64::MAX]) {
            if *examined & 4095 == 4095 {
                check()?;
            }
            *examined += 1;
            if (self.q.graph)(k[3]) && !f(k[3])? {
                break;
            }
        }
        Ok(())
    }

    fn hit(&self, seg: &Segment, i: usize) -> Option<Hit> {
        let [s, o, g] = seg.ids[i];
        score(
            self.q.metric,
            self.q.query,
            self.qnorm,
            seg.row(i),
            seg.norms[i],
        )
        .map(|score| Hit { s, o, g, score })
    }

    /// Every row, scored in chunks; each chunk keeps its best `k + 2` (a chunk shares at
    /// most one run of equal (s, o), or of one subject, with each neighbour, so merging
    /// cannot starve the result).
    fn exact(
        &self,
        seg: &Segment,
        info: &mut SearchInfo,
        check: &(dyn Fn() -> Result<()> + Sync),
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Vec<Hit>> {
        use rayon::prelude::*;
        let q = self.q;
        if q.k == 0 || seg.rows() == 0 {
            return Ok(Vec::new());
        }
        let keep = q.k + 2;
        let n = seg.rows();
        let chunk = 8192;
        let count = n.div_ceil(chunk);
        let part_cap = (keep * 2).min(chunk);
        let parts_bytes = (count as u64).saturating_mul(
            (size_of::<Result<(Vec<Hit>, u64)>>() as u64)
                .saturating_add((part_cap as u64).saturating_mul(size_of::<Hit>() as u64)),
        );
        admit(parts_bytes)?;
        let parts: Vec<Result<(Vec<Hit>, u64)>> = (0..count)
            .into_par_iter()
            .map(|c| {
                check()?;
                let (s, e) = (c * chunk, ((c + 1) * chunk).min(n));
                let mut best: Vec<Hit> = Vec::with_capacity(part_cap);
                let mut prev: Option<(u64, u64)> = None;
                // the best row of the current subject (distinct:subject)
                let mut run: Option<Hit> = None;
                let mut scored = 0u64;
                let push = |best: &mut Vec<Hit>, h: Hit| {
                    best.push(h);
                    if best.len() >= keep * 2 {
                        best.select_nth_unstable_by(keep - 1, |a, b| better(q.metric, a, b));
                        best.truncate(keep);
                    }
                };
                for i in s..e {
                    if (i - s) & 4095 == 4095 {
                        check()?;
                    }
                    if !self.accepted(seg, i) {
                        continue;
                    }
                    let [rs, ro, _] = seg.ids[i];
                    if q.dedup {
                        if prev == Some((rs, ro)) {
                            continue;
                        }
                        prev = Some((rs, ro));
                    }
                    scored += 1;
                    let Some(h) = self.hit(seg, i) else {
                        continue;
                    };
                    if q.distinct_subject {
                        match run {
                            Some(r) if r.s == h.s => {
                                if better(q.metric, &h, &r).is_lt() {
                                    run = Some(h);
                                }
                            }
                            Some(r) => {
                                push(&mut best, r);
                                run = Some(h);
                            }
                            None => run = Some(h),
                        }
                    } else {
                        push(&mut best, h);
                    }
                }
                if let Some(r) = run {
                    push(&mut best, r);
                }
                Ok((best, scored))
            })
            .collect();
        let rows = parts
            .iter()
            .map(|p| p.as_ref().map_or(0, |(h, _)| h.len()))
            .sum::<usize>();
        admit(parts_bytes.saturating_add((rows as u64).saturating_mul(size_of::<Hit>() as u64)))?;
        let mut all = Vec::with_capacity(rows);
        for p in parts {
            let (h, n) = p?;
            all.extend(h);
            info.scored += n;
        }
        Ok(all)
    }

    /// Exact top-k scan over sorted `subjects` using parallel galloping merge and a
    /// bounded size-`k` heap per chunk (no unbounded `Vec<Hit>`). Sparse queries grow
    /// their heap dynamically under `admit` instead of pre-reserving `k` slots up front.
    fn subjects(
        &self,
        seg: &Segment,
        subjects: &[u64],
        info: &mut SearchInfo,
        check: &(dyn Fn() -> Result<()> + Sync),
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Vec<Hit>> {
        use rayon::prelude::*;
        let q = self.q;
        if subjects.is_empty() || q.k == 0 || seg.rows() == 0 {
            return Ok(Vec::new());
        }
        let threads = rayon::current_num_threads();
        let use_parallel = subjects.len() > 2048 && threads > 1;
        let chunk_size = if use_parallel {
            let target_chunks = (threads * 4).max(1);
            subjects.len().div_ceil(target_chunks).max(2048)
        } else {
            subjects.len()
        };
        let count = subjects.len().div_ceil(chunk_size);

        // Locate each chunk's segment row window before admitting any heap memory so
        // empty/unmatched windows allocate and charge nothing.
        struct ChunkWindow {
            start: usize,
            end: usize,
            seg_lo: usize,
            seg_hi: usize,
            cap: usize,
        }
        let mut windows = Vec::with_capacity(count);
        for c in 0..count {
            let start = c * chunk_size;
            let end = (start + chunk_size).min(subjects.len());
            let slice = &subjects[start..end];
            let seg_lo = seg.ids.partition_point(|r| r[0] < slice[0]);
            if seg_lo >= seg.rows() {
                continue;
            }
            let last_s = slice[slice.len() - 1];
            if seg.ids[seg_lo][0] > last_s {
                continue;
            }
            let seg_hi = seg_lo + seg.ids[seg_lo..].partition_point(|r| r[0] <= last_s);
            if seg_lo == seg_hi {
                continue;
            }
            let mut cap = q.k.min(seg_hi - seg_lo);
            if q.distinct_subject {
                cap = cap.min(end - start);
            }
            windows.push(ChunkWindow {
                start,
                end,
                seg_lo,
                seg_hi,
                cap,
            });
        }
        if windows.is_empty() {
            check()?;
            return Ok(Vec::new());
        }

        // Helper for single-threaded charged dynamic growth (used for single-chunk queries
        // and as a low-memory fallback when a tight budget rejects parallel pre-admission).
        let run_serial_charged = |windows: &[ChunkWindow],
                                  info: &mut SearchInfo,
                                  admit: &mut dyn FnMut(u64) -> Result<()>|
         -> Result<Vec<Hit>> {
            check()?;
            let mut top = BoundedTopK::new(q.metric, q.k.min(seg.rows()));
            let mut scored = 0u64;
            let mut examined = 0usize;
            for w in windows {
                let slice = &subjects[w.start..w.end];
                let window = &seg.ids[w.seg_lo..w.seg_hi];
                let mut pos = 0usize;
                let mut prev_s = (w.start > 0).then(|| subjects[w.start - 1]);
                for &s in slice {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    if prev_s == Some(s) {
                        continue;
                    }
                    prev_s = Some(s);
                    pos = gallop_segment_subject(window, pos, s);
                    if pos >= window.len() {
                        break;
                    }
                    if window[pos][0] != s {
                        continue;
                    }
                    let mut prev_o: Option<u64> = None;
                    let mut best_subject: Option<Hit> = None;
                    while pos < window.len() && window[pos][0] == s {
                        if examined & 4095 == 4095 {
                            check()?;
                        }
                        examined += 1;
                        let row_idx = w.seg_lo + pos;
                        pos += 1;
                        if !self.accepted(seg, row_idx) {
                            continue;
                        }
                        let o = seg.ids[row_idx][1];
                        if q.dedup {
                            if prev_o == Some(o) {
                                continue;
                            }
                            prev_o = Some(o);
                        }
                        scored += 1;
                        let Some(hit) = self.hit(seg, row_idx) else {
                            continue;
                        };
                        if q.distinct_subject {
                            match best_subject {
                                Some(r) if !better(q.metric, &hit, &r).is_lt() => {}
                                _ => best_subject = Some(hit),
                            }
                        } else {
                            top.push_charged(hit, admit)?;
                        }
                    }
                    if let Some(hit) = best_subject {
                        top.push_charged(hit, admit)?;
                    }
                }
            }
            info.scored += scored;
            Ok(top.into_hits())
        };

        if windows.len() == 1 {
            return run_serial_charged(&windows, info, admit);
        }

        let parts_bytes = windows.iter().fold(0u64, |acc, w| {
            acc.saturating_add(size_of::<Result<(Vec<Hit>, u64)>>() as u64)
                .saturating_add(BoundedTopK::bytes_for(w.cap).unwrap_or(u64::MAX))
        });
        match admit(parts_bytes) {
            Ok(()) => {}
            Err(Error::BudgetExceeded(_)) => {
                // Tight budget between live hit capacity and worst-case parallel chunk
                // reservations: fall back to serial dynamic growth charged per hit.
                return run_serial_charged(&windows, info, admit);
            }
            Err(e) => return Err(e),
        }

        let parts: Vec<Result<(Vec<Hit>, u64)>> = windows
            .par_iter()
            .map(|w| {
                check()?;
                let slice = &subjects[w.start..w.end];
                let window = &seg.ids[w.seg_lo..w.seg_hi];
                let mut top = BoundedTopK::new(q.metric, w.cap);
                let mut pos = 0usize;
                let mut prev_s = (w.start > 0).then(|| subjects[w.start - 1]);
                let mut scored = 0u64;
                let mut examined = 0usize;

                for &s in slice {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    if prev_s == Some(s) {
                        continue;
                    }
                    prev_s = Some(s);
                    pos = gallop_segment_subject(window, pos, s);
                    if pos >= window.len() {
                        break;
                    }
                    if window[pos][0] != s {
                        continue;
                    }
                    let mut prev_o: Option<u64> = None;
                    let mut best_subject: Option<Hit> = None;
                    while pos < window.len() && window[pos][0] == s {
                        if examined & 4095 == 4095 {
                            check()?;
                        }
                        examined += 1;
                        let row_idx = w.seg_lo + pos;
                        pos += 1;
                        if !self.accepted(seg, row_idx) {
                            continue;
                        }
                        let o = seg.ids[row_idx][1];
                        if q.dedup {
                            if prev_o == Some(o) {
                                continue;
                            }
                            prev_o = Some(o);
                        }
                        scored += 1;
                        let Some(hit) = self.hit(seg, row_idx) else {
                            continue;
                        };
                        if q.distinct_subject {
                            match best_subject {
                                Some(r) if !better(q.metric, &hit, &r).is_lt() => {}
                                _ => best_subject = Some(hit),
                            }
                        } else {
                            top.push(hit);
                        }
                    }
                    if let Some(hit) = best_subject {
                        top.push(hit);
                    }
                }
                Ok((top.into_hits(), scored))
            })
            .collect();

        let actual_parts_bytes: u64 = (parts.capacity() as u64)
            .saturating_mul(size_of::<Result<(Vec<Hit>, u64)>>() as u64)
            .saturating_add(
                parts
                    .iter()
                    .map(|p| p.as_ref().map_or(0, |(h, _)| hit_bytes(h)))
                    .sum::<u64>(),
            );
        let mut merged = BoundedTopK::new(q.metric, q.k.min(seg.rows()));
        for p in parts {
            let (hits, n) = p?;
            info.scored += n;
            for h in hits {
                merged.push_charged(h, &mut |b| admit(actual_parts_bytes.saturating_add(b)))?;
            }
        }
        Ok(merged.into_hits())
    }

    /// The graph's candidates (`None`: too few, while more rows are accepted). `live` is
    /// the graph's live layer, which holds `covered` of the snapshot's inserted rows in
    /// scope.
    #[allow(clippy::too_many_arguments)]
    fn ann(
        &self,
        b: &Built,
        live: &LiveState,
        covered: u64,
        plan: &AnnPlan,
        info: &mut SearchInfo,
        check: &(dyn Fn() -> Result<()> + Sync),
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<Vec<Hit>>> {
        let q = self.q;
        let seg = &*b.segment;
        let g = b.graph.as_ref().expect("planned with a graph");
        let view = View { graph: g, live };
        let base = live.base();
        let nodes = &b.node_rows;
        let quant = g.quant.as_deref();
        let mut quant_q_bytes = quant.map_or(0, |_| Sq8Table::query_bytes(seg.dim, q.metric));
        if quant_q_bytes > 0 {
            admit(quant_q_bytes)?;
        }
        let sq8_query = quant.and_then(|sq8| sq8.prepare_query(q.query, self.qnorm));
        let use_quant = sq8_query.is_some();
        if !use_quant {
            quant_q_bytes = 0;
        }
        let dist = |x: u32| {
            if x < base {
                if let (Some(sq8), Some(sq)) = (quant, sq8_query.as_ref()) {
                    sq8.dist(x, sq)
                } else {
                    let r = nodes[x as usize] as usize;
                    graph_dist(q.metric, q.query, self.qnorm, seg.row(r), seg.norms[r])
                }
            } else {
                let (v, n) = live.vector(x);
                graph_dist(q.metric, q.query, self.qnorm, v, n)
            }
        };
        let prefetch = |x: u32| {
            if x < base {
                if use_quant && let Some(sq8) = quant {
                    sq8.prefetch(x);
                } else {
                    #[cfg(target_arch = "x86_64")]
                    {
                        let r = nodes[x as usize] as usize;
                        let row = seg.row(r);
                        let p = row.as_ptr().cast::<i8>();
                        let bytes = row.len() * 4;
                        let mut o = 0;
                        while o < bytes {
                            // SAFETY: prefetch is a non-faulting hint inside `row`.
                            unsafe {
                                std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(
                                    p.add(o),
                                )
                            };
                            o += 64;
                        }
                    }
                }
            }
        };
        let accept = |x: u32| -> Result<bool> {
            if let Some(mask) = plan.mask.as_ref() {
                Ok(mask.get(x))
            } else if x < base {
                let r = nodes[x as usize] as usize;
                self.has_run_accepted(seg, r, check)
            } else {
                self.has_live_accepted(live, x, check)
            }
        };
        let accepted = if plan.mask.is_some() {
            plan.accepted_rows
        } else {
            plan.accepted_rows.saturating_add(covered)
        };
        let max_ef = super::config::MAX_EF.max(q.k.saturating_mul(8));
        let mut ef = plan.ef;
        loop {
            check()?;
            let search_ef = if use_quant {
                ef.saturating_add((ef / 4).min(16)).min(max_ef)
            } else {
                ef
            };
            let found = hnsw::search_with_admit(
                &view,
                &dist,
                &prefetch,
                search_ef,
                &accept,
                plan.mask.as_ref(),
                g.m,
                (2 * g.m).max(64),
                check,
                &mut |bytes| admit(quant_q_bytes.saturating_add(bytes)),
            )?;
            let found_bytes = (found.capacity() as u64)
                .saturating_mul(size_of::<(f32, u32)>() as u64)
                .saturating_add(quant_q_bytes);
            let mut stage_admit = |bytes: u64| admit(found_bytes.saturating_add(bytes));

            let mut matched_rows = 0u64;
            let mut examined = 0usize;
            let hits = if q.distinct_subject || q.dedup {
                // Every row of one node shares (s, o) and score; taking the first accepted
                // graph per node bounds `hits` to at most `found.len()`.
                stage_admit((found.len() as u64).saturating_mul(size_of::<Hit>() as u64))?;
                let mut hits = Vec::with_capacity(found.len());
                for (_, x) in &found {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    if *x >= base {
                        let (s, o) = live.key(*x);
                        let (v, n) = live.vector(*x);
                        self.for_each_live_accepted(live, *x, &mut examined, check, |g_id| {
                            info.scored += 1;
                            if let Some(sc) = score(q.metric, q.query, self.qnorm, v, n) {
                                matched_rows += 1;
                                hits.push(Hit {
                                    s,
                                    o,
                                    g: g_id,
                                    score: sc,
                                });
                            }
                            Ok(false)
                        })?;
                        continue;
                    }
                    let r = nodes[*x as usize] as usize;
                    let [rs, ro, _] = seg.ids[r];
                    let mut i = r;
                    while i < seg.rows() && seg.ids[i][0] == rs && seg.ids[i][1] == ro {
                        if examined & 4095 == 4095 {
                            check()?;
                        }
                        examined += 1;
                        if self.accepted(seg, i) {
                            info.scored += 1;
                            if let Some(hit) = self.hit(seg, i) {
                                matched_rows += 1;
                                hits.push(hit);
                            }
                            break;
                        }
                        i += 1;
                    }
                }
                hits
            } else {
                let mut top = BoundedTopK::new(q.metric, q.k);
                for (_, x) in &found {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    if *x >= base {
                        let (s, o) = live.key(*x);
                        let (v, n) = live.vector(*x);
                        self.for_each_live_accepted(live, *x, &mut examined, check, |g_id| {
                            info.scored += 1;
                            if let Some(sc) = score(q.metric, q.query, self.qnorm, v, n) {
                                matched_rows += 1;
                                top.push_charged(
                                    Hit {
                                        s,
                                        o,
                                        g: g_id,
                                        score: sc,
                                    },
                                    &mut stage_admit,
                                )?;
                            }
                            Ok(true)
                        })?;
                        continue;
                    }
                    let r = nodes[*x as usize] as usize;
                    let [rs, ro, _] = seg.ids[r];
                    let mut i = r;
                    while i < seg.rows() && seg.ids[i][0] == rs && seg.ids[i][1] == ro {
                        if examined & 4095 == 4095 {
                            check()?;
                        }
                        examined += 1;
                        if self.accepted(seg, i) {
                            info.scored += 1;
                            if let Some(hit) = self.hit(seg, i) {
                                matched_rows += 1;
                                top.push_charged(hit, &mut stage_admit)?;
                            }
                        }
                        i += 1;
                    }
                }
                top.into_hits()
            };

            let enough = if q.distinct_subject {
                let count = hits.len().min(q.k);
                stage_admit(
                    hit_bytes(&hits).saturating_add(table_bytes(
                        table_capacity(count),
                        size_of::<u64>(),
                    ) as u64),
                )?;
                let mut subjects = FxHashSet::default();
                subjects.reserve(count);
                for hit in &hits {
                    subjects.insert(hit.s);
                    if subjects.len() == count {
                        break;
                    }
                }
                subjects.len() >= q.k
                    || plan.accepted_subjects.is_some_and(|a| subjects.len() >= a)
                    || matched_rows >= accepted
            } else if q.dedup && live.nodes() > 0 {
                let count = hits.len().min(q.k);
                stage_admit(
                    hit_bytes(&hits)
                        .saturating_add(
                            table_bytes(table_capacity(count), size_of::<(u64, u64)>()) as u64,
                        ),
                )?;
                let mut pairs = FxHashSet::default();
                pairs.reserve(count);
                for hit in &hits {
                    pairs.insert((hit.s, hit.o));
                    if pairs.len() == count {
                        break;
                    }
                }
                pairs.len() >= q.k || matched_rows >= accepted
            } else {
                hits.len() >= q.k || matched_rows >= accepted
            };
            if enough {
                info.ef = ef;
                return Ok(Some(hits));
            }
            if ef >= max_ef {
                return Ok(None);
            }
            ef = (ef.saturating_mul(4)).min(max_ef);
        }
    }
}

/// The overlay counts of predicate `p` in `snap` (status reports).
pub(crate) fn overlay_counts(snap: &Snapshot, p: Option<u64>) -> (u64, u64) {
    let Some(p) = p else {
        return (0, 0);
    };
    let pi = Perm::Pso.index();
    let lo = [p, 0, 0, 0];
    let hi = [p, u64::MAX, u64::MAX, u64::MAX];
    (
        snap.delta.ins[pi].count_between(&lo, &hi) as u64,
        snap.delta.del[pi].count_between(&lo, &hi) as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Source;
    use crate::store::{Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn r2_exact_partitions_are_admitted_before_scoring() {
        let store = Store::in_memory(StoreOptions::default());
        let data = (0..9000)
            .map(|i| format!("<urn:s:{i}> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n"))
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let q = Search {
            pred: snap.lookup_iri("urn:emb").unwrap().0,
            query: &[1.0, 0.0, 0.0],
            k: 2,
            metric: Metric::Cosine,
            graph: &|_| true,
            dedup: false,
            distinct_subject: false,
            subjects: None,
            mode: SearchMode::default(),
        };
        let (hits, info) = search(&snap, &q, &|| Ok(())).unwrap();
        assert_eq!((hits.len(), info.method, info.scored), (2, "exact", 9000));

        let checks = AtomicUsize::new(0);
        let err = search_with_admit(
            &snap,
            &q,
            &|| {
                checks.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            &mut |bytes| {
                if bytes == 0 {
                    return Ok(());
                }
                assert!(bytes >= 2 * 8 * size_of::<Hit>() as u64);
                Err(Error::Cancelled)
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert_eq!(checks.load(Ordering::Relaxed), 0);
    }

    fn splitmix_f32(z: &mut u64) -> f32 {
        *z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = *z;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (((x ^ (x >> 31)) >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn clustered_vecs(n: usize, dim: usize, clusters: usize, seed: u64) -> Vec<(usize, Vec<f32>)> {
        let mut z = seed;
        let centres: Vec<Vec<f32>> = (0..clusters)
            .map(|_| (0..dim).map(|_| splitmix_f32(&mut z) * 2.0 - 1.0).collect())
            .collect();
        (0..n)
            .map(|_| {
                let c_idx = (splitmix_f32(&mut z) * clusters as f32) as usize % clusters;
                let v = centres[c_idx]
                    .iter()
                    .map(|x| x + (splitmix_f32(&mut z) - 0.5) * 0.55)
                    .collect();
                (c_idx, v)
            })
            .collect()
    }

    fn indexed_clustered_store(
        vecs: &[(usize, Vec<f32>)],
        metric: Metric,
        m: usize,
        ef: usize,
    ) -> (Store, u64, Vec<u64>) {
        let dim = vecs[0].1.len();
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::with_capacity(vecs.len() * dim * 10);
        for (i, (cluster, v)) in vecs.iter().enumerate() {
            nq.push_str(&format!(
                "<urn:e:{i:06}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:{}> .\n",
                crate::vector::canonical(v),
                cluster % 40
            ));
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m,
                ef_construction: ef.max(64),
                ef_search: ef,
            }),
            exact_threshold: 0,
            metric,
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        let st = store.wait_vector_index("emb").unwrap();
        assert_eq!(st.state, "ready", "{st:?}");
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let ids: Vec<u64> = (0..vecs.len())
            .map(|i| snap.lookup_iri(&format!("urn:e:{i:06}")).unwrap().0)
            .collect();
        (store, pred, ids)
    }

    fn hit_recall(got: &[Hit], exact: &[Hit]) -> f64 {
        if exact.is_empty() {
            return if got.is_empty() { 1.0 } else { 0.0 };
        }
        got.iter()
            .filter(|g| exact.iter().any(|e| (e.s, e.o, e.g) == (g.s, g.o, g.g)))
            .count() as f64
            / exact.len() as f64
    }

    #[test]
    fn filtered_hnsw_recall_and_routing_across_selectivities() {
        let dim = 32;
        let all = clustered_vecs(5_030, dim, 40, 2026);
        let (data, queries) = all.split_at(5_000);
        let (store, pred, ids) = indexed_clustered_store(data, Metric::Cosine, 12, 96);
        let snap = store.snapshot();
        let all_graphs = |_: u64| true;

        let opt_in_hnsw = SearchMode {
            exact: false,
            ef: Some(96),
        };

        // 0% selectivity: empty slice and non-existent subject IDs.
        let (hits, info) = search(
            &snap,
            &Search {
                pred,
                query: &queries[0].1,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&[]),
                mode: opt_in_hnsw,
            },
            &|| Ok(()),
        )
        .unwrap();
        assert!(hits.is_empty());
        assert_eq!((info.method, info.scored), ("candidates", 0));

        let missing = [u64::MAX - 5, u64::MAX - 1];
        let (hits, info) = search(
            &snap,
            &Search {
                pred,
                query: &queries[0].1,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&missing),
                mode: opt_in_hnsw,
            },
            &|| Ok(()),
        )
        .unwrap();
        assert!(hits.is_empty());
        assert_eq!((info.method, info.scored), ("candidates", 0));

        // Very low selectivity (0.5% = 25 subjects < 1%): routes to exact bounded-heap
        // `candidates` scan with 1.0 exactness and identical tie-breaking/scores even when
        // filtered HNSW is opted in via `ef`.
        let mut low_subs: Vec<u64> = ids.iter().step_by(200).copied().collect();
        low_subs.sort_unstable();
        for (_, qv) in queries.iter().take(10) {
            let (got, info) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &all_graphs,
                    dedup: false,
                    distinct_subject: false,
                    subjects: Some(&low_subs),
                    mode: opt_in_hnsw,
                },
                &|| Ok(()),
            )
            .unwrap();
            let (exact, _) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &all_graphs,
                    dedup: false,
                    distinct_subject: false,
                    subjects: Some(&low_subs),
                    mode: SearchMode {
                        exact: true,
                        ef: None,
                    },
                },
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(info.method, "candidates");
            assert_eq!(got.len(), exact.len());
            for (a, b) in got.iter().zip(&exact) {
                assert_eq!(
                    (a.s, a.o, a.g, a.score.to_bits()),
                    (b.s, b.o, b.g, b.score.to_bits())
                );
            }
        }

        // Low (2%), medium (10%, 25%), high (50%, 100%) selectivities: route to filtered
        // HNSW (ACORN 2-hop + SQ8 + exact f32 rerank) when opted in via `ef`, with zero
        // unauthorized subjects, bit-exact scores, and recall@10 >= 0.95.
        for (label, step) in [
            ("2%", 50usize),
            ("10%", 10),
            ("25%", 4),
            ("50%", 2),
            ("100%", 1),
        ] {
            let mut subs: Vec<u64> = ids.iter().step_by(step).copied().collect();
            subs.sort_unstable();
            let mut sum_recall = 0.0;
            for (_, qv) in queries {
                let (got, info) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric: Metric::Cosine,
                        graph: &all_graphs,
                        dedup: false,
                        distinct_subject: false,
                        subjects: Some(&subs),
                        mode: opt_in_hnsw,
                    },
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "hnsw", "selectivity {label}");
                assert!(
                    got.iter().all(|h| subs.binary_search(&h.s).is_ok()),
                    "unauthorized subject returned at {label}"
                );
                let (exact, _) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric: Metric::Cosine,
                        graph: &all_graphs,
                        dedup: false,
                        distinct_subject: false,
                        subjects: Some(&subs),
                        mode: SearchMode {
                            exact: true,
                            ef: None,
                        },
                    },
                    &|| Ok(()),
                )
                .unwrap();
                for g in &got {
                    if let Some(e) = exact.iter().find(|e| (e.s, e.o, e.g) == (g.s, g.o, g.g)) {
                        assert_eq!(g.score.to_bits(), e.score.to_bits());
                    }
                }
                sum_recall += hit_recall(&got, &exact);
            }
            let mean_recall = sum_recall / queries.len() as f64;
            assert!(
                mean_recall >= 0.95,
                "filtered HNSW selectivity {label}: mean recall@10 = {mean_recall:.4}"
            );
        }

        // Spatially correlated subset: only 2 of 40 clusters (~5% selectivity).
        let mut corr_subs: Vec<u64> = data
            .iter()
            .enumerate()
            .filter(|(_, (c, _))| *c < 2)
            .map(|(i, _)| ids[i])
            .collect();
        corr_subs.sort_unstable();
        let mut corr_sum = 0.0;
        for (_, qv) in queries {
            let (got, info) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &all_graphs,
                    dedup: false,
                    distinct_subject: false,
                    subjects: Some(&corr_subs),
                    mode: opt_in_hnsw,
                },
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(info.method, "hnsw");
            assert!(got.iter().all(|h| corr_subs.binary_search(&h.s).is_ok()));
            let (exact, _) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &all_graphs,
                    dedup: false,
                    distinct_subject: false,
                    subjects: Some(&corr_subs),
                    mode: SearchMode {
                        exact: true,
                        ef: None,
                    },
                },
                &|| Ok(()),
            )
            .unwrap();
            corr_sum += hit_recall(&got, &exact);
        }
        let corr_recall = corr_sum / queries.len() as f64;
        assert!(
            corr_recall >= 0.95,
            "correlated cluster filtered HNSW recall@10 = {corr_recall:.4}"
        );

        // Selective graph filter at ~2.5% (1 of 40 graphs, below the old 5% cliff) now
        // uses filtered HNSW instead of abandoning to full exact scan.
        let g0 = snap.lookup_iri("urn:g:0").unwrap().0;
        let only_g0 = |g: u64| g == g0;
        let mut g_sum = 0.0;
        for (_, qv) in queries.iter().take(15) {
            let (got, info) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &only_g0,
                    dedup: false,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode::default(),
                },
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(info.method, "hnsw");
            assert!(got.iter().all(|h| h.g == g0));
            let (exact, _) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &only_g0,
                    dedup: false,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode {
                        exact: true,
                        ef: None,
                    },
                },
                &|| Ok(()),
            )
            .unwrap();
            g_sum += hit_recall(&got, &exact);
        }
        assert!(g_sum / 15.0 >= 0.95, "graph filter 2.5% recall@10");
    }

    #[test]
    fn filtered_search_tie_breaking_dedup_distinct_metrics_and_overlay() {
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::new();
        // 3000 subjects with tied vectors across two graphs, plus distinct-score subjects
        // to test parallel Ctx::subjects chunking (> 2048 subjects), tie-breaking, dedup,
        // distinct_subject, and overlay inserts/deletes.
        for i in 0..3_000usize {
            let mut v = vec![0.0f32; 16];
            v[0] = 1.0;
            v[1] = if i % 100 == 0 { 0.5 } else { 0.0 };
            let lit = crate::vector::canonical(&v);
            nq.push_str(&format!(
                "<urn:t:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:ga> .\n"
            ));
            if i < 50 {
                // Same (s, o) in a second graph, plus a second vector for the same subject.
                nq.push_str(&format!(
                    "<urn:t:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:gb> .\n"
                ));
                let mut v2 = vec![0.0f32; 16];
                v2[0] = 0.8;
                v2[1] = 0.6;
                nq.push_str(&format!(
                    "<urn:t:{i:05}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:ga> .\n",
                    crate::vector::canonical(&v2)
                ));
            }
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let mut all_ids: Vec<u64> = (0..3_000)
            .map(|i| snap.lookup_iri(&format!("urn:t:{i:05}")).unwrap().0)
            .collect();
        // Include duplicate IDs in sorted `subjects` to verify deduplication across chunks.
        let mut dup_ids = all_ids.clone();
        dup_ids.push(all_ids[0]);
        dup_ids.push(all_ids[2047]);
        dup_ids.push(all_ids[2048]);
        dup_ids.sort_unstable();
        all_ids.sort_unstable();

        let mut qv = vec![0.0f32; 16];
        qv[0] = 1.0;
        qv[1] = 0.5;
        let all_graphs = |_: u64| true;

        for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
            for (dedup, distinct_subject) in [(false, false), (true, false), (false, true)] {
                let (got, info) = search(
                    &snap,
                    &Search {
                        pred,
                        query: &qv,
                        k: 15,
                        metric,
                        graph: &all_graphs,
                        dedup,
                        distinct_subject,
                        subjects: Some(&dup_ids),
                        mode: SearchMode {
                            exact: true,
                            ef: None,
                        },
                    },
                    &|| Ok(()),
                )
                .unwrap();
                let (exact, _) = search(
                    &snap,
                    &Search {
                        pred,
                        query: &qv,
                        k: 15,
                        metric,
                        graph: &all_graphs,
                        dedup,
                        distinct_subject,
                        subjects: None,
                        mode: SearchMode {
                            exact: true,
                            ef: None,
                        },
                    },
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "candidates");
                assert_eq!(got.len(), exact.len());
                for (a, b) in got.iter().zip(&exact) {
                    assert_eq!(
                        (a.s, a.o, a.g, a.score.to_bits()),
                        (b.s, b.o, b.g, b.score.to_bits()),
                        "metric={metric:?} dedup={dedup} distinct={distinct_subject}"
                    );
                }
            }
        }

        // k = 0 boundary returns empty cleanly.
        let (zero_k, _) = search(
            &snap,
            &Search {
                pred,
                query: &qv,
                k: 0,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&all_ids),
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert!(zero_k.is_empty());

        // Overlay inserts (caught-up live + pending) and deletions under filtered HNSW on
        // a non-degenerate clustered Euclidean index.
        let overlay_vecs = clustered_vecs(2_000, 16, 20, 31415);
        let (ov_store, ov_pred, mut ov_ids) =
            indexed_clustered_store(&overlay_vecs, Metric::Euclidean, 8, 64);
        ov_ids.sort_unstable();

        // Insert two delta rows (one authorized in filter, one unauthorized) with a unique
        // vector far from the base clusters so it uniquely ranks #1.
        let qv_live = vec![3.5f32; 16];
        let exact_match_lit = crate::vector::canonical(&qv_live);
        let ins_nq = format!(
            "<urn:t:live_in> <urn:emb> \"{exact_match_lit}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n\
             <urn:t:live_out> <urn:emb> \"{exact_match_lit}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n"
        );
        ov_store
            .load(&[Source::from_bytes(
                ins_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        assert!(ov_store.wait_vector_catch_up(std::time::Duration::from_secs(30)));

        // Delete base node 0 and verify it never appears in filtered HNSW results.
        let del_lit = crate::vector::canonical(&overlay_vecs[0].1);
        let del_sparql = format!(
            "DELETE DATA {{ GRAPH <urn:g:{}> {{ <urn:e:000000> <urn:emb> \"{del_lit}\"^^<urn:x-sparkles:vector> }} }}",
            overlay_vecs[0].0 % 40
        );
        crate::sparql::update::update(
            &ov_store,
            &del_sparql,
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        let snap2 = ov_store.snapshot();
        let live_in = snap2.lookup_iri("urn:t:live_in").unwrap().0;
        let live_out = snap2.lookup_iri("urn:t:live_out").unwrap().0;
        let deleted_s = snap2.lookup_iri("urn:e:000000").unwrap().0;
        let mut filter: Vec<u64> = ov_ids.iter().step_by(2).copied().collect();
        filter.push(live_in);
        filter.push(deleted_s);
        filter.sort_unstable();
        filter.dedup();

        let (hits, info) = search(
            &snap2,
            &Search {
                pred: ov_pred,
                query: &qv_live,
                k: 5,
                metric: Metric::Euclidean,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&filter),
                mode: SearchMode {
                    exact: false,
                    ef: Some(64),
                },
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(info.method, "hnsw");
        assert_eq!(hits[0].s, live_in, "authorized live node must rank first");
        assert!(
            hits.iter().all(|h| h.s != live_out),
            "unauthorized live node must never be returned"
        );

        let (del_hits, del_info) = search(
            &snap2,
            &Search {
                pred: ov_pred,
                query: &overlay_vecs[0].1,
                k: 5,
                metric: Metric::Euclidean,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&filter),
                mode: SearchMode {
                    exact: false,
                    ef: Some(64),
                },
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(del_info.method, "hnsw");
        assert!(
            del_hits.iter().all(|h| h.s != deleted_s),
            "deleted base row must never appear"
        );
        assert!(
            del_hits.iter().all(|h| filter.binary_search(&h.s).is_ok()),
            "every hit must satisfy subject filter"
        );
    }

    #[test]
    fn filtered_search_budget_admission_and_cancellation() {
        let all = clustered_vecs(4_005, 32, 20, 77);
        let (data, queries) = all.split_at(4_000);
        let (store, pred, mut ids) = indexed_clustered_store(data, Metric::Cosine, 8, 64);
        ids.sort_unstable();
        let snap = store.snapshot();
        let all_graphs = |_: u64| true;

        // 1) Parallel Ctx::subjects keeps peak admitted scratch O(chunks * k), NOT O(|S|).
        let q_exact = Search {
            pred,
            query: &queries[0].1,
            k: 5,
            metric: Metric::Cosine,
            graph: &all_graphs,
            dedup: false,
            distinct_subject: false,
            subjects: Some(&ids),
            mode: SearchMode {
                exact: true,
                ef: None,
            },
        };
        let mut peak_exact = 0u64;
        let (hits, info) = search_with_admit(&snap, &q_exact, &|| Ok(()), &mut |b| {
            peak_exact = peak_exact.max(b);
            Ok(())
        })
        .unwrap();
        assert_eq!((hits.len(), info.method), (5, "candidates"));
        let unbounded_bytes = (ids.len() * size_of::<Hit>()) as u64;
        assert!(
            peak_exact < unbounded_bytes / 2,
            "bounded heap scratch ({peak_exact} B) must stay far below unbounded Vec<Hit> ({unbounded_bytes} B)"
        );

        // Refusal in admit stops Ctx::subjects immediately before scoring.
        let err = search_with_admit(&snap, &q_exact, &|| Ok(()), &mut |b| {
            if b > 0 { Err(Error::Cancelled) } else { Ok(()) }
        });
        assert!(matches!(err, Err(Error::Cancelled)));

        // Cancellation stops Ctx::subjects.
        let err = search(&snap, &q_exact, &|| Err(Error::Cancelled));
        assert!(matches!(err, Err(Error::Cancelled)));

        // 2) Filtered HNSW charges mask + SQ8 query + HNSW scratch and stops on refusal/cancel.
        let half_subs: Vec<u64> = ids.iter().step_by(2).copied().collect();
        let q_hnsw = Search {
            pred,
            query: &queries[0].1,
            k: 10,
            metric: Metric::Cosine,
            graph: &all_graphs,
            dedup: false,
            distinct_subject: false,
            subjects: Some(&half_subs),
            mode: SearchMode {
                exact: false,
                ef: Some(64),
            },
        };
        let mut peak_hnsw = 0u64;
        let (_, info) = search_with_admit(&snap, &q_hnsw, &|| Ok(()), &mut |b| {
            peak_hnsw = peak_hnsw.max(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(info.method, "hnsw");
        assert!(peak_hnsw >= NodeMask::bytes_for(4_000).unwrap());

        let err = search_with_admit(&snap, &q_hnsw, &|| Ok(()), &mut |b| {
            if b > 64 {
                Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 64,
                    requested: b,
                }))
            } else {
                Ok(())
            }
        });
        assert!(matches!(err, Err(Error::BudgetExceeded(_))));

        let err = search(&snap, &q_hnsw, &|| Err(Error::Cancelled));
        assert!(matches!(err, Err(Error::Cancelled)));
    }

    #[test]
    fn filtered_hnsw_vs_exact_reproducible_timing_comparison() {
        let dim = 64;
        let all = clustered_vecs(10_020, dim, 50, 9001);
        let (data, queries) = all.split_at(10_000);
        let (store, pred, mut ids) = indexed_clustered_store(data, Metric::Cosine, 16, 96);
        ids.sort_unstable();
        let snap = store.snapshot();
        let built = snap.generation.vectors.built("emb").expect("built index");
        let seg = &*built.segment;
        let all_graphs = |_: u64| true;

        for (label, step) in [("5%", 20usize), ("10%", 10), ("25%", 4), ("50%", 2)] {
            let subs: Vec<u64> = ids.iter().step_by(step).copied().collect();

            // Baseline reference: previous single-threaded binary-search `seg.subject_rows`
            // + unbounded `Vec<Hit>` sort.
            let t_legacy = std::time::Instant::now();
            for (_, qv) in queries {
                let qnorm = norm(qv);
                let mut out = Vec::new();
                for &s in &subs {
                    for i in seg.subject_rows(s) {
                        if let Some(sc) = score(Metric::Cosine, qv, qnorm, seg.row(i), seg.norms[i])
                        {
                            let [rs, ro, rg] = seg.ids[i];
                            out.push(Hit {
                                s: rs,
                                o: ro,
                                g: rg,
                                score: sc,
                            });
                        }
                    }
                }
                out.sort_unstable_by(|a, b| better(Metric::Cosine, a, b));
                out.truncate(10);
                std::hint::black_box(out);
            }
            let legacy_ms = t_legacy.elapsed().as_secs_f64() * 1000.0;

            let t_exact = std::time::Instant::now();
            let mut exact_all = Vec::with_capacity(queries.len());
            for (_, qv) in queries {
                let (h, info) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric: Metric::Cosine,
                        graph: &all_graphs,
                        dedup: false,
                        distinct_subject: false,
                        subjects: Some(&subs),
                        mode: SearchMode {
                            exact: true,
                            ef: None,
                        },
                    },
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "candidates");
                exact_all.push(h);
            }
            let exact_ms = t_exact.elapsed().as_secs_f64() * 1000.0;

            let t_hnsw = std::time::Instant::now();
            let mut recall_sum = 0.0;
            for ((_, qv), exact) in queries.iter().zip(&exact_all) {
                let (h, info) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric: Metric::Cosine,
                        graph: &all_graphs,
                        dedup: false,
                        distinct_subject: false,
                        subjects: Some(&subs),
                        mode: SearchMode {
                            exact: false,
                            ef: Some(96),
                        },
                    },
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "hnsw");
                assert!(h.iter().all(|x| subs.binary_search(&x.s).is_ok()));
                recall_sum += hit_recall(&h, exact);
            }
            let hnsw_ms = t_hnsw.elapsed().as_secs_f64() * 1000.0;
            let recall = recall_sum / queries.len() as f64;
            eprintln!(
                "[filtered-hnsw 10k x {dim}D sel={label}] hnsw={hnsw_ms:.2}ms exact_par={exact_ms:.2}ms legacy_1t={legacy_ms:.2}ms hnsw_vs_legacy={:.2}x exact_par_vs_legacy={:.2}x recall@10={recall:.4}",
                legacy_ms / hnsw_ms.max(1e-6),
                legacy_ms / exact_ms.max(1e-6),
            );
            assert!(recall >= 0.95, "selectivity {label}: recall@10={recall:.4}");
        }
    }

    #[test]
    fn sparql_candidates_join_stays_exact_before_and_after_index_ready() {
        let dim = 32;
        let all = clustered_vecs(1_520, dim, 30, 4242);
        let (data, queries) = all.split_at(1_500);
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::with_capacity(data.len() * dim * 10);
        for (i, (_, v)) in data.iter().enumerate() {
            nq.push_str(&format!(
                "<urn:c:{i:05}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(v),
            ));
            if i % 3 == 0 {
                nq.push_str(&format!(
                    "<urn:c:{i:05}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Doc> .\n"
                ));
            }
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();

        let run_sparql = |qv: &[f32], extra_opt: &str| -> Vec<(String, String)> {
            let q = format!(
                "SELECT ?s ?score {{ ?s a <urn:Doc> . (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"{}\"^^<urn:x-sparkles:vector> 10 \"candidates:join\" {extra_opt}) }} ORDER BY DESC(?score) ?s",
                crate::vector::canonical(qv)
            );
            let res = crate::sparql::query(
                store.snapshot(),
                &q,
                &crate::sparql::QueryOptions::default(),
            )
            .unwrap();
            res.rows()
                .unwrap()
                .into_iter()
                .map(|r| {
                    (
                        r.values()[0].as_ref().unwrap().to_string(),
                        r.values()[1].as_ref().unwrap().to_string(),
                    )
                })
                .collect()
        };

        let before: Vec<_> = queries.iter().map(|(_, qv)| run_sparql(qv, "")).collect();

        // Build a deliberately tight-ef HNSW index (`exact_threshold: 0`, `m: 4`, `ef_search: 8`)
        // so approximate traversal would diverge from exact top-k on at least some queries.
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 4,
                ef_construction: 16,
                ef_search: 8,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        let st = store.wait_vector_index("emb").unwrap();
        assert_eq!(st.state, "ready", "{st:?}");

        // Default `candidates:join` through SPARQL must remain 100% bit-identical after
        // the HNSW index becomes ready.
        for ((_, qv), expected) in queries.iter().zip(&before) {
            let after = run_sparql(qv, "");
            assert_eq!(
                &after, expected,
                "default SPARQL candidates:join must stay exact once HNSW index is ready"
            );
        }

        // Direct vector::search confirms default SearchMode routes to `candidates` with
        // reason `candidates:join`, while explicit `ef: Some(64)` opts into filtered `hnsw`.
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let mut doc_ids: Vec<u64> = (0..data.len())
            .step_by(3)
            .map(|i| snap.lookup_iri(&format!("urn:c:{i:05}")).unwrap().0)
            .collect();
        doc_ids.sort_unstable();
        let all_graphs = |_: u64| true;

        let (_, default_info) = search(
            &snap,
            &Search {
                pred,
                query: &queries[0].1,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&doc_ids),
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(default_info.method, "candidates");
        assert_eq!(default_info.reason, Some("candidates:join"));

        let (opt_in_hits, opt_in_info) = search(
            &snap,
            &Search {
                pred,
                query: &queries[0].1,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&doc_ids),
                mode: SearchMode {
                    exact: false,
                    ef: Some(64),
                },
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(opt_in_info.method, "hnsw");
        assert!(
            opt_in_hits
                .iter()
                .all(|h| doc_ids.binary_search(&h.s).is_ok())
        );

        // Explicit SPARQL `"ef:64"` option with `"candidates:join"` also executes cleanly.
        let opt_in_sparql = run_sparql(&queries[0].1, "\"ef:64\"");
        assert_eq!(opt_in_sparql.len(), 10);
    }

    #[test]
    fn cancellation_polls_inside_large_rejected_runs_and_live_deltas() {
        // Build a single (s, o) node whose segment run spans > 5,000 excluded graphs, plus
        // enough other nodes so HNSW planning activates, and also a live node with > 5,000
        // delta quads in excluded graphs.
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::new();
        let v_heavy = "[1,0,0,0]";
        // 5,000 excluded-graph copies of (<urn:heavy>, v_heavy) plus 1 accepted copy at the end.
        for g in 0..5_000usize {
            nq.push_str(&format!(
                "<urn:heavy> <urn:emb> \"{v_heavy}\"^^<urn:x-sparkles:vector> <urn:g:drop:{g:05}> .\n"
            ));
        }
        nq.push_str(&format!(
            "<urn:heavy> <urn:emb> \"{v_heavy}\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n"
        ));
        for i in 0..120usize {
            let ang = (i as f32) * 0.05;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.1, 0.0]);
            nq.push_str(&format!(
                "<urn:n:{i:04}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 32,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", 4)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let heavy_s = snap.lookup_iri("urn:heavy").unwrap().0;
        let keep_g = snap.lookup_iri("urn:g:keep").unwrap().0;
        let only_keep = |g: u64| g == keep_g;
        let none_graph = |_: u64| false;

        // 1) Ctx::subjects with 1 subject whose 5,001-row run is all rejected (0 scored)
        // must poll cancellation mid-run instead of waiting for `scored == 4096`.
        let polls = AtomicUsize::new(0);
        let err = search(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &none_graph,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&[heavy_s]),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| {
                // Allow entry check (poll #1); cancel on the first mid-run poll (#2).
                if polls.fetch_add(1, Ordering::Relaxed) >= 1 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert_eq!(polls.load(Ordering::Relaxed), 2);

        // 2) plan_ann mask build over the 5,000-row excluded run polls cancellation mid-run.
        let polls = AtomicUsize::new(0);
        let err = search(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_keep,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                if polls.fetch_add(1, Ordering::Relaxed) >= 1 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert!(polls.load(Ordering::Relaxed) >= 2);

        // 3) Ctx::ann reranking polls cancellation mid-run while walking `<urn:heavy>`'s
        // 5,000 excluded-graph rows. First count polls during a normal run, then cancel on
        // the poll that occurs inside rerank (after plan_ann + hnsw::search_with_admit).
        let base_polls = AtomicUsize::new(0);
        let (ok_hits, ok_info) = search(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_keep,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                base_polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ok_info.method, "hnsw");
        assert!(ok_hits.iter().any(|h| h.s == heavy_s));
        let total_polls = base_polls.load(Ordering::Relaxed);
        assert!(
            total_polls >= 3,
            "expected polls in plan_ann, hnsw traversal, and rerank; got {total_polls}"
        );
        let cancel_at = total_polls - 1;
        let polls = AtomicUsize::new(0);
        let err = search(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_keep,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                if polls.fetch_add(1, Ordering::Relaxed) >= cancel_at {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));

        // 4) Live node with 5,000 excluded-graph delta quads polls cancellation inside
        // `count_live_accepted` / `for_each_live_accepted`.
        let mut live_nq = String::new();
        for g in 0..5_000usize {
            live_nq.push_str(&format!(
                "<urn:live_heavy> <urn:emb> \"[0,1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:ldrop:{g:05}> .\n"
            ));
        }
        live_nq.push_str(
            "<urn:live_heavy> <urn:emb> \"[0,1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n",
        );
        store
            .load(&[Source::from_bytes(
                live_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        assert!(store.wait_vector_catch_up(std::time::Duration::from_secs(30)));
        let snap2 = store.snapshot();
        let all_polls = AtomicUsize::new(0);
        let (_, live_info) = search(
            &snap2,
            &Search {
                pred,
                query: &[0.0, 1.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_keep,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                all_polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(live_info.method, "hnsw");
        assert!(
            all_polls.load(Ordering::Relaxed) > total_polls,
            "live delta run of 5,000 excluded rows must add mid-run cancellation polls"
        );
    }

    #[test]
    fn bounded_topk_sparse_and_empty_queries_respect_tight_budgets() {
        let store = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        for i in 0..5_000usize {
            let lit = crate::vector::canonical(&[1.0, (i as f32) * 1e-4, 0.0, 0.0]);
            nq.push_str(&format!(
                "<urn:b:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let s0 = snap.lookup_iri("urn:b:00000").unwrap().0;
        let s_last = snap.lookup_iri("urn:b:04999").unwrap().0;
        let all_graphs = |_: u64| true;

        let budget_cap = |limit: u64| {
            move |bytes: u64| {
                if bytes > limit {
                    Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit,
                        requested: bytes,
                    }))
                } else {
                    Ok(())
                }
            }
        };

        // 1) Unmatched subject with huge k=10_000 charges 0 bytes and succeeds with limit=0.
        let (hits, info) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 10_000,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&[u64::MAX - 1]),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| Ok(()),
            &mut budget_cap(0),
        )
        .unwrap();
        assert!(hits.is_empty());
        assert_eq!(info.method, "candidates");

        // 2) Single matched subject with huge k=10_000 (which would naively pre-reserve
        // 5,000 * 32 = 160 KB) succeeds under a tight 1 KB budget.
        let (hits, _) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 10_000,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&[s0]),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| Ok(()),
            &mut budget_cap(1024),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].s, s0);

        // 3) Large sparse subject list (> 2048 IDs, triggering multi-chunk parallel path)
        // with only 2 actual segment matches and k=10_000 falls back to serial dynamic
        // growth under a tight 1 KB budget instead of failing parallel pre-admission.
        let mut sparse_subs = Vec::with_capacity(4_500);
        sparse_subs.push(s0);
        sparse_subs.push(s_last);
        for i in 0..4_498u64 {
            sparse_subs.push(u64::MAX - 10_000 + i);
        }
        sparse_subs.sort_unstable();
        let (hits, info) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 10_000,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&sparse_subs),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| Ok(()),
            &mut budget_cap(1024),
        )
        .unwrap();
        assert_eq!(info.method, "candidates");
        assert_eq!(hits.len(), 2);

        // 4) inserted_rows_charged with 500 excluded-graph delta rows + 2 accepted rows
        // and k=10_000 succeeds under a tight 2 KB budget (far below 500 * 32 = 16 KB).
        let mut delta_nq = String::new();
        for i in 0..500usize {
            delta_nq.push_str(&format!(
                "<urn:d:{i:04}> <urn:emb> \"[0,1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:drop> .\n"
            ));
        }
        delta_nq.push_str(
            "<urn:d:ok1> <urn:emb> \"[1,0,0,0]\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n\
             <urn:d:ok2> <urn:emb> \"[0.9,0.1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n",
        );
        store
            .load(&[Source::from_bytes(
                delta_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap2 = store.snapshot();
        let keep_g = snap2.lookup_iri("urn:g:keep").unwrap().0;
        let ok1 = snap2.lookup_iri("urn:d:ok1").unwrap().0;
        let ok2 = snap2.lookup_iri("urn:d:ok2").unwrap().0;
        let mut ok_subs = vec![ok1, ok2];
        ok_subs.sort_unstable();
        let only_keep = |g: u64| g == keep_g;
        let (hits, _) = search_with_admit(
            &snap2,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 10_000,
                metric: Metric::Cosine,
                graph: &only_keep,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&ok_subs),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| Ok(()),
            &mut budget_cap(2048),
        )
        .unwrap();
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn graph_filter_routing_uses_node_units_under_multigraph_and_excluded_deletes() {
        // Case A: Multi-graph copies of a small accepted node set (5% of nodes, replicated
        // across 12 accepted graphs -> quad count = 60% of g.nodes, but node selectivity is
        // only 5%!). `plan_ann` must build a NodeMask and achieve high recall via ACORN 2-hop
        // instead of misclassifying as >= 50% unmasked HNSW.
        let dim = 32;
        let all = clustered_vecs(2_020, dim, 20, 5150);
        let (data, queries) = all.split_at(2_000);
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::new();
        for (i, (_, v)) in data.iter().enumerate() {
            let lit = crate::vector::canonical(v);
            if i < 100 {
                // 5% of nodes, each present in 12 accepted graphs (= 1,200 accepted quads).
                for g in 0..12usize {
                    nq.push_str(&format!(
                        "<urn:mg:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:acc:{g}> .\n"
                    ));
                }
            } else {
                // 95% of nodes in an excluded graph.
                nq.push_str(&format!(
                    "<urn:mg:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:excl> .\n"
                ));
            }
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 12,
                ef_construction: 64,
                ef_search: 64,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let excl_g = snap.lookup_iri("urn:g:excl").unwrap().0;
        let accept_mg = |g: u64| g != excl_g;
        let mut peak_bytes = 0u64;
        let mut recall_sum = 0.0;
        for (_, qv) in queries {
            let (got, info) = search_with_admit(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &accept_mg,
                    dedup: true,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode::default(),
                },
                &|| Ok(()),
                &mut |b| {
                    peak_bytes = peak_bytes.max(b);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(info.method, "hnsw");
            assert!(got.iter().all(|h| h.g != excl_g));
            let (exact, _) = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &accept_mg,
                    dedup: true,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode {
                        exact: true,
                        ef: None,
                    },
                },
                &|| Ok(()),
            )
            .unwrap();
            recall_sum += hit_recall(&got, &exact);
        }
        assert!(
            peak_bytes >= NodeMask::bytes_for(2_000).unwrap(),
            "multigraph 5%-node query must allocate NodeMask despite 60% quad ratio"
        );
        let mean_recall = recall_sum / queries.len() as f64;
        assert!(
            mean_recall >= 0.95,
            "multigraph 5%-node filtered HNSW recall@10 = {mean_recall:.4}"
        );

        // Case B: Deletions confined to excluded graphs must not force an accepted-graph
        // query off HNSW onto exact scan.
        let mut del_triples = String::from("DELETE DATA { GRAPH <urn:g:excl> {\n");
        for (i, (_, v)) in data.iter().enumerate().skip(100) {
            let lit = crate::vector::canonical(v);
            del_triples.push_str(&format!(
                "<urn:mg:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> .\n"
            ));
        }
        del_triples.push_str("} }");
        crate::sparql::update::update(
            &store,
            &del_triples,
            &crate::sparql::QueryOptions::default(),
        )
        .unwrap();

        let snap2 = store.snapshot();
        let (got, info) = search(
            &snap2,
            &Search {
                pred,
                query: &queries[0].1,
                k: 10,
                metric: Metric::Cosine,
                graph: &accept_mg,
                dedup: true,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            info.method, "hnsw",
            "deletions confined to excluded graph must not disable HNSW for accepted graphs"
        );
        assert_eq!(got.len(), 10);
        assert!(got.iter().all(|h| h.g != excl_g));
    }
}
