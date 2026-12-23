//! Top-k search over a snapshot: the base rows of a segment (scanned exactly, through
//! the HNSW graph of a configured index, or only those of candidate subjects), minus the
//! snapshot's deleted quads, plus its inserted ones scored exactly.
//!
//! Every path scores with the same kernel ([`super::score`]), so a row's score does not
//! depend on the path. The graph only chooses which base rows are scored: with it, the
//! result is the best rows among the graph's candidates and the inserted rows.

use super::cache::{
    CacheKeyRef, CachedResult, MAX_CACHED_DELTA_ROWS, MAX_CACHED_GRAPHS, MAX_CACHED_SUBJECTS,
};
use super::config::SearchMode;
use super::hnsw::{self, NodeMask};
use super::index::{Built, FrozenMembership, MAX_MEMBERSHIP_GRAPHS, Segment};
use super::live::{LiveState, View};
use super::{Metric, budget, graph_dist, norm, score};
use crate::error::{Error, Result};
use crate::index::Perm;
use crate::store::Snapshot;
use crate::store::keyset::KeySet;
use rustc_hash::FxHashSet;
use sparkles_budget::sizes::{table_bytes, table_capacity, table_grown, vec_grown};
use std::collections::BinaryHeap;
use std::sync::{Arc, OnceLock};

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

    /// Peak transient byte charge across all dynamic growths up to `limit` items
    /// (covering both old and new buffers during the largest reallocation).
    fn peak_growth_bytes(limit: usize) -> Option<u64> {
        let mut old = 0usize;
        let mut peak = 0usize;
        while old < limit {
            let next = vec_grown(old, old, 1, size_of::<Hit>()).min(limit);
            peak = peak.max(old.saturating_add(next));
            if next <= old {
                break;
            }
            old = next;
        }
        (peak as u64).checked_mul(size_of::<Hit>() as u64)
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

    /// Pre-allocate exact capacity `k` once up front so parallel workers never reallocate
    /// or transiently hold old + new buffers concurrently during `push`.
    fn with_capacity(metric: Metric, k: usize) -> Self {
        if metric.higher_is_better() {
            BoundedTopK::Higher {
                k,
                heap: BinaryHeap::with_capacity(k),
            }
        } else {
            BoundedTopK::Lower {
                k,
                heap: BinaryHeap::with_capacity(k),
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
    /// rows the snapshot inserted since the generation's base that are in scope and
    /// scorable (excluding skipped literals); caught-up searches use the fast-path count
    /// only when all tracked inserted graphs are accepted and no subject filter is active.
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
    search_with_admit_and_budget(snap, q, check, admit, budget())
}

fn search_with_admit_and_budget(
    snap: &Snapshot,
    q: &Search<'_>,
    check: &(dyn Fn() -> Result<()> + Sync),
    admit: &mut dyn FnMut(u64) -> Result<()>,
    gen_budget: u64,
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
    // An explicit metric does not override a configured dimension.
    snap.check_index_config(crate::store::AuxiliaryIndex::Vector)?;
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
        _ => Base::Implicit(gv.predicate_checked(snap, q.pred, gen_budget, check)?),
    };
    // Pin the live topology under a short read lock so `live_revision`,
    // cache lookup, ANN planning, delta coverage, and HNSW traversal observe one
    // consistent live-layer snapshot.
    let mut live_pin = match &base {
        Base::Index(b) => Some(b.live.read().clone()),
        Base::Implicit(_) => None,
    };
    let live_revision = live_pin.as_ref().map_or(0, LiveState::revision);
    // the snapshot's changes to this predicate
    let pi = Perm::Pso.index();
    let lo = [q.pred, 0, 0, 0];
    let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
    let del_count = snap.delta.del[pi].count_between(&lo, &hi);
    let ins_count_cache = snap.delta.ins[pi].count_between(&lo, &hi);

    // Zero-allocation per-generation bounded vector result cache lookup (skipped for
    // uncacheable / historical / triple-masked snapshots, indexes still building, or
    // oversized filters).
    let cache_draft = build_cache_key_draft(
        snap,
        q,
        configured.is_some(),
        &base,
        live_revision,
        dim,
        ins_count_cache,
        del_count,
    );
    if let Some(ref draft) = cache_draft {
        let key_ref = draft.as_ref(q);
        if let Some(cached) = gv
            .result_cache()
            .get_ref_with_admit(&key_ref, check, admit)?
        {
            admit(hit_bytes(&cached.hits))?;
            return Ok((cached.hits, cached.info));
        }
    }
    // The snapshot's deletions of the predicate (unique keys, so `del_count` is the
    // number of deleted quads). An HNSW search that reads only the rows of the nodes it
    // visits probes them in the delta; every other path materializes them once.
    let mut deleted = Tombstones::new(&snap.delta.del[pi], q.pred, del_count);
    // Exact subject probes and narrow graph scopes do not need a hash
    // table containing every unrelated deletion of this predicate.
    if del_count > 0 {
        deleted.probe_only = q.subjects.is_some();
        if !deleted.probe_only
            && let Some(seg) = base.segment(dim)
        {
            let ctx = Ctx {
                snap,
                q,
                qnorm,
                deleted: &deleted,
            };
            deleted.probe_only = SparseGraphs::plan(&ctx, seg, check)?.is_some();
        }
    }
    let ann_ok = match &base {
        Base::Index(b) => ann_eligible(snap, b, q).ok(),
        Base::Implicit(_) => None,
    };
    let probe = match (&base, ann_ok) {
        (Base::Index(b), Some(h)) => deleted.should_probe(b, q, h),
        _ => false,
    };
    if !probe {
        deleted.materialize(0, check, admit)?;
    }
    info.deleted = del_count as u64;
    let seg = base.segment(dim);
    let ctx = Ctx {
        snap,
        q,
        qnorm,
        deleted: &deleted,
    };
    // Frozen-node membership built by this search for a graph scope the build had not
    // cached, kept in the build's cache once the live topology is released.
    let mut fill: Option<Arc<FrozenMembership>> = None;
    let keep_fill = |fill: &mut Option<Arc<FrozenMembership>>| {
        if let (Some(m), Base::Index(b)) = (fill.take(), &base) {
            gv.keep_membership(b, m, gen_budget);
        }
    };
    // For unconfigured (implicit) predicates, treat a base segment with zero visible rows
    // (after graph scope and delta/mask deletions) as absent so hidden base rows cannot
    // suppress a visible dimension mismatch or leak their existence.
    let mut dim_examined = 0usize;
    let seg = match (&base, seg) {
        (Base::Implicit(_), Some(s)) if configured.is_none() => {
            if segment_has_accepted(&ctx, s, &mut dim_examined, check)? {
                Some(s)
            } else {
                None
            }
        }
        _ => seg,
    };
    // Whether the graph answers, decided before the inserted rows are read: the rows its
    // live layer holds are then found through it and not scored here.
    let mut plan: Option<std::result::Result<AnnPlan, Option<&'static str>>> = None;
    if let (Base::Index(b), Some(seg)) = (&base, seg) {
        match ann_eligible(snap, b, q) {
            Err(reason) => {
                live_pin = None;
                plan = Some(Err(reason));
            }
            Ok(h) => {
                let planned = plan_ann(
                    &ctx,
                    b,
                    seg,
                    live_pin.as_ref().expect("live topology pinned for index"),
                    h,
                    deleted.bytes(),
                    check,
                    admit,
                    &mut fill,
                )?;
                if planned.is_err() {
                    live_pin = None;
                    keep_fill(&mut fill);
                }
                plan = Some(planned);
            }
        }
    } else {
        live_pin = None;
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
        live_pin.as_ref(),
        &mut ins_dims,
        check,
        deleted.bytes().saturating_add(mask_bytes),
        admit,
    )?;
    info.inserted = pending.saturating_add(covered);
    info.pending = pending;
    if seg.is_none() && pending == 0 && covered == 0 {
        if configured.is_none() && !ins_dims.contains(&dim) {
            let base_bytes = deleted.bytes().saturating_add(dimension_bytes(&ins_dims));
            let mut dims: Vec<usize> = Vec::new();
            let mut push_dim = |dims: &mut Vec<usize>, d: usize| -> Result<()> {
                if dims.len() == dims.capacity() {
                    let old = dims.capacity();
                    let next = vec_grown(old, dims.len(), 1, size_of::<usize>());
                    let charge = base_bytes.saturating_add(
                        (old.saturating_add(next) as u64).saturating_mul(size_of::<usize>() as u64),
                    );
                    admit(charge)?;
                    dims.reserve_exact(next - dims.len());
                }
                dims.push(d);
                Ok(())
            };
            if let Base::Implicit(p) = &base {
                for (&d, seg_d) in &p.by_dim {
                    if dim_examined & 4095 == 4095 {
                        check()?;
                    }
                    dim_examined += 1;
                    if d != dim && segment_has_accepted(&ctx, seg_d, &mut dim_examined, check)? {
                        push_dim(&mut dims, d)?;
                    }
                }
            }
            for &d in &ins_dims {
                if dim_examined & 4095 == 4095 {
                    check()?;
                }
                dim_examined += 1;
                if d != dim && !dims.contains(&d) {
                    push_dim(&mut dims, d)?;
                }
            }
            dims.sort_unstable();
            if !dims.is_empty() {
                return Err(Error::invalid(format!(
                    "dimension mismatch: the predicate has vectors of dimension {}; query has {dim}",
                    dims.iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        drop(ins_dims);
        drop(deleted);
        admit(0)?;
        return Ok((Vec::new(), info));
    }
    info.rows = seg.map_or(0, |s| s.rows() as u64);
    let overlay_bytes = |inserted: &Vec<Hit>, dims: &FxHashSet<usize>, mask_b: u64| {
        deleted
            .bytes()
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
                    let live = live_pin.as_ref().expect("read with the plan");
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
                drop(live_pin);
                keep_fill(&mut fill);
                match ann_res {
                    Some(h) => h,
                    None => {
                        // The graph found too few rows: fall back, scoring every inserted
                        // row and scanning the exact base (or subject candidates).
                        info.reason = Some("the graph found fewer than k rows");
                        drop(inserted);
                        deleted.materialize(dimension_bytes(&ins_dims), check, admit)?;
                        let (ins, _, pend) = inserted_rows_charged(
                            snap,
                            q,
                            qnorm,
                            None,
                            &mut ins_dims,
                            check,
                            deleted.bytes(),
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
                drop(live_pin);
                info.reason = reason;
                deleted.materialize(overlay_bytes(&inserted, &ins_dims, 0), check, admit)?;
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
                drop(live_pin);
                deleted.materialize(overlay_bytes(&inserted, &ins_dims, 0), check, admit)?;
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
    let mut out = finish(q, cand, check, admit)?;
    if out.len() < out.capacity() {
        admit((out.capacity().saturating_add(out.len())) as u64 * hit_size as u64)?;
        out.shrink_to_fit();
    }
    let result_bytes = hit_bytes(&out);
    admit(result_bytes)?;
    if let Some(ref draft) = cache_draft {
        let key_ref = draft.as_ref(q);
        let key_heap = key_ref.owned_heap_bytes();
        let out_copy_bytes = (out.len() as u64)
            .saturating_mul(size_of::<Hit>() as u64)
            .saturating_add(info.index.as_ref().map_or(0, |s| s.len() as u64));
        let precheck_budget = gen_budget.saturating_sub(gv.index_used_bytes());
        if gv
            .result_cache()
            .can_fit_entry_bytes(key_heap, out_copy_bytes, precheck_budget)
        {
            let fill_peak = result_bytes
                .saturating_add(key_heap)
                .saturating_add(out_copy_bytes);
            match admit(fill_peak) {
                Ok(()) => {
                    gv.insert_cached_result(
                        snap,
                        key_ref.to_owned_key(),
                        CachedResult {
                            hits: out.clone(),
                            info: info.clone(),
                        },
                        gen_budget,
                    );
                    // Transient cache-fill scratch (`VectorCacheKey` and cloned result) is
                    // now owned by the generation cache or dropped; restore the query's
                    // live charge to the returned result buffer only.
                    admit(result_bytes)?;
                }
                Err(Error::BudgetExceeded(_)) => {
                    // Tight query memory budget refuses transient cache-fill scratch
                    // without failing the already-completed search.
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok((out, info))
}

/// Stack-backed cache key draft that avoids heap allocation during cache lookup and only
/// materializes an owned [`super::cache::VectorCacheKey`] after cache-fill pre-admission.
struct CacheKeyDraft {
    generation_uid: u64,
    snapshot_version: u64,
    commit: u64,
    pred: u64,
    index_build_id: u64,
    index_config_hash: u64,
    live_revision: u64,
    accepted_graphs: [u64; MAX_CACHED_GRAPHS],
    accepted_len: usize,
}

impl CacheKeyDraft {
    fn as_ref<'a>(&'a self, q: &'a Search<'_>) -> CacheKeyRef<'a> {
        CacheKeyRef::new(
            self.generation_uid,
            self.snapshot_version,
            self.commit,
            self.pred,
            self.index_build_id,
            self.index_config_hash,
            self.live_revision,
            q.query,
            q.metric,
            q.k,
            q.mode.exact,
            q.mode.ef,
            q.dedup,
            q.distinct_subject,
            &self.accepted_graphs[..self.accepted_len],
            q.subjects,
        )
    }
}

/// Construct a zero-allocation stack [`CacheKeyDraft`] if this query is eligible for
/// result caching; returns `None` if uncacheable (historical, uncommitted, or
/// triple-masked view, index still building, or oversized subject/graph/delta sets).
#[allow(clippy::too_many_arguments)]
fn build_cache_key_draft(
    snap: &Snapshot,
    q: &Search<'_>,
    has_configured: bool,
    base: &Base,
    live_revision: u64,
    dim: usize,
    ins_count: usize,
    del_count: usize,
) -> Option<CacheKeyDraft> {
    if !snap.cacheable || snap.historical || snap.mask.is_some() {
        return None;
    }
    if q.subjects.is_some_and(|s| s.len() > MAX_CACHED_SUBJECTS) {
        return None;
    }
    if ins_count.saturating_add(del_count) > MAX_CACHED_DELTA_ROWS {
        return None;
    }
    let mut all_graphs = [0u64; MAX_CACHED_GRAPHS];
    let mut all_len = 0usize;
    let (index_build_id, index_config_hash) = match base {
        Base::Index(b) => {
            if b.hnsw_pending || b.graph_rows.len() > MAX_CACHED_GRAPHS {
                return None;
            }
            for &(g, _) in b.graph_rows.iter() {
                all_graphs[all_len] = g;
                all_len += 1;
            }
            (b.build_id, b.config.build_hash())
        }
        Base::Implicit(pv) => {
            if has_configured {
                // Configured index is still building its base segment.
                return None;
            }
            if let Some(seg) = pv.by_dim.get(&dim) {
                if seg.graphs.len() > MAX_CACHED_GRAPHS {
                    return None;
                }
                for &g in &seg.graphs {
                    all_graphs[all_len] = g;
                    all_len += 1;
                }
            }
            (0, 0)
        }
    };

    if ins_count > 0 || del_count > 0 {
        let pi = Perm::Pso.index();
        let lo = [q.pred, 0, 0, 0];
        let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
        let mut insert_graph = |gid: u64| -> bool {
            if let Err(pos) = all_graphs[..all_len].binary_search(&gid) {
                if all_len >= MAX_CACHED_GRAPHS {
                    return false;
                }
                all_graphs.copy_within(pos..all_len, pos + 1);
                all_graphs[pos] = gid;
                all_len += 1;
            }
            true
        };
        if ins_count > 0 {
            for k in snap.delta.ins[pi].range(lo..=hi) {
                if !insert_graph(k[3]) {
                    return None;
                }
            }
        }
        if del_count > 0 {
            for k in snap.delta.del[pi].range(lo..=hi) {
                if !insert_graph(k[3]) {
                    return None;
                }
            }
        }
    }

    let mut accepted_len = 0usize;
    for i in 0..all_len {
        let g = all_graphs[i];
        if (q.graph)(g) {
            all_graphs[accepted_len] = g;
            accepted_len += 1;
        }
    }
    Some(CacheKeyDraft {
        generation_uid: snap.generation.uid,
        snapshot_version: snap.version,
        commit: snap.commit,
        pred: q.pred,
        index_build_id,
        index_config_hash,
        live_revision,
        accepted_graphs: all_graphs,
        accepted_len,
    })
}

fn hit_bytes(hits: &Vec<Hit>) -> u64 {
    hits.capacity() as u64 * size_of::<Hit>() as u64
}

fn dimension_bytes(dims: &FxHashSet<usize>) -> u64 {
    table_bytes(dims.capacity(), size_of::<usize>()) as u64
}

/// Whether `seg` has at least one row accepted by `ctx` (in graph scope and not in
/// `ctx.deleted`), polling `check` periodically across both the graph directory and row
/// scan so large all-hidden segments stay cancellable.
fn segment_has_accepted(
    ctx: &Ctx<'_>,
    seg: &Segment,
    examined: &mut usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<bool> {
    if seg.rows() == 0 {
        return Ok(false);
    }
    let mut any_graph = false;
    for &g in &seg.graphs {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
        if (ctx.q.graph)(g) {
            any_graph = true;
            break;
        }
    }
    if !any_graph {
        return Ok(false);
    }
    if ctx.deleted.is_empty() {
        return Ok(true);
    }
    for i in 0..seg.rows() {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
        if ctx.accepted(seg, i) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Skip whole GSPO prefixes to discover narrow scopes without reading every
/// inserted row. A bounded discovery pass falls back to PSO on many graphs.
/// Merge the selected ranges in PSO order so distinct and dedup runs stay intact.
fn visit_inserted(
    snap: &Snapshot,
    q: &Search<'_>,
    count: usize,
    check: &dyn Fn() -> Result<()>,
    mut visit: impl FnMut([u64; 4]) -> Result<()>,
) -> Result<()> {
    let pso = &snap.delta.ins[Perm::Pso.index()];
    let p = q.pred;
    let mut inspected = 0usize;
    let mut row = |key| {
        if inspected.is_multiple_of(1024) {
            check()?;
        }
        inspected += 1;
        visit(key)
    };
    if let Some(subjects) = q.subjects
        && subjects.len() <= count / 4
    {
        for (i, &sub) in subjects.iter().enumerate() {
            if i.is_multiple_of(1024) {
                check()?;
            }
            if i != 0 && subjects[i - 1] == sub {
                continue;
            }
            for &key in pso.range([p, sub, 0, 0]..=[p, sub, u64::MAX, u64::MAX]) {
                row(key)?;
            }
        }
        return Ok(());
    }
    const RUNS: usize = 8;
    let gs = &snap.delta.ins[Perm::Gspo.index()];
    if count >= 64
        && let Some(first) = gs.first()
    {
        let mut runs: [_; RUNS] = std::array::from_fn(|_| gs.range(..).peekable());
        let mut used = 0;
        let mut size = 0;
        let mut graph = first[0];
        for i in 0..count.div_ceil(16).min(1024) {
            if i % 128 == 127 {
                check()?;
            }
            if (q.graph)(graph) {
                let lo = [graph, 0, 0, 0];
                let hi = [graph, u64::MAX, u64::MAX, u64::MAX];
                size += gs.count_between(&lo, &hi);
                if used == RUNS || size > count / 2 {
                    break;
                }
                runs[used] = gs.range(lo..=hi).peekable();
                used += 1;
            }
            if let Some(next) = graph
                .checked_add(1)
                .and_then(|g| gs.range([g, 0, 0, 0]..).next())
            {
                graph = next[0];
                continue;
            }
            check()?;
            loop {
                let Some((i, _)) = runs[..used]
                    .iter_mut()
                    .enumerate()
                    .filter_map(|(i, run)| run.peek().map(|&&[g, s, p, o]| (i, [s, p, o, g])))
                    .min_by_key(|&(_, key)| key)
                else {
                    return Ok(());
                };
                let &[g, s, pred, o] = runs[i].next().expect("peeked a row");
                if pred == p {
                    row([p, s, o, g])?;
                } else if size.is_multiple_of(1024) {
                    check()?;
                }
                size -= 1;
            }
        }
    }
    for &key in pso.range([p, 0, 0, 0]..=[p, u64::MAX, u64::MAX, u64::MAX]) {
        row(key)?;
    }
    Ok(())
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
        && q.subjects.is_none()
        && let Some(covered) = l.caught_up_for_graph(snap, ins_count as u64, q.graph)
    {
        return Ok((Vec::new(), covered, 0));
    }
    let mut top = BoundedTopK::new(q.metric, q.k.min(ins_count));
    let mut covered = 0u64;
    let mut pending = 0u64;
    let mut prev_so: Option<(u64, u64)> = None;
    let mut run_best: Option<Hit> = None;
    visit_inserted(snap, q, ins_count, check, |k| {
        if q.subjects.is_some_and(|s| s.binary_search(&k[1]).is_err()) {
            return Ok(());
        }
        if !(q.graph)(k[3]) {
            return Ok(());
        }
        if let Some(l) = live {
            if l.node_of(k[1], k[2]).is_some() {
                covered += 1;
                return Ok(());
            }
            if l.seen(k[1], k[2]) {
                return Ok(());
            }
        }
        let Some(v) = gv.overlay_vector(snap, k[2]) else {
            return Ok(());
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
        if v.len() != q.query.len() {
            return Ok(());
        }
        if let Some(sc) = score(q.metric, q.query, qnorm, &v, norm(&v)) {
            pending += 1;
            if q.dedup {
                if prev_so == Some((k[1], k[2])) {
                    return Ok(());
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
        Ok(())
    })?;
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
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Vec<Hit>> {
    // Equal sort keys have identical Hit fields.
    let mut steps = 0usize;
    sparkles_budget::sort_checked_by(
        &mut cand,
        || -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(1024) {
                check()?;
            }
            Ok(())
        },
        |a, b| Ok(better(q.metric, a, b)),
    )?;
    let seen = cand.len().min(q.k);
    let candidate_bytes = hit_bytes(&cand);
    let mut retain = |keep: &mut dyn FnMut(&Hit) -> bool| -> Result<()> {
        let mut write = 0;
        for read in 0..cand.len() {
            if write == seen {
                break;
            }
            if read % 1024 == 1023 {
                check()?;
            }
            if keep(&cand[read]) {
                cand[write] = cand[read];
                write += 1;
            }
        }
        cand.truncate(write);
        Ok(())
    };
    if q.distinct_subject {
        admit(
            candidate_bytes
                .saturating_add(table_bytes(table_capacity(seen), size_of::<u64>()) as u64),
        )?;
        let mut subjects = FxHashSet::default();
        subjects.reserve(seen);
        retain(&mut |h| subjects.insert(h.s))?;
    } else if q.dedup {
        admit(
            candidate_bytes
                .saturating_add(table_bytes(table_capacity(seen), size_of::<(u64, u64)>()) as u64),
        )?;
        let mut pairs = FxHashSet::default();
        pairs.reserve(seen);
        retain(&mut |h| pairs.insert((h.s, h.o)))?;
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

/// Visit each visible live node once in PSO order. Seeking the current
/// snapshot also skips nodes added after it and pairs since removed. Multiple
/// graphs of one pair can be counted without another delta range lookup.
fn visit_live(
    ctx: &Ctx<'_>,
    live: &LiveState,
    check: &dyn Fn() -> Result<()>,
    mut visit: impl FnMut(u64, u32, u64) -> Result<()>,
) -> Result<()> {
    if live.nodes() == 0 {
        return Ok(());
    }
    // Poll on entry even if the snapshot predates the entire live layer.
    check()?;
    let q = ctx.q;
    let p = q.pred;
    let n = ctx.snap.delta.ins[Perm::Pso.index()]
        .count_between(&[p, 0, 0, 0], &[p, u64::MAX, u64::MAX, u64::MAX]);
    let mut run: Option<(u64, u32, u64)> = None;
    visit_inserted(ctx.snap, q, n, check, |[_, s, o, g]| {
        if q.subjects.is_some_and(|ids| ids.binary_search(&s).is_err()) || !(q.graph)(g) {
            return Ok(());
        }
        let Some(x) = live.node_of(s, o) else {
            return Ok(());
        };
        if let Some((subject, node, rows)) = run {
            if x == node {
                run = Some((s, x, rows + u64::from(!q.dedup)));
                return Ok(());
            }
            visit(subject, node, rows)?;
        }
        run = Some((s, x, 1));
        Ok(())
    })?;
    if let Some((s, x, rows)) = run {
        visit(s, x, rows)?;
    }
    Ok(())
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
    base_bytes: u64,
    check: &(dyn Fn() -> Result<()> + Sync),
    admit: &mut dyn FnMut(u64) -> Result<()>,
    fill: &mut Option<Arc<FrozenMembership>>,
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
                visit_live(ctx, live, check, |_, _, _| {
                    matched += 1;
                    Ok(())
                })?;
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

        let base_bytes =
            base_bytes.saturating_add(ctx.deleted.materialize(base_bytes, check, admit)?);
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
        let mut previous = None;
        visit_live(ctx, live, check, |s, x, rows| {
            mask.set(x);
            accepted_rows += rows;
            if q.distinct_subject && previous != Some(s) {
                previous = Some(s);
                let mut k = gallop_node_subject(seg, &b.node_rows, 0, s);
                while k < g.nodes && seg.ids[b.node_rows[k] as usize][0] == s {
                    if examined & 4095 == 4095 {
                        check()?;
                    }
                    examined += 1;
                    if mask.get(k as u32) {
                        return Ok(());
                    }
                    k += 1;
                }
                accepted_subjects += 1;
            }
            Ok(())
        })?;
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
    let deleted_in_graph = ctx.deleted.count_in_graph(q.graph, check)?;
    let mut all_graphs_accepted = true;
    let mut graph_rows_in_scope = 0u64;
    for (idx, &(gid, count)) in b.graph_rows.iter().enumerate() {
        if idx & 4095 == 4095 {
            check()?;
        }
        if (q.graph)(gid) {
            graph_rows_in_scope = graph_rows_in_scope.saturating_add(count);
        } else {
            all_graphs_accepted = false;
        }
    }
    let rows_in_scope = graph_rows_in_scope.saturating_sub(deleted_in_graph);
    if all_graphs_accepted {
        let min_surviving_nodes = (g.nodes as u64).saturating_sub(deleted_in_graph);
        if min_surviving_nodes.saturating_mul(2) >= g.nodes as u64 {
            if rows_in_scope.saturating_add(inserted) as usize <= min_nodes {
                return Ok(Err(Some("few rows")));
            }
            return Ok(Ok(AnnPlan {
                ef,
                mask: None,
                mask_bytes: 0,
                accepted_rows: rows_in_scope,
                accepted_subjects: None,
            }));
        }
    }

    // Some graph is excluded or deletions in accepted graphs may exceed 50% of nodes.
    // First reject clearly sparse scopes using the safe distinct-node upper bound
    // (`graph_rows_in_scope + live.nodes()`) before reserving the `NodeMask`, so very
    // sparse graph filters under tight budgets reach exact search without failing mask
    // admission. Ambiguous cases build the mask to confirm exact node cardinality.
    if rows_in_scope == 0 && live.nodes() == 0 {
        if inserted as usize <= min_nodes {
            return Ok(Err(Some("few rows")));
        }
        return Ok(Err(Some("the active graph holds few of the rows")));
    }
    if graph_rows_in_scope.saturating_add(inserted) as usize <= min_nodes {
        return Ok(Err(Some("few rows")));
    }
    let max_accepted_nodes = graph_rows_in_scope.saturating_add(live.nodes() as u64);
    if max_accepted_nodes == 0 || max_accepted_nodes.saturating_mul(100) < total_nodes as u64 {
        return Ok(Err(Some("the active graph holds few of the rows")));
    }

    let mask_bytes = NodeMask::bytes_for(total_nodes).unwrap_or(u64::MAX);
    let mut examined = 0usize;
    let (mut mask, mut accepted_rows, held_bytes) = match membership_mask(
        ctx,
        b,
        seg,
        total_nodes,
        deleted_in_graph,
        base_bytes.saturating_add(mask_bytes),
        &mut examined,
        check,
        admit,
        fill,
    )? {
        Some(found) => found,
        None => {
            // Scan every frozen node's rows against the scope and the hashed deletions.
            let base_bytes =
                base_bytes.saturating_add(ctx.deleted.materialize(base_bytes, check, admit)?);
            admit(base_bytes.saturating_add(mask_bytes))?;
            let mut mask = NodeMask::new(total_nodes);
            let mut accepted_rows = 0u64;
            for (xi, &r_u32) in b.node_rows.iter().enumerate() {
                let rows_ok =
                    ctx.count_run_accepted(seg, r_u32 as usize, q.dedup, &mut examined, check)?;
                if rows_ok > 0 {
                    mask.set(xi as u32);
                    accepted_rows += rows_ok;
                }
            }
            (mask, accepted_rows, 0)
        }
    };
    let mask_bytes = mask_bytes.saturating_add(held_bytes);
    visit_live(ctx, live, check, |_, x, rows| {
        mask.set(x);
        accepted_rows += rows;
        Ok(())
    })?;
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

/// Searches whose expected row reads per deletion fall below this probe the delta for
/// each row they read instead of hashing every deletion of the predicate first. A probe
/// descends the delta's tree, so it costs several hash lookups, and a search of `ef`
/// visits at most about `2 * m * ef` nodes per round.
const PROBE_READS_PER_NODE: usize = 2;

/// The snapshot's deleted quads of one predicate.
///
/// A path that reads many base rows (an exact scan, the candidate rows of bound
/// subjects, a mask built by scanning every node) hashes them once with
/// [`Tombstones::materialize`]. An HNSW search reads only the rows of the nodes it
/// visits and of the deleted pairs, so when the predicate has many more deletions than
/// that it probes the delta directly and never builds the set.
struct Tombstones<'a> {
    del: &'a KeySet,
    pred: u64,
    /// the predicate's deleted quads (the delta's keys are unique)
    count: usize,
    set: OnceLock<FxHashSet<[u64; 3]>>,
    probe_only: bool,
}

impl<'a> Tombstones<'a> {
    fn new(del: &'a KeySet, pred: u64, count: usize) -> Self {
        Tombstones {
            del,
            pred,
            count,
            set: OnceLock::new(),
            probe_only: false,
        }
    }

    #[inline]
    fn contains(&self, k: &[u64; 3]) -> bool {
        if self.count == 0 {
            return false;
        }
        match self.set.get() {
            Some(set) => set.contains(k),
            None => self.del.contains(&[self.pred, k[0], k[1], k[2]]),
        }
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn materialized(&self) -> bool {
        self.count == 0 || self.set.get().is_some()
    }

    /// Bytes of the hash set (0 while the delta is probed).
    fn bytes(&self) -> u64 {
        self.set.get().map_or(0, |s| {
            table_bytes(s.capacity(), size_of::<[u64; 3]>()) as u64
        })
    }

    /// Whether an HNSW search of `b` should probe rather than hash the deletions: it
    /// reads far fewer rows than there are deletions.
    fn should_probe(&self, b: &Built, q: &Search<'_>, h: super::config::HnswConfig) -> bool {
        if self.count == 0 || q.subjects.is_some() {
            return false;
        }
        let m = b.graph.as_ref().map_or(16, |g| g.m.max(1));
        let ef = q.mode.ef.unwrap_or(h.ef_search).max(q.k);
        self.count
            > ef.saturating_mul(m)
                .saturating_mul(2 * PROBE_READS_PER_NODE)
    }

    /// Hash the deletions (once), admitting `base` plus the set before and after it is
    /// built. Returns the bytes this call added (0 when they were already hashed, or
    /// there are none).
    fn materialize(
        &self,
        base: u64,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<u64> {
        if self.probe_only || self.materialized() {
            return Ok(0);
        }
        let est = table_bytes(table_capacity(self.count), size_of::<[u64; 3]>()) as u64;
        admit(base.saturating_add(est))?;
        let mut set: FxHashSet<[u64; 3]> = FxHashSet::default();
        set.reserve(self.count);
        let lo = [self.pred, 0, 0, 0];
        let hi = [self.pred, u64::MAX, u64::MAX, u64::MAX];
        for (i, k) in self.del.range(lo..=hi).enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            set.insert([k[1], k[2], k[3]]);
        }
        let bytes = table_bytes(set.capacity(), size_of::<[u64; 3]>()) as u64;
        admit(base.saturating_add(bytes))?;
        let _ = self.set.set(set);
        Ok(bytes)
    }

    /// Deleted quads in a graph `graph` accepts.
    fn count_in_graph(
        &self,
        graph: &dyn Fn(u64) -> bool,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<u64> {
        if self.count == 0 {
            return Ok(0);
        }
        let lo = [self.pred, 0, 0, 0];
        let hi = [self.pred, u64::MAX, u64::MAX, u64::MAX];
        let mut n = 0u64;
        for (i, k) in self.del.range(lo..=hi).enumerate() {
            if i & 4095 == 4095 {
                check()?;
            }
            if graph(k[3]) {
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Snapshots with more than one deletion in an accepted graph per this many frozen
/// nodes build a graph-filter mask by scanning every node: applying one deletion to a
/// cached membership searches the node map and rereads the node's rows.
const MEMBERSHIP_DELETE_RATIO: usize = 16;

/// The frozen node of pair `(s, o)`: the segment is in PSO order, so the first rows of
/// the nodes are ordered by pair.
fn frozen_node_of(seg: &Segment, node_rows: &[u32], s: u64, o: u64) -> Option<u32> {
    let pair = |r: u32| {
        let [rs, ro, _] = seg.ids[r as usize];
        (rs, ro)
    };
    let i = node_rows.partition_point(|&r| pair(r) < (s, o));
    (i < node_rows.len() && pair(node_rows[i]) == (s, o)).then_some(i as u32)
}

/// The graph-filter mask of an HNSW search from the build's cached frozen-node
/// membership for the search's graph scope, built and handed back through `fill` (for
/// the caller to keep once it releases the live layer) when the scope is not cached.
///
/// The cached membership ignores deletions, so it holds for every snapshot of the
/// generation. On a copy of it, the search clears each frozen node whose accepted rows
/// its own snapshot deleted, rereading the rows of the deleted pairs only: a node stands
/// for its pair's rows in every graph and stays accepted while any accepted row of it
/// survives. Live nodes are added by the caller. Returns the mask, the accepted rows
/// (nodes when deduplicating) and the bytes of a membership built here, or `None` when
/// the scope cannot be cached, the snapshot has too many deletions, or the query budget
/// refuses a new membership: the caller then scans every node.
#[allow(clippy::too_many_arguments)]
fn membership_mask(
    ctx: &Ctx<'_>,
    b: &Built,
    seg: &Segment,
    total_nodes: usize,
    deleted_in_graph: u64,
    base_bytes: u64,
    examined: &mut usize,
    check: &(dyn Fn() -> Result<()> + Sync),
    admit: &mut dyn FnMut(u64) -> Result<()>,
    fill: &mut Option<Arc<FrozenMembership>>,
) -> Result<Option<(NodeMask, u64, u64)>> {
    let q = ctx.q;
    let frozen_nodes = b.graph.as_ref().map_or(0, |g| g.nodes);
    if frozen_nodes == 0
        || b.node_rows.len() != frozen_nodes
        || b.graph_rows.len() > MAX_MEMBERSHIP_GRAPHS
        || (deleted_in_graph as usize).saturating_mul(MEMBERSHIP_DELETE_RATIO) > frozen_nodes
    {
        return Ok(None);
    }
    let words = b.graph_rows.len().div_ceil(64);
    let scope_bytes = (words as u64).saturating_mul(size_of::<u64>() as u64);
    admit(base_bytes.saturating_add(scope_bytes))?;
    let mut scope = vec![0u64; words];
    for (i, &(gid, _)) in b.graph_rows.iter().enumerate() {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
        if (q.graph)(gid) {
            scope[i >> 6] |= 1u64 << (i & 63);
        }
    }
    let poll = |examined: &mut usize| -> Result<()> {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
        Ok(())
    };
    let (frozen, held) = match b.membership.get(&scope) {
        Some(m) => (m, 0),
        None => {
            let frozen_bytes = NodeMask::bytes_for(frozen_nodes)
                .unwrap_or(u64::MAX)
                .saturating_add(scope_bytes)
                .saturating_add(size_of::<FrozenMembership>() as u64);
            match admit(base_bytes.saturating_add(frozen_bytes)) {
                Ok(()) => {}
                Err(Error::BudgetExceeded(_)) => return Ok(None),
                Err(e) => return Err(e),
            }
            let mut mask = NodeMask::new(frozen_nodes);
            let mut rows = 0u64;
            if let Some(plan) = SparseGraphs::plan(ctx, seg, check)? {
                for &g in &plan.graphs[..plan.len] {
                    ctx.graph_rows(seg, g, check, |i| {
                        let [s, o, _] = seg.ids[i];
                        if let Some(x) = frozen_node_of(seg, &b.node_rows, s, o) {
                            mask.set(x);
                            rows += 1;
                        }
                        Ok(())
                    })?;
                }
            } else {
                for (xi, &r) in b.node_rows.iter().enumerate() {
                    let [s, o, _] = seg.ids[r as usize];
                    let mut i = r as usize;
                    let mut n = 0u64;
                    while i < seg.rows() && seg.ids[i][0] == s && seg.ids[i][1] == o {
                        poll(examined)?;
                        if (q.graph)(seg.ids[i][2]) {
                            n += 1;
                        }
                        i += 1;
                    }
                    if n > 0 {
                        mask.set(xi as u32);
                        rows += n;
                    }
                }
            }
            b.membership.note_build();
            let mut m = Arc::new(FrozenMembership {
                lease: None,
                scope: scope.into_boxed_slice(),
                mask,
                rows,
            });
            let held = m.bytes();
            if let Ok(lease) = ctx.snap.cache.retained.reserve(held) {
                Arc::get_mut(&mut m).expect("new membership").lease = lease;
                *fill = Some(m.clone());
            }
            (m, held)
        }
    };
    let mut mask = NodeMask::with_prefix(total_nodes, &frozen.mask);
    let mut accepted = if q.dedup {
        frozen.mask.count() as u64
    } else {
        frozen.rows
    };
    if !ctx.deleted.is_empty() {
        let lo = [q.pred, 0, 0, 0];
        let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
        let mut prev: Option<(u64, u64)> = None;
        for k in ctx.deleted.del.range(lo..=hi) {
            poll(examined)?;
            let pair = (k[1], k[2]);
            // Deletions in excluded graphs leave a node's accepted rows as they are.
            if prev == Some(pair) || !(q.graph)(k[3]) {
                continue;
            }
            prev = Some(pair);
            let Some(x) = frozen_node_of(seg, &b.node_rows, pair.0, pair.1) else {
                continue;
            };
            if !frozen.mask.get(x) {
                continue;
            }
            let r = b.node_rows[x as usize] as usize;
            let mut before = 0u64;
            let mut i = r;
            while i < seg.rows() && seg.ids[i][0] == pair.0 && seg.ids[i][1] == pair.1 {
                poll(examined)?;
                if (q.graph)(seg.ids[i][2]) {
                    before += 1;
                    if q.dedup {
                        break;
                    }
                }
                i += 1;
            }
            let after = ctx.count_run_accepted(seg, r, q.dedup, examined, check)?;
            accepted = accepted.saturating_sub(before).saturating_add(after);
            if after == 0 {
                mask.unset(x);
            }
        }
    }
    Ok(Some((mask, accepted, held)))
}

struct Ctx<'a> {
    snap: &'a Snapshot,
    q: &'a Search<'a>,
    qnorm: f32,
    deleted: &'a Tombstones<'a>,
}

/// The selected GSPO ranges fit on the stack. Count all predicates in
/// these graphs before choosing the seek path, since unrelated predicates
/// must also be read. Broad filters retain the contiguous PSO scan.
#[derive(Default)]
struct SparseGraphs {
    graphs: [u64; 8],
    len: usize,
    rows: usize,
}

impl SparseGraphs {
    fn plan(ctx: &Ctx<'_>, seg: &Segment, check: &dyn Fn() -> Result<()>) -> Result<Option<Self>> {
        if seg.graphs.len() <= 1 {
            return Ok(None);
        }
        let mut plan = Self::default();
        for (i, &g) in seg.graphs.iter().enumerate() {
            if i % 1024 == 1023 {
                check()?;
            }
            if (ctx.q.graph)(g) {
                if plan.len == plan.graphs.len() {
                    return Ok(None);
                }
                plan.graphs[plan.len] = g;
                plan.len += 1;
            }
        }
        if plan.len == seg.graphs.len() {
            return Ok(None);
        }
        for &g in &plan.graphs[..plan.len] {
            let rows = ctx.snap.perm(Perm::Gspo).count(&ctx.snap.cache, &[g])?;
            if rows > (seg.rows() / 8 - plan.rows) as u64 {
                return Ok(None);
            }
            plan.rows += rows as usize;
        }
        Ok(Some(plan))
    }
}

impl Ctx<'_> {
    /// Visit packed rows in one graph, ordered by subject then object.
    /// The caller decides whether to apply snapshot deletions or build a
    /// reusable membership mask of the frozen generation.
    fn graph_rows(
        &self,
        seg: &Segment,
        g: u64,
        check: &dyn Fn() -> Result<()>,
        mut visit: impl FnMut(usize) -> Result<()>,
    ) -> Result<()> {
        let mut lo = 0;
        self.snap
            .perm(Perm::Gspo)
            .for_each_range(&self.snap.cache, &[g], |block, start, end| {
                check()?;
                for j in start..end {
                    if (j - start) % 1024 == 1023 {
                        check()?;
                    }
                    let [_, s, p, o] = block.key(j);
                    if p != self.q.pred {
                        continue;
                    }
                    lo = gallop_segment_subject(&seg.ids, lo, s);
                    let key = [s, o, g];
                    lo += seg.ids[lo..].partition_point(|id| *id < key);
                    if seg.ids.get(lo) == Some(&key) {
                        visit(lo)?;
                    }
                }
                Ok(())
            })
    }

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

    /// Count accepted delta rows of live node `x`, polling `check` by live nodes and delta
    /// rows examined (including excluded graphs and empty delta ranges on older snapshots).
    fn count_live_accepted(
        &self,
        live: &LiveState,
        x: u32,
        dedup: bool,
        examined: &mut usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<u64> {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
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

    /// Visit accepted graph IDs of live node `x`, polling `check` by live nodes and delta
    /// rows examined. Stops early if `f` returns `Ok(false)`.
    fn for_each_live_accepted(
        &self,
        live: &LiveState,
        x: u32,
        examined: &mut usize,
        check: &dyn Fn() -> Result<()>,
        mut f: impl FnMut(u64) -> Result<bool>,
    ) -> Result<()> {
        if *examined & 4095 == 4095 {
            check()?;
        }
        *examined += 1;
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
        let n = seg.rows();
        if let Some(plan) = SparseGraphs::plan(self, seg, check)? {
            // A graph's kth distinct winner dominates any discarded row
            // even after the same key appears in another graph. Keep at most
            // k local winners and merge with the same total order as PSO.
            let mut candidates = Vec::new();
            check()?;
            for &g in &plan.graphs[..plan.len] {
                let held = hit_bytes(&candidates);
                let mut top = BoundedTopK::new(q.metric, q.k.min(plan.rows));
                let mut run: Option<Hit> = None;
                let mut push =
                    |hit| top.push_charged(hit, &mut |bytes| admit(held.saturating_add(bytes)));
                self.graph_rows(seg, g, check, |i| {
                    if self.deleted.contains(&seg.ids[i]) {
                        return Ok(());
                    }
                    info.scored += 1;
                    let Some(hit) = self.hit(seg, i) else {
                        return Ok(());
                    };
                    if q.distinct_subject {
                        if let Some(prev) = run {
                            if prev.s != hit.s {
                                push(prev)?;
                            } else if !better(q.metric, &hit, &prev).is_lt() {
                                return Ok(());
                            }
                        }
                        run = Some(hit);
                    } else {
                        push(hit)?;
                    }
                    Ok(())
                })?;
                if let Some(hit) = run {
                    push(hit)?;
                }
                let hits = top.into_hits();
                if candidates.is_empty() {
                    candidates = hits;
                } else if !hits.is_empty() {
                    let total = candidates
                        .len()
                        .checked_add(hits.len())
                        .ok_or_else(|| Error::invalid("too many vector winners"))?;
                    admit(
                        held.saturating_add(hit_bytes(&hits))
                            .saturating_add(BoundedTopK::bytes_for(total).unwrap_or(u64::MAX)),
                    )?;
                    candidates.reserve_exact(hits.len());
                    candidates.extend(hits);
                }
            }
            return Ok(candidates);
        }
        // Bound simultaneous partitions and their merge by worker count,
        // independent of the number of rows in the segment.
        let keep = q.k.saturating_add(2).min(n);
        let chunk = n
            .div_ceil(rayon::current_num_threads().clamp(2, 16))
            .max(8192);
        let count = n.div_ceil(chunk);
        let part_cap = keep.saturating_mul(2).min(chunk).min(n);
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
                    if best.len() >= keep.saturating_mul(2) {
                        best.select_nth_unstable_by(keep - 1, |a, b| better(q.metric, a, b));
                        best.truncate(keep);
                    }
                };
                let mut offer = |h: Hit| {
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
                };
                // Collect only eligible rows, after deduplication. Feed scores
                // back in PSO order so subject runs and ties are unchanged.
                let mut batch = [0usize; 4];
                let mut len = 0;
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
                    batch[len] = i;
                    len += 1;
                    if len == batch.len() {
                        let scores = super::score_four(
                            q.metric,
                            q.query,
                            self.qnorm,
                            batch.map(|j| seg.row(j)),
                            batch.map(|j| seg.norms[j]),
                        );
                        for (j, score) in batch.into_iter().zip(scores) {
                            if let Some(score) = score {
                                let [s, o, g] = seg.ids[j];
                                offer(Hit { s, o, g, score });
                            }
                        }
                        len = 0;
                    }
                }
                for &i in &batch[..len] {
                    if let Some(h) = self.hit(seg, i) {
                        offer(h);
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
    /// bounded size-`k` heap per chunk (no unbounded `Vec<Hit>`). Empty and single-window
    /// queries allocate no chunk-window vector, parallel queries admit window storage plus
    /// merge headroom before allocating, and tight budgets fall back to serial dynamic
    /// growth charged per hit.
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

        // Fast zero-allocation overall range check so unmatched multi-chunk queries
        // allocate and admit zero bytes.
        let overall_lo = seg.ids.partition_point(|r| r[0] < subjects[0]);
        if overall_lo >= seg.rows() || seg.ids[overall_lo][0] > subjects[subjects.len() - 1] {
            check()?;
            return Ok(Vec::new());
        }
        let overall_hi = overall_lo
            + seg.ids[overall_lo..].partition_point(|r| r[0] <= subjects[subjects.len() - 1]);
        if overall_lo == overall_hi {
            check()?;
            return Ok(Vec::new());
        }

        // Helper for single-threaded charged dynamic growth with zero planner scratch
        // allocation (used for single-chunk queries and as a low-memory fallback).
        let run_serial_charged = |slice: &[u64],
                                  seg_lo: usize,
                                  seg_hi: usize,
                                  info: &mut SearchInfo,
                                  admit: &mut dyn FnMut(u64) -> Result<()>|
         -> Result<Vec<Hit>> {
            check()?;
            let mut top = BoundedTopK::new(q.metric, q.k.min(seg_hi - seg_lo));
            let window = &seg.ids[seg_lo..seg_hi];
            let mut pos = 0usize;
            let mut prev_s: Option<u64> = None;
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
                    let row_idx = seg_lo + pos;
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
            info.scored += scored;
            Ok(top.into_hits())
        };

        let threads = rayon::current_num_threads();
        if subjects.len() <= 2048 || threads <= 1 {
            return run_serial_charged(subjects, overall_lo, overall_hi, info, admit);
        }

        let target_chunks = (threads * 4).max(1);
        let chunk_size = subjects.len().div_ceil(target_chunks).max(2048);
        let count = subjects.len().div_ceil(chunk_size);

        #[derive(Clone, Copy)]
        struct ChunkWindow {
            start: usize,
            end: usize,
            seg_lo: usize,
            seg_hi: usize,
            cap: usize,
        }
        let chunk_window = |c: usize| -> Option<ChunkWindow> {
            let start = c * chunk_size;
            let end = (start + chunk_size).min(subjects.len());
            let slice = &subjects[start..end];
            let seg_lo =
                overall_lo + seg.ids[overall_lo..overall_hi].partition_point(|r| r[0] < slice[0]);
            if seg_lo >= overall_hi {
                return None;
            }
            let last_s = slice[slice.len() - 1];
            if seg.ids[seg_lo][0] > last_s {
                return None;
            }
            let seg_hi = seg_lo + seg.ids[seg_lo..overall_hi].partition_point(|r| r[0] <= last_s);
            if seg_lo == seg_hi {
                return None;
            }
            let mut cap = q.k.min(seg_hi - seg_lo);
            if q.distinct_subject {
                cap = cap.min(end - start);
            }
            Some(ChunkWindow {
                start,
                end,
                seg_lo,
                seg_hi,
                cap,
            })
        };

        // Pass 1 (zero heap allocation): count non-empty chunk windows and sum their
        // parallel + merge memory footprint before allocating `windows`.
        let mut non_empty = 0usize;
        let mut only_window = None;
        let mut parts_bytes = 0u64;
        let mut total_cap = 0usize;
        for c in 0..count {
            if c & 4095 == 4095 {
                check()?;
            }
            if let Some(w) = chunk_window(c) {
                non_empty += 1;
                if non_empty == 1 {
                    only_window = Some(w);
                }
                parts_bytes = parts_bytes
                    .saturating_add(size_of::<Result<(Vec<Hit>, u64)>>() as u64)
                    .saturating_add(BoundedTopK::bytes_for(w.cap).unwrap_or(u64::MAX));
                total_cap = total_cap.saturating_add(w.cap);
            }
        }
        if non_empty == 0 {
            check()?;
            return Ok(Vec::new());
        }
        if non_empty == 1 {
            let w = only_window.expect("counted one window");
            return run_serial_charged(&subjects[w.start..w.end], w.seg_lo, w.seg_hi, info, admit);
        }

        let windows_bytes = (non_empty as u64).saturating_mul(size_of::<ChunkWindow>() as u64);
        let merged_limit = q.k.min(total_cap).min(overall_hi - overall_lo);
        let merge_peak_bytes = BoundedTopK::peak_growth_bytes(merged_limit).unwrap_or(u64::MAX);
        let parallel_peak = windows_bytes
            .saturating_add(parts_bytes)
            .max(parts_bytes.saturating_add(merge_peak_bytes));
        match admit(parallel_peak) {
            Ok(()) => {}
            Err(Error::BudgetExceeded(_)) => {
                // Tight budget cannot fit parallel chunk buffers plus merge headroom:
                // fall back to serial dynamic growth without allocating `windows`.
                return run_serial_charged(subjects, overall_lo, overall_hi, info, admit);
            }
            Err(e) => return Err(e),
        }

        let mut windows = Vec::with_capacity(non_empty);
        for c in 0..count {
            if let Some(w) = chunk_window(c) {
                windows.push(w);
            }
        }

        let parts: Vec<Result<(Vec<Hit>, u64)>> = windows
            .par_iter()
            .map(|w| {
                check()?;
                let slice = &subjects[w.start..w.end];
                let window = &seg.ids[w.seg_lo..w.seg_hi];
                // Pre-reserve exact admitted capacity `w.cap` so concurrent workers never
                // overlap old + new buffers via reallocation.
                let mut top = BoundedTopK::with_capacity(q.metric, w.cap);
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
        drop(windows);

        let actual_parts_bytes: u64 = (parts.capacity() as u64)
            .saturating_mul(size_of::<Result<(Vec<Hit>, u64)>>() as u64)
            .saturating_add(
                parts
                    .iter()
                    .map(|p| p.as_ref().map_or(0, |(h, _)| hit_bytes(h)))
                    .sum::<u64>(),
            );
        let mut merged = BoundedTopK::new(q.metric, merged_limit);
        let mut scored_parallel = 0u64;
        let mut merge_exceeded = false;
        'merge: for p in parts {
            let (hits, n) = p?;
            scored_parallel += n;
            for (i, h) in hits.into_iter().enumerate() {
                if i % 1024 == 1023 {
                    check()?;
                }
                match merged.push_charged(h, &mut |b| admit(actual_parts_bytes.saturating_add(b))) {
                    Ok(()) => {}
                    Err(Error::BudgetExceeded(_)) => {
                        merge_exceeded = true;
                        break 'merge;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if merge_exceeded {
            // `parts` was dropped when exiting `'merge`; release `merged` too before
            // retrying in serial mode so no parallel buffers remain resident.
            drop(merged);
            return run_serial_charged(subjects, overall_lo, overall_hi, info, admit);
        }
        info.scored += scored_parallel;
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
        let mut quant_q_bytes = quant.map_or(0, |qt| qt.query_bytes(seg.dim, q.metric));
        if quant_q_bytes > 0 {
            admit(quant_q_bytes)?;
        }
        let quant_query = quant.and_then(|qt| qt.prepare_query(q.query, self.qnorm));
        let use_quant = quant_query.is_some();
        if !use_quant {
            quant_q_bytes = 0;
        }
        let bq_sq8 = quant.and_then(|qt| qt.bq_sq8_rescore());
        let bq_sq8_query = bq_sq8.and_then(|sq8| sq8.prepare_query(q.query, self.qnorm));
        let dist = |x: u32| {
            if x < base {
                if let (Some(qt), Some(qq)) = (quant, quant_query.as_ref()) {
                    let d = qt.dist(x, qq);
                    if d.is_finite() {
                        return d;
                    }
                }
                let r = nodes[x as usize] as usize;
                graph_dist(q.metric, q.query, self.qnorm, seg.row(r), seg.norms[r])
            } else {
                let (v, n) = live.vector(x);
                if let (Some(qt), Some(qq)) = (quant, quant_query.as_ref()) {
                    let d = qt.dist_live(q.metric, q.query, self.qnorm, v, n, qq);
                    if d.is_finite() {
                        return d;
                    }
                }
                graph_dist(q.metric, q.query, self.qnorm, v, n)
            }
        };
        let prefetch = |x: u32| {
            if x < base {
                if use_quant && let Some(qt) = quant {
                    qt.prefetch(x);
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
        let accept_examined = std::cell::Cell::new(0usize);
        let accept = |x: u32| -> Result<bool> {
            if let Some(mask) = plan.mask.as_ref() {
                Ok(mask.get(x))
            } else {
                let mut examined = accept_examined.get();
                let res = if x < base {
                    let r = nodes[x as usize] as usize;
                    self.count_run_accepted(seg, r, true, &mut examined, check)
                } else {
                    self.count_live_accepted(live, x, true, &mut examined, check)
                };
                accept_examined.set(examined);
                Ok(res? > 0)
            }
        };
        let accepted = if plan.mask.is_some() {
            plan.accepted_rows
        } else {
            plan.accepted_rows.saturating_add(covered)
        };
        let max_ef = super::config::MAX_EF.max(q.k.saturating_mul(8));
        let mut retry = hnsw::Retry::default();
        let mut ef = plan.ef;
        loop {
            check()?;
            let search_ef = match quant.filter(|_| use_quant) {
                Some(qt) => qt.search_ef(ef, q.k, max_ef, b.config.quantization.rerank_k()),
                None => ef,
            };
            let batch = |ids: &[u32]| match (quant, quant_query.as_ref()) {
                (
                    Some(super::quant::QuantTable::Pq(p)),
                    Some(super::quant::QuantQuery::Pq(query)),
                ) => p.batch(query, ids),
                _ => None,
            };
            let mut found = hnsw::search_retry(
                &view,
                &dist,
                matches!(quant, Some(super::quant::QuantTable::Pq(p)) if p.bits()==4)
                    .then_some(&batch),
                &prefetch,
                search_ef,
                &accept,
                plan.mask.as_ref(),
                g.m,
                (2 * g.m).max(64),
                check,
                &mut |bytes| admit(quant_q_bytes.saturating_add(bytes)),
                &mut retry,
            )?;
            // Optional intermediate SQ8 rescoring stage for BQ: narrow the oversampled
            // Hamming candidate pool using fast SQ8 distances before exact f32 scoring.
            if let (Some(sq8), Some(sq8_q)) = (bq_sq8, bq_sq8_query.as_ref()) {
                let keep = ef.max(q.k.saturating_mul(2));
                if found.len() > keep {
                    for (i, (d, x)) in found.iter_mut().enumerate() {
                        if i % 256 == 0 {
                            check()?;
                        }
                        *d = if *x < base {
                            let sd = sq8.dist(*x, sq8_q);
                            if sd.is_finite() {
                                sd
                            } else {
                                let r = nodes[*x as usize] as usize;
                                graph_dist(q.metric, q.query, self.qnorm, seg.row(r), seg.norms[r])
                            }
                        } else {
                            let (v, n) = live.vector(*x);
                            graph_dist(q.metric, q.query, self.qnorm, v, n)
                        };
                    }
                    sparkles_budget::sort_checked_by(&mut found, check, |a, b| {
                        Ok(a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
                    })?;
                    found.truncate(keep);
                }
            }
            let found_bytes = (found.capacity() as u64)
                .saturating_mul(size_of::<(f32, u32)>() as u64)
                .saturating_add(quant_q_bytes)
                .saturating_add(retry.bytes());
            let raw_len = if seg.data.cold() { seg.dim } else { 0 };
            let found_bytes = found_bytes.saturating_add((raw_len as u64).saturating_mul(4));
            let mut stage_admit = |bytes: u64| admit(found_bytes.saturating_add(bytes));
            stage_admit(0)?;
            let mut raw = vec![0.0; raw_len];
            let mut rerank = |i: usize| -> Result<Option<Hit>> {
                if raw_len == 0 {
                    return Ok(self.hit(seg, i));
                }
                check()?;
                let row = seg.data.read_row(i * seg.dim, seg.dim, &mut raw)?;
                let [s, o, g] = seg.ids[i];
                Ok(
                    score(q.metric, q.query, self.qnorm, row, seg.norms[i]).map(|score| Hit {
                        s,
                        o,
                        g,
                        score,
                    }),
                )
            };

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
                            if let Some(hit) = rerank(i)? {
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
                            if let Some(hit) = rerank(i)? {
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
                for (i, hit) in hits.iter().enumerate() {
                    if i % 1024 == 1023 {
                        check()?;
                    }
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
                for (i, hit) in hits.iter().enumerate() {
                    if i % 1024 == 1023 {
                        check()?;
                    }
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
            if ef >= max_ef || ef >= g.nodes.saturating_add(live.nodes()) {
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
            .load_base(&[Source::from_bytes(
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
        snap.generation.vectors.clear_result_cache();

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

    #[test]
    fn unmasked_acceptance_and_graph_planner_cancellation_gaps() {
        // 1) Unmasked HNSW traversal with successive sub-4,096-row live runs:
        // All frozen nodes live in `<urn:g:base>`, so `graph == base_g` passes
        // `all_graphs_accepted` and runs UNMASKED HNSW (`plan.mask == None`).
        // Adding 6 live nodes near the query, each with 1,000 copies in excluded graphs
        // (< 4,096 per node, 6,000 total), must poll cancellation via the shared
        // acceptance row counter instead of resetting per node.
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::new();
        for i in 0..120usize {
            let ang = (i as f32) * 0.05;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.2, 0.0]);
            nq.push_str(&format!(
                "<urn:u:{i:04}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:base> .\n"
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

        let snap0 = store.snapshot();
        let pred = snap0.lookup_iri("urn:emb").unwrap().0;
        let base_g = snap0.lookup_iri("urn:g:base").unwrap().0;
        let only_base = |g: u64| g == base_g;

        let base_polls = AtomicUsize::new(0);
        let (_, info0) = search(
            &snap0,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_base,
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
        assert_eq!(info0.method, "hnsw");
        let polls_before_live = base_polls.load(Ordering::Relaxed);

        // Insert 6 live nodes very close to `[1, 0, 0, 0]`, each with 1,000 excluded-graph
        // copies (< 4,096 per node, 6,000 combined).
        let mut live_nq = String::new();
        for j in 0..6usize {
            let v = [1.0, (j as f32) * 1e-3, 0.0, 0.0];
            let lit = crate::vector::canonical(&v);
            for r in 0..1_000usize {
                live_nq.push_str(&format!(
                    "<urn:ulive:{j}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:ex:{j}:{r:04}> .\n"
                ));
            }
        }
        store
            .load(&[Source::from_bytes(
                live_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        assert!(store.wait_vector_catch_up(std::time::Duration::from_secs(30)));

        let snap1 = store.snapshot();
        let live_polls = AtomicUsize::new(0);
        let (_, info1) = search(
            &snap1,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_base,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                live_polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(info1.method, "hnsw");
        let polls_with_live = live_polls.load(Ordering::Relaxed);
        assert!(
            polls_with_live > polls_before_live,
            "shared acceptance counter must poll across successive sub-4096 live runs: before={polls_before_live}, after={polls_with_live}"
        );
        // Cancelling on the newly added acceptance poll aborts the unmasked search.
        let cancel_at = polls_with_live - 1;
        let polls = AtomicUsize::new(0);
        let err = search(
            &snap1,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_base,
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

        // 2) Graph-only mask build on a retained older snapshot seeing 5,000 live nodes
        // whose delta ranges are empty in the old snapshot must still poll cancellation.
        let store2 = Store::in_memory(StoreOptions::default());
        store2.sequential_vector_builds(true);
        let mut nq2 = String::new();
        for i in 0..200usize {
            let ang = (i as f32) * 0.03;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.1, 0.0]);
            let g = if i < 100 { "keep" } else { "drop" };
            nq2.push_str(&format!(
                "<urn:e2:{i:04}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:{g}> .\n"
            ));
        }
        store2
            .load(&[Source::from_bytes(
                nq2.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store2.compact().unwrap();
        let cfg2 = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 4,
                ef_construction: 16,
                ef_search: 16,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", 4)
        };
        store2.create_vector_index("emb", cfg2).unwrap();
        assert_eq!(store2.wait_vector_index("emb").unwrap().state, "ready");
        // Retain snapshot BEFORE inserting 5,000 live vectors.
        let retained_snap = store2.snapshot();
        let pred2 = retained_snap.lookup_iri("urn:emb").unwrap().0;
        let keep_g2 = retained_snap.lookup_iri("urn:g:keep").unwrap().0;
        let only_keep2 = |g: u64| g == keep_g2;

        let mut future_nq = String::new();
        for i in 0..5_000usize {
            let ang = (i as f32) * 0.001 + 0.1;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.2, 0.0]);
            future_nq.push_str(&format!(
                "<urn:fut:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:keep> .\n"
            ));
        }
        store2
            .load(&[Source::from_bytes(
                future_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        assert!(store2.wait_vector_catch_up(std::time::Duration::from_secs(30)));

        // The graph mask has only 200 frozen nodes. Poll when entering
        // the live phase, even though the snapshot predates all 5,000
        // live nodes and its delta seek finds no rows to visit.
        let built2 = retained_snap
            .generation
            .vectors
            .built("emb")
            .expect("built index");
        let live2 = built2.live.read();
        assert_eq!(live2.nodes(), 5_000);
        let q_retained = Search {
            pred: pred2,
            query: &[1.0, 0.0, 0.0, 0.0],
            k: 5,
            metric: Metric::Cosine,
            graph: &only_keep2,
            dedup: false,
            distinct_subject: false,
            subjects: None,
            mode: SearchMode::default(),
        };
        let empty_del = KeySet::new();
        let empty_deleted = Tombstones::new(&empty_del, q_retained.pred, 0);
        let ctx_retained = Ctx {
            snap: &retained_snap,
            q: &q_retained,
            qnorm: norm(q_retained.query),
            deleted: &empty_deleted,
        };
        let empty_live_polls = AtomicUsize::new(0);
        let err = plan_ann(
            &ctx_retained,
            &built2,
            &built2.segment,
            &live2,
            built2.config.hnsw.unwrap(),
            0,
            &|| {
                empty_live_polls.fetch_add(1, Ordering::Relaxed);
                Err(Error::Cancelled)
            },
            &mut |_| Ok(()),
            &mut None,
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert_eq!(empty_live_polls.load(Ordering::Relaxed), 1);
        drop(live2);

        // 3) Graph-directory enumeration with > 4,096 distinct graphs polls cancellation
        // before mask admission or traversal begins.
        let store3 = Store::in_memory(StoreOptions::default());
        store3.sequential_vector_builds(true);
        let mut nq3 = String::new();
        for i in 0..4_200usize {
            let ang = (i as f32) * 0.001 + 0.05;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.3, 0.0]);
            nq3.push_str(&format!(
                "<urn:gd:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:dir:{i:05}> .\n"
            ));
        }
        store3
            .load(&[Source::from_bytes(
                nq3.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store3.compact().unwrap();
        let cfg3 = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 4,
                ef_construction: 16,
                ef_search: 16,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", 4)
        };
        store3.create_vector_index("emb", cfg3).unwrap();
        assert_eq!(store3.wait_vector_index("emb").unwrap().state, "ready");
        let snap3 = store3.snapshot();
        let pred3 = snap3.lookup_iri("urn:emb").unwrap().0;
        let g0 = snap3.lookup_iri("urn:g:dir:00000").unwrap().0;
        let only_g0 = |g: u64| g == g0;
        let dir_polls = AtomicUsize::new(0);
        let mut admitted_nonzero = false;
        let err = search_with_admit(
            &snap3,
            &Search {
                pred: pred3,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 5,
                metric: Metric::Cosine,
                graph: &only_g0,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| {
                dir_polls.fetch_add(1, Ordering::Relaxed);
                Err(Error::Cancelled)
            },
            &mut |b| {
                if b > 0 {
                    admitted_nonzero = true;
                }
                Ok(())
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert_eq!(dir_polls.load(Ordering::Relaxed), 1);
        assert!(
            !admitted_nonzero,
            "graph-directory poll must fire before mask or scan admission"
        );
    }

    #[test]
    fn parallel_subjects_window_admission_and_merge_fallback() {
        // Build 4,096 subjects (two 2,048-row chunks when parallelized) with distinct scores.
        let store = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        for i in 0..4_096usize {
            let ang = (i as f32) * 0.0005 + 0.01;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.0, 0.0]);
            nq.push_str(&format!(
                "<urn:ps:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let mut ids: Vec<u64> = (0..4_096)
            .map(|i| snap.lookup_iri(&format!("urn:ps:{i:05}")).unwrap().0)
            .collect();
        ids.sort_unstable();
        let all_graphs = |_: u64| true;

        // 1) Multi-chunk (> 2048) unmatched subjects under a 0-byte budget allocates no
        // chunk-window storage and admits 0 bytes.
        let unmatched: Vec<u64> = (0..5_000u64).map(|i| u64::MAX - 10_000 + i).collect();
        let mut peak_zero = 0u64;
        let (hits, info) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 2_048,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&unmatched),
                mode: SearchMode {
                    exact: true,
                    ef: None,
                },
            },
            &|| Ok(()),
            &mut |b| {
                peak_zero = peak_zero.max(b);
                if b > 0 {
                    Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: 0,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert!(hits.is_empty());
        assert_eq!((info.method, peak_zero), ("candidates", 0));

        // Unlimited baseline for k = 2,048 across all 4,096 subjects.
        let q_2048 = Search {
            pred,
            query: &[1.0, 0.0, 0.0, 0.0],
            k: 2_048,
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
        let (expected, expected_info) = search(&snap, &q_2048, &|| Ok(())).unwrap();
        assert_eq!((expected.len(), expected_info.scored), (2_048, 4_096));

        // Verify pre-reserved worker heap never reallocates while filling past `cap`.
        let mut worker_heap = BoundedTopK::with_capacity(Metric::Cosine, 2_048);
        assert_eq!(
            worker_heap.bytes(),
            BoundedTopK::bytes_for(2_048).unwrap(),
            "with_capacity must reserve exact admitted capacity up front"
        );
        for i in 0..4_096u64 {
            worker_heap.push(Hit {
                s: i,
                o: i,
                g: 0,
                score: (i as f32) * 1e-4,
            });
            assert_eq!(
                worker_heap.bytes(),
                BoundedTopK::bytes_for(2_048).unwrap(),
                "worker heap must never grow or reallocate beyond admitted capacity"
            );
        }

        // Run parallel / merge-fallback assertions inside a dedicated 2-thread Rayon pool
        // so the test does not depend on `RAYON_NUM_THREADS` and deterministically enters
        // the parallel path.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        pool.install(|| {
            // 2) Tight 150,000-byte limit: exceeds serial peak (98,304 B) and would have
            // admitted naive parallel parts (~131 KB) while failing merge (~229 KB). With
            // merge headroom included in the parallel decision, it falls back cleanly to
            // serial dynamic growth and returns bit-identical top-2,048 results.
            let mut refused_parallel = false;
            let (tight_hits, tight_info) =
                search_with_admit(&snap, &q_2048, &|| Ok(()), &mut |b| {
                    if b > 150_000 {
                        refused_parallel = true;
                        Err(Error::BudgetExceeded(crate::Budget {
                            kind: crate::BudgetKind::Memory,
                            limit: 150_000,
                            requested: b,
                        }))
                    } else {
                        Ok(())
                    }
                })
                .unwrap();
            assert!(
                refused_parallel,
                "150,000-byte limit must reject parallel+merge headroom reservation"
            );
            assert_eq!((tight_hits.len(), tight_info.scored), (2_048, 4_096));
            for (a, b) in tight_hits.iter().zip(&expected) {
                assert_eq!(
                    (a.s, a.o, a.g, a.score.to_bits()),
                    (b.s, b.o, b.g, b.score.to_bits())
                );
            }

            // 3) Dynamic budget tightening: allow the initial parallel admission, then
            // lower the limit to 150,000 bytes during merge. The merge must release
            // parallel parts and fall back to serial mode with exact results and no
            // double-counted `scored`.
            let mut saw_parallel_admit = false;
            let mut refused_merge_admit = false;
            let (dyn_hits, dyn_info) = search_with_admit(&snap, &q_2048, &|| Ok(()), &mut |b| {
                if !saw_parallel_admit && b > 150_000 {
                    saw_parallel_admit = true;
                    return Ok(());
                }
                if b > 150_000 {
                    refused_merge_admit = true;
                    Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: 150_000,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            })
            .unwrap();
            assert!(
                saw_parallel_admit,
                "callback must accept initial parallel reservation"
            );
            assert!(
                refused_merge_admit,
                "callback must refuse merge reservation to exercise merge fallback"
            );
            assert_eq!((dyn_hits.len(), dyn_info.scored), (2_048, 4_096));
            for (a, b) in dyn_hits.iter().zip(&expected) {
                assert_eq!(
                    (a.s, a.o, a.g, a.score.to_bits()),
                    (b.s, b.o, b.g, b.score.to_bits())
                );
            }

            // 4) Budget below serial peak (50,000 < 98,304 B) still fails cleanly.
            let err = search_with_admit(&snap, &q_2048, &|| Ok(()), &mut |b| {
                if b > 50_000 {
                    Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: 50_000,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            });
            assert!(matches!(err, Err(Error::BudgetExceeded(_))));
        });
    }

    #[test]
    fn very_sparse_graph_filter_bypasses_mask_admission_under_tight_budget() {
        // 16,384 frozen nodes (mask would require 2,048 B), with only 100 rows (0.61% < 1%)
        // in `<urn:g:sparse>` and k = 1, exact_threshold = 0. Under a 1,500 B budget
        // (below the 2,048 B mask, above the ~640 B exact scan reservation), the planner
        // must reject ANN using the safe upper bound BEFORE admitting the NodeMask.
        let n = 16_384usize;
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nq = String::with_capacity(n * 80);
        for i in 0..n {
            let ang = (i as f32) * 0.0002;
            let lit = crate::vector::canonical(&[ang.cos(), ang.sin(), 0.0, 0.0]);
            let g = if i < 100 { "sparse" } else { "other" };
            nq.push_str(&format!(
                "<urn:sp:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <urn:g:{g}> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m: 4,
                ef_construction: 16,
                ef_search: 16,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", 4)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let sparse_g = snap.lookup_iri("urn:g:sparse").unwrap().0;
        let best_s = snap.lookup_iri("urn:sp:00000").unwrap().0;
        let only_sparse = |g: u64| g == sparse_g;
        let mask_bytes = NodeMask::bytes_for(n).unwrap();
        assert_eq!(mask_bytes, 2_048);

        let limit = 1_500u64;
        assert!(limit < mask_bytes);
        let mut peak = 0u64;
        let (hits, info) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0, 0.0],
                k: 1,
                metric: Metric::Cosine,
                graph: &only_sparse,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
            &mut |b| {
                peak = peak.max(b);
                if b > limit {
                    Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit,
                        requested: b,
                    }))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(info.method, "exact");
        assert_eq!(info.reason, Some("the active graph holds few of the rows"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].s, best_s);
        assert!(
            peak <= limit,
            "peak={peak} must stay below mask_bytes={mask_bytes}"
        );
    }

    #[test]
    fn bq_and_pq_hnsw_end_to_end_recall_and_exact_score_parity() {
        let dim = 128;
        let all = clustered_vecs(2_030, dim, 25, 342_026);
        let (data, queries) = all.split_at(2_000);

        let build_with_quant =
            |quant: crate::vector::Quantization, metric: Metric| -> (Store, u64) {
                let store = Store::in_memory(StoreOptions::default());
                store.sequential_vector_builds(true);
                let mut nq = String::with_capacity(data.len() * dim * 10);
                for (i, (_, v)) in data.iter().enumerate() {
                    nq.push_str(&format!(
                        "<urn:q:{i:06}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
                        crate::vector::canonical(v),
                    ));
                }
                store
                    .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
                    .unwrap();
                store.compact().unwrap();
                let cfg = crate::vector::VectorIndexConfig {
                    hnsw: Some(crate::vector::HnswConfig {
                        m: 16,
                        ef_construction: 96,
                        ef_search: 64,
                    }),
                    exact_threshold: 0,
                    metric,
                    quantization: quant,
                    ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
                };
                store.create_vector_index("emb", cfg).unwrap();
                assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
                let pred = store.snapshot().lookup_iri("urn:emb").unwrap().0;
                (store, pred)
            };

        let all_graphs = |_: u64| true;
        let cases = [
            (
                "bq-f32-cosine",
                crate::vector::Quantization::bq(Some(256), false),
                Metric::Cosine,
                0.90,
            ),
            (
                "bq-sq8-cosine",
                crate::vector::Quantization::bq(Some(256), true),
                Metric::Cosine,
                0.90,
            ),
            (
                "pq-cosine",
                crate::vector::Quantization::pq(16, 8, Some(128)),
                Metric::Cosine,
                0.92,
            ),
            (
                "pq-euclidean",
                crate::vector::Quantization::pq(16, 8, Some(128)),
                Metric::Euclidean,
                0.92,
            ),
            (
                "pq-dot",
                crate::vector::Quantization::pq(16, 8, Some(128)),
                Metric::Dot,
                0.92,
            ),
            (
                "f16-cosine",
                crate::vector::Quantization::F16,
                Metric::Cosine,
                0.95,
            ),
        ];

        for (label, quant, metric, min_recall) in cases {
            let (store, pred) = build_with_quant(quant, metric);
            let snap = store.snapshot();
            let mut recall_sum = 0.0;
            let t0 = std::time::Instant::now();
            for (_, qv) in queries {
                let (exact, _) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric,
                        graph: &all_graphs,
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
                let (got, info) = search(
                    &snap,
                    &Search {
                        pred,
                        query: qv,
                        k: 10,
                        metric,
                        graph: &all_graphs,
                        dedup: false,
                        distinct_subject: false,
                        subjects: None,
                        mode: SearchMode::default(),
                    },
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "hnsw", "{label}");
                // Every returned hit (not only those overlapping exact top-k) must match
                // the exact f32 score computed directly over the segment bit-for-bit.
                let built = snap.generation.vectors.built("emb").unwrap();
                let seg = &built.segment;
                let qn = norm(qv);
                for g in &got {
                    let row_idx = seg
                        .ids
                        .iter()
                        .position(|&r| r == [g.s, g.o, g.g])
                        .expect("returned hit must exist in segment");
                    let expected_score =
                        score(metric, qv, qn, seg.row(row_idx), seg.norms[row_idx])
                            .expect("returned hit must be scorable");
                    assert_eq!(
                        g.score.to_bits(),
                        expected_score.to_bits(),
                        "{label}: rescored hit must match exact f32 score bit-for-bit"
                    );
                }
                recall_sum += hit_recall(&got, &exact);
            }
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let recall = recall_sum / queries.len() as f64;
            eprintln!("[{label} 2k x {dim}D] recall@10={recall:.4} total={elapsed_ms:.2}ms");
            assert!(
                recall >= min_recall,
                "{label}: recall@10={recall:.4} below {min_recall:.2}"
            );
        }
    }

    #[test]
    fn per_generation_vector_result_cache_hits_misses_invalidates_and_bounds_memory() {
        let dim = 32;
        let all = clustered_vecs(520, dim, 10, 34_999);
        let (data, queries) = all.split_at(500);
        let (store, pred, ids) = indexed_clustered_store(data, Metric::Cosine, 8, 64);
        store.pause_vector_catch_up(true);
        let snap1 = store.snapshot();
        if let Some(b) = snap1.generation.vectors.built("emb") {
            let _ = super::super::live::catch_up(&snap1, &b, &|| false);
        }
        let all_graphs = |_: u64| true;
        let g0 = snap1.lookup_iri("urn:g:0").unwrap().0;
        let only_g0 = |g: u64| g == g0;

        let q0 = &queries[0].1;
        let q1 = &queries[1].1;
        let q2 = &queries[2].1;

        // 1) First query misses, second identical query hits with identical results.
        let s0 = snap1.generation.vectors.result_cache_stats();
        assert_eq!((s0.hits, s0.misses, s0.entries), (0, 0, 0));

        let (hits_a, info_a) = search(
            &snap1,
            &Search {
                pred,
                query: q0,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let s1 = snap1.generation.vectors.result_cache_stats();
        assert_eq!((s1.hits, s1.misses, s1.entries), (0, 1, 1));

        let (hits_b, info_b) = search(
            &snap1,
            &Search {
                pred,
                query: q0,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let s2 = snap1.generation.vectors.result_cache_stats();
        assert_eq!((s2.hits, s2.misses, s2.entries), (1, 1, 1));
        assert_eq!(hits_a.len(), hits_b.len());
        assert_eq!(info_a.method, info_b.method);
        for (a, b) in hits_a.iter().zip(&hits_b) {
            assert_eq!(
                (a.s, a.o, a.g, a.score.to_bits()),
                (b.s, b.o, b.g, b.score.to_bits())
            );
        }

        // 2) Different graph filter, different k, different metric, different subjects all miss.
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q0,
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
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q0,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q0,
                k: 10,
                metric: Metric::Euclidean,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let mut sub_slice = ids[..20].to_vec();
        sub_slice.sort_unstable();
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q0,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: Some(&sub_slice),
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let s3 = snap1.generation.vectors.result_cache_stats();
        assert_eq!(s3.hits, 1);
        assert_eq!(s3.misses, 5);
        assert_eq!(s3.entries, 5);

        // 3) Memory bound enforcement evicts LRU entries.
        let one_entry_bytes = s1.used_bytes;
        snap1
            .generation
            .vectors
            .set_result_cache_budget(one_entry_bytes * 2);
        let s_trim = snap1.generation.vectors.result_cache_stats();
        assert!(s_trim.used_bytes <= one_entry_bytes * 2);
        assert!(s_trim.evictions >= 3);
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q1,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        let _ = search(
            &snap1,
            &Search {
                pred,
                query: q2,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert!(snap1.generation.vectors.result_cache_stats().used_bytes <= one_entry_bytes * 2);

        // 4) New commit invalidates cached results (snapshot version advances).
        let new_quad = format!(
            "<urn:new:1> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
            crate::vector::canonical(q0)
        );
        store
            .load(&[Source::from_bytes(
                new_quad.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap2 = store.snapshot();
        let new_s = snap2.lookup_iri("urn:new:1").unwrap().0;
        let (hits_after_commit, _) = search(
            &snap2,
            &Search {
                pred,
                query: q0,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            hits_after_commit[0].s, new_s,
            "cache must never serve stale pre-commit results"
        );

        // 5) Compaction switches generation -> brand new empty cache automatically.
        store.compact().unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        let snap3 = store.snapshot();
        assert_ne!(snap3.generation.uid, snap1.generation.uid);
        let s_gen = snap3.generation.vectors.result_cache_stats();
        assert_eq!(
            (s_gen.hits, s_gen.misses, s_gen.entries, s_gen.used_bytes),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn bq_mixed_tier_search_with_live_nodes_does_not_crowd_out_frozen_nodes() {
        let dim = 128usize;
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        store.pause_vector_catch_up(true);

        // Query vector q: all +1.0 (balanced zero-mean frozen dataset keeps BQ means ~ 0.0).
        let qv = vec![1.0f32; dim];

        // Build 120 diverse zero-mean frozen vectors: 59 antipodal pairs of random ±1
        // vectors (so per-dimension mean is ~0.0 and HNSW forms a healthy navigable graph)
        // + 1 extra far vector + 1 target frozen vector `urn:frozen:best` with only 4 sign
        // flips (cosine = 120/128 = 0.9375, Hamming = 4).
        let mut z = 77_331u64;
        let mut base_nt = String::new();
        for i in 0..59usize {
            let mut v = vec![0.0f32; dim];
            // Place 48 +1s and 80 -1s at pseudo-random coordinates so cosine < 0 and
            // paired with -v gives exact zero mean across the pair.
            let mut perm: Vec<usize> = (0..dim).collect();
            for j in (1..dim).rev() {
                let k = (splitmix_f32(&mut z) * (j + 1) as f32) as usize % (j + 1);
                perm.swap(j, k);
            }
            for &idx in &perm[..64] {
                v[idx] = 1.0;
            }
            for &idx in &perm[64..] {
                v[idx] = -1.0;
            }
            let neg: Vec<f32> = v.iter().map(|x| -x).collect();
            base_nt.push_str(&format!(
                "<urn:frozen:p:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
            base_nt.push_str(&format!(
                "<urn:frozen:n:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&neg)
            ));
        }
        let mut frozen_far = vec![-1.0f32; dim];
        for x in frozen_far.iter_mut().take(4) {
            *x = 1.0;
        }
        base_nt.push_str(&format!(
            "<urn:frozen:far> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&frozen_far)
        ));
        let mut frozen_best = vec![1.0f32; dim];
        for x in frozen_best.iter_mut().take(4) {
            *x = -1.0;
        }
        base_nt.push_str(&format!(
            "<urn:frozen:best> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&frozen_best)
        ));
        store
            .load(&[Source::from_bytes(
                base_nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();

        let cfg = crate::vector::VectorIndexConfig {
            metric: Metric::Cosine,
            hnsw: Some(crate::vector::HnswConfig {
                m: 12,
                ef_construction: 64,
                ef_search: 24,
            }),
            exact_threshold: 0,
            quantization: crate::vector::Quantization::bq(Some(32), false),
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb_bq", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb_bq").unwrap().state, "ready");

        // Insert 120 distinct orthogonal live vectors (> rerank_k = 32; cosine = 0.0 ->
        // graph_dist = 1.0, Hamming = 64) plus 1 closer live vector `urn:live:best` (exact
        // match to q, Hamming = 0). Under the old mixed-scale bug, 120 live orthogonal
        // nodes had distance 1.0 < 4.0 and crowded `urn:frozen:best` out of the top-32
        // HNSW candidate pool!
        let mut live_nt = String::new();
        for i in 0..120usize {
            let mut perm: Vec<usize> = (0..dim).collect();
            for j in (1..dim).rev() {
                let k = (splitmix_f32(&mut z) * (j + 1) as f32) as usize % (j + 1);
                perm.swap(j, k);
            }
            let mut v = vec![0.0f32; dim];
            for &idx in &perm[..64] {
                v[idx] = 1.0;
            }
            for &idx in &perm[64..] {
                v[idx] = -1.0;
            }
            live_nt.push_str(&format!(
                "<urn:live:orth:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        live_nt.push_str(&format!(
            "<urn:live:best> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
            crate::vector::canonical(&qv)
        ));
        store
            .load(&[Source::from_bytes(
                live_nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let snap = store.snapshot();
        let built = snap.generation.vectors.built("emb_bq").unwrap();
        let added = super::super::live::catch_up(&snap, &built, &|| false);
        assert_eq!(added, 121);

        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let live_best_id = snap.lookup_iri("urn:live:best").unwrap().0;
        let frozen_best_id = snap.lookup_iri("urn:frozen:best").unwrap().0;
        let all_graphs = |_: u64| true;

        let (hits, info) = search(
            &snap,
            &Search {
                pred,
                query: &qv,
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(info.method, "hnsw");
        assert_eq!(hits[0].s, live_best_id, "closest live node must rank #1");
        assert_eq!(
            hits[1].s, frozen_best_id,
            "closer frozen node (Hamming 4) must not be crowded out by 120 orthogonal live nodes (Hamming 64)"
        );
    }

    #[test]
    fn generation_budget_evicts_result_cache_on_growth_and_tight_query_admit() {
        let dim = 32;
        let all = clustered_vecs(320, dim, 8, 91_007);
        let (data, queries) = all.split_at(300);
        let (store, _, _) = indexed_clustered_store(data, Metric::Cosine, 8, 32);

        // Load a second unindexed predicate `<urn:emb2>` into the same generation base.
        let mut nt2 = String::new();
        for (i, (_, v)) in data.iter().enumerate() {
            nt2.push_str(&format!(
                "<urn:p2:{i:04}> <urn:emb2> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                nt2.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        let snap = store.snapshot();
        let gv = &snap.generation.vectors;
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let pred2 = snap.lookup_iri("urn:emb2").unwrap().0;
        let all_graphs = |_: u64| true;

        // Warm cache with 15 distinct queries on `<urn:emb>`.
        for (_, qv) in &queries[..15] {
            let _ = search(
                &snap,
                &Search {
                    pred,
                    query: qv,
                    k: 10,
                    metric: Metric::Cosine,
                    graph: &all_graphs,
                    dedup: false,
                    distinct_subject: false,
                    subjects: None,
                    mode: SearchMode::default(),
                },
                &|| Ok(()),
            )
            .unwrap();
        }
        let stats_warm = gv.result_cache_stats();
        assert_eq!(stats_warm.entries, 15);
        assert!(stats_warm.used_bytes > 0);
        assert_eq!(
            gv.used_bytes(),
            gv.index_used_bytes() + stats_warm.used_bytes,
            "generation used_bytes must include result cache bytes"
        );

        // Packing `<urn:emb2>` under a tight budget that fits index + emb2 (but NOT
        // index + emb2 + full cache) must evict cache entries and stay within budget.
        let emb2_est = (data.len() * (dim * 4 + 4 + 24)) as u64;
        let tight_gen_budget = gv.index_used_bytes() + emb2_est + 512;
        assert!(tight_gen_budget < gv.used_bytes() + emb2_est);
        let pv2 = gv.predicate(&snap, pred2, tight_gen_budget).unwrap();
        assert!(pv2.bytes > 0);
        assert!(
            gv.used_bytes() <= tight_gen_budget,
            "evicting result cache on generation growth must keep used_bytes ({}) <= budget ({tight_gen_budget})",
            gv.used_bytes()
        );
        assert!(gv.result_cache_stats().evictions > 0);

        // Tight query `admit`:
        // 1) Miss where cache-fill scratch (`key_heap` for 300 subjects + query = ~2.5 KiB)
        //    exceeds a 1,500 B query budget while serial subject search (`k = 2`) fits well
        //    within 1,500 B -> search MUST succeed and skip caching cleanly.
        gv.clear_result_cache();
        let mut sub_ids: Vec<u64> = (0..data.len())
            .map(|i| snap.lookup_iri(&format!("urn:e:{i:06}")).unwrap().0)
            .collect();
        sub_ids.sort_unstable();
        let q_miss = &queries[16].1;
        let q_search = Search {
            pred,
            query: q_miss,
            k: 2,
            metric: Metric::Cosine,
            graph: &all_graphs,
            dedup: false,
            distinct_subject: false,
            subjects: Some(&sub_ids),
            mode: SearchMode::default(),
        };
        let mut refused_fill = false;
        let (hits_ok, _) = search_with_admit(&snap, &q_search, &|| Ok(()), &mut |b| {
            if b > 1_500 {
                refused_fill = true;
                Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 1_500,
                    requested: b,
                }))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(hits_ok.len(), 2);
        assert!(
            refused_fill,
            "tight query admit must reject transient cache-fill key/value scratch"
        );
        assert_eq!(
            gv.result_cache_stats().entries,
            0,
            "refused cache fill must not insert into cache"
        );

        // With generous budget, the same query populates the cache.
        let _ = search(&snap, &q_search, &|| Ok(())).unwrap();
        assert_eq!(gv.result_cache_stats().entries, 1);

        // 2) Cache hit where `admit` refuses `copy_bytes` -> fails cleanly before cloning.
        let hit_err = search_with_admit(&snap, &q_search, &|| Ok(()), &mut |b| {
            if b > 0 {
                Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit: 0,
                    requested: b,
                }))
            } else {
                Ok(())
            }
        });
        assert!(
            matches!(hit_err, Err(Error::BudgetExceeded(_))),
            "cache hit must pre-admit cloned result bytes before cloning"
        );
    }

    #[test]
    fn cache_invalidates_on_skipped_literal_catch_up_and_preserves_graph_filtered_counts() {
        let dim = 16;
        let all = clustered_vecs(120, dim, 6, 44_123);
        let (data, queries) = all.split_at(100);
        let (store, _, _) = indexed_clustered_store(data, Metric::Cosine, 8, 32);
        store.pause_vector_catch_up(true);

        // Insert 5 non-vector literals on the indexed predicate `<urn:emb>`.
        let mut bad_nq = String::new();
        for i in 0..5usize {
            bad_nq.push_str(&format!(
                "<urn:bad:{i}> <urn:emb> \"not-a-vector-{i}\" <urn:g:0> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(
                bad_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();

        let snap1 = store.snapshot();
        let pred = snap1.lookup_iri("urn:emb").unwrap().0;
        let built = snap1.generation.vectors.built("emb").unwrap();
        let all_graphs = |_: u64| true;
        let qv = &queries[0].1;

        let (_, info_before) = search(
            &snap1,
            &Search {
                pred,
                query: qv,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!((info_before.inserted, info_before.pending), (0, 0));
        let rev_before = built.live.read().revision();
        let stats_before = snap1.generation.vectors.result_cache_stats();
        assert_eq!((stats_before.hits, stats_before.misses), (0, 1));

        // Catch up skips the 5 non-vector literals: live.nodes() stays 0, revision advances.
        let added = super::super::live::catch_up(&snap1, &built, &|| false);
        assert_eq!(added, 0);
        assert_eq!(built.live.read().nodes(), 0);
        assert!(
            built.live.read().revision() > rev_before,
            "catching up skipped literals must advance live_revision"
        );

        // Repeat query on the SAME snapshot after catch-up:
        // - misses the pre-catch-up cache entry (revision changed)
        // - still reports inserted=0, pending=0 (never inflates skipped literals into inserted!)
        let (_, info_after) = search(
            &snap1,
            &Search {
                pred,
                query: qv,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!((info_after.inserted, info_after.pending), (0, 0));
        let stats_after = snap1.generation.vectors.result_cache_stats();
        assert_eq!(stats_after.hits, 0);
        assert_eq!(stats_after.misses, 2);

        // Insert 4 valid vectors in <urn:g:0> and 6 valid vectors in <urn:g:1>, catch up,
        // and verify graph-filtered queries report exact filtered `inserted` counts.
        let mut good_nq = String::new();
        for (i, (_, v)) in queries[1..5].iter().enumerate() {
            good_nq.push_str(&format!(
                "<urn:good0:{i}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
                crate::vector::canonical(v)
            ));
        }
        for (i, (_, v)) in queries[5..11].iter().enumerate() {
            good_nq.push_str(&format!(
                "<urn:good1:{i}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:1> .\n",
                crate::vector::canonical(v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                good_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap2 = store.snapshot();
        assert_eq!(super::super::live::catch_up(&snap2, &built, &|| false), 10);

        let g0 = snap2.lookup_iri("urn:g:0").unwrap().0;
        let only_g0 = |g: u64| g == g0;
        let (_, info_g0) = search(
            &snap2,
            &Search {
                pred,
                query: qv,
                k: 5,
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
        assert_eq!(
            (info_g0.inserted, info_g0.pending),
            (4, 0),
            "graph-filtered caught-up query must report exact filtered inserted count"
        );

        let (_, info_all) = search(
            &snap2,
            &Search {
                pred,
                query: qv,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            (info_all.inserted, info_all.pending),
            (10, 0),
            "unfiltered caught-up query must report exact indexed count (excluding skipped literals)"
        );
    }

    #[test]
    fn concurrent_cache_fill_paused_across_live_growth_respects_budget() {
        let dim = 256;
        let all = clustered_vecs(200, dim, 6, 61_203);
        let (data, queries) = all.split_at(150);
        let (store, _, _) = indexed_clustered_store(data, Metric::Cosine, 8, 32);
        store.pause_vector_catch_up(true);

        // Insert 40 delta vectors that live catch-up will add into `built.live` until the
        // tight generation budget is reached.
        let mut delta_nq = String::new();
        for (i, (_, v)) in queries[..40].iter().enumerate() {
            delta_nq.push_str(&format!(
                "<urn:cg:{i:04}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> <urn:g:0> .\n",
                crate::vector::canonical(v)
            ));
        }
        store
            .load(&[Source::from_bytes(
                delta_nq.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();

        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let built = snap.generation.vectors.built("emb").unwrap();
        let gv = &snap.generation.vectors;
        let before_index = gv.index_used_bytes();

        // Set `tight_budget = before_index + 44_000` and search with `k = 160` (cache entry
        // > 6 KiB, strictly larger than the worst-case single live-node reservation ~2.7 KiB):
        // - Before catch-up: 44 KiB free, so `can_fit_entry_bytes` passes easily for the
        //   ~6.3 KiB cache entry and search pauses inside `admit(fill_peak)`.
        // - Thread 2 runs `catch_up_with_budget`, growing `built.live` until remaining
        //   headroom is below one node's worst-case cost (< 4 KiB).
        // - When search resumes into `gv.insert_cached_result(..., tight_budget)`, it
        //   recomputes headroom atomically under `budget_mu`, refuses the stale cache fill,
        //   and keeps `gv.used_bytes() <= tight_budget` strictly intact!
        let tight_budget = before_index + 44_000;
        let qv = queries[45].1.clone();
        let all_graphs = |_: u64| true;

        let paused_in_fill = Arc::new(std::sync::Barrier::new(2));
        let catch_up_done = Arc::new(std::sync::Barrier::new(2));

        let snap_bg = snap.clone();
        let built_bg = built.clone();
        let b1 = paused_in_fill.clone();
        let b2 = catch_up_done.clone();
        let bg = std::thread::spawn(move || {
            b1.wait();
            let added = super::super::live::catch_up_with_budget(
                &snap_bg,
                &built_bg,
                &|| false,
                tight_budget,
            );
            assert!(
                added > 0,
                "catch-up must grow live layer into the budget headroom"
            );
            b2.wait();
        });

        // Predict `result_bytes` (`k = 160` -> 5,120 B) and `fill_peak` (> `result_bytes` +
        // `256 * 4 = 1,024 B`). After seeing the final `admit(result_bytes)`, the next
        // `admit(b)` with `b > result_b` is `admit(fill_peak)`!
        let k = 160usize;
        let result_b = (k * size_of::<Hit>()) as u64;
        let mut saw_result_admit = false;
        let mut did_pause = false;
        let q = Search {
            pred,
            query: &qv,
            k,
            metric: Metric::Cosine,
            graph: &all_graphs,
            dedup: false,
            distinct_subject: false,
            subjects: None,
            mode: SearchMode::default(),
        };
        let (hits, _) = search_with_admit_and_budget(
            &snap,
            &q,
            &|| Ok(()),
            &mut |b| {
                if !did_pause && saw_result_admit && b > result_b {
                    did_pause = true;
                    paused_in_fill.wait();
                    catch_up_done.wait();
                } else if b == result_b {
                    saw_result_admit = true;
                }
                Ok(())
            },
            tight_budget,
        )
        .unwrap();
        bg.join().unwrap();
        assert_eq!(hits.len(), k);
        assert!(did_pause, "search must have paused in cache-fill admission");
        assert!(
            gv.used_bytes() <= tight_budget,
            "concurrent cache fill across live growth must never exceed generation budget: used={} > budget={tight_budget}",
            gv.used_bytes()
        );
        assert_eq!(
            gv.result_cache_stats().entries,
            0,
            "paused cache fill must see post-growth headroom under budget_mu and decline"
        );
    }

    #[test]
    fn cache_fill_restores_query_charge_for_eager_sparql_output_admission() {
        // 5,000 vectors of dim=4 with k=4,500:
        // - result_bytes = 4,500 * 32 = 144,000 B
        // - fill_peak    >= 144,000 + 16 + 144,003 = 288,019 B
        // - SPARQL output (4,500 rows * 2 cols * 8 B) = 72,000 B (> 64 KiB table floor)
        // Retaining `fill_peak` into `ctx.check_output` would request >= 360,019 B,
        // whereas restoring charge to `result_bytes` requests 216,000 B (well under limit).
        let dim = 4usize;
        let n = 5_000usize;
        let k = 4_500usize;
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        let mut nt = String::new();
        let qv = vec![1.0f32, 0.5, 0.25, 0.75];
        for i in 0..n {
            let v = [
                ((i * 7) as f32 * 0.01).sin() + 1.1,
                ((i * 11) as f32 * 0.01).cos() + 1.1,
                ((i * 13) as f32 * 0.01).sin() + 1.1,
                0.5,
            ];
            nt.push_str(&format!(
                "<urn:sp:{i:05}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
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
        let cfg = crate::vector::VectorIndexConfig {
            metric: Metric::Cosine,
            hnsw: Some(crate::vector::HnswConfig {
                m: 8,
                ef_construction: 16,
                ef_search: 64,
            }),
            exact_threshold: 0,
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");

        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let all_graphs = |_: u64| true;

        // 1) Direct `search_with_admit`: verify cache fill runs AND the final admit call
        //    restores live charge back down from `fill_peak` to `hit_bytes(&out)`.
        let mut max_admitted = 0u64;
        let mut last_admitted = 0u64;
        let (hits, _) = search_with_admit(
            &snap,
            &Search {
                pred,
                query: &qv,
                k,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: true,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
            &mut |b| {
                max_admitted = max_admitted.max(b);
                last_admitted = b;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(hits.len(), k);
        assert_eq!(snap.generation.vectors.result_cache_stats().entries, 1);
        let result_bytes = (k * size_of::<Hit>()) as u64;
        assert!(
            max_admitted >= result_bytes.saturating_mul(2),
            "cache fill must admit fill_peak ({max_admitted}) >= 2 * result_bytes"
        );
        assert_eq!(
            last_admitted, result_bytes,
            "search_with_admit must restore live charge to result_bytes ({result_bytes}) after cache fill"
        );

        // 2) Eager SPARQL caller: clear cache and set `max_memory_bytes` strictly below
        //    `fill_peak + output_bytes` (288,019 + 72,000 = 360,019 B) while fitting both
        //    `max_admitted` during cache fill and `result_bytes + output_bytes` (216,000 B)
        //    during `ctx.check_output`.
        snap.generation.vectors.clear_result_cache();
        let sparql = format!(
            "SELECT (COUNT(*) AS ?c) WHERE {{ \
               (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"{}\"^^<urn:x-sparkles:vector> {k} \"distinct:subject\") \
             }}",
            crate::vector::canonical(&qv)
        );
        let output_bytes = (k as u64) * 2 * 8;
        let fill_peak_lower = result_bytes.saturating_mul(2);
        let tight_sparql_limit = max_admitted + 32_768;
        assert!(
            tight_sparql_limit < fill_peak_lower + output_bytes,
            "limit ({tight_sparql_limit}) must be strictly below un-restored fill_peak + output ({})",
            fill_peak_lower + output_bytes
        );
        let opts = crate::sparql::QueryOptions {
            max_memory_bytes: Some(tight_sparql_limit),
            ..Default::default()
        };
        let res = crate::sparql::query(snap.clone(), &sparql, &opts).unwrap();
        let rows = res.rows().unwrap();
        assert_eq!(rows.len(), 1);
        let first = rows.into_iter().next().unwrap();
        assert_eq!(
            first.values()[0].as_ref().map(|v| v.to_string()),
            Some(format!(
                "\"{k}\"^^<http://www.w3.org/2001/XMLSchema#integer>"
            ))
        );
        assert_eq!(
            snap.generation.vectors.result_cache_stats().entries,
            1,
            "eager SPARQL query must populate the cache AND pass output admission after charge restoration"
        );
    }

    #[test]
    fn triple_access_masks_bypass_result_cache_and_enforce_visibility_across_modes() {
        use crate::access::{Caller, GraphAccess, Graphs, Limits, Protection, Rule, TripleRules};
        use crate::sparql::{QueryOptions, query};
        use std::collections::BTreeSet;

        let access_for = |user: &str| -> Arc<GraphAccess> {
            let p = Protection {
                name: "private-owned".into(),
                predicates: None,
                classes: Some(vec!["urn:Private".into()]),
                subclasses: false,
                graphs: None,
                pattern: Some("?s <urn:owner> ?user".into()),
                prefixes: Default::default(),
                hide_inferences: false,
            };
            let rules = TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(p),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some(user.to_string()),
                    roles: Vec::new(),
                    groups: Vec::new(),
                },
                limits: Limits::default(),
            };
            Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules))
        };

        let subjects_of = |store: &Store, sparql: &str, access: Option<Arc<GraphAccess>>| {
            let opts = QueryOptions {
                graphs: access,
                ..Default::default()
            };
            let res = query(store.snapshot(), sparql, &opts).unwrap();
            res.rows()
                .unwrap()
                .into_iter()
                .map(|r| r.values()[0].as_ref().unwrap().to_string())
                .collect::<BTreeSet<String>>()
        };

        // 1) Implicit partition (no configured index): exact search with base + delta rows
        //    in named graphs under union_default_graph=true (covers both default & GRAPH ?g).
        let store = Store::in_memory(StoreOptions {
            union_default_graph: true,
            result_cache_min_ms: 0.0,
            ..Default::default()
        });
        let base_nq = "\
            <urn:s:pub> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:1> .\n\
            <urn:s:base_alice> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> <urn:g:1> .\n\
            <urn:s:base_alice> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:1> .\n\
            <urn:s:base_alice> <urn:owner> \"alice\" <urn:g:1> .\n\
            <urn:s:base_bob> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> <urn:g:1> .\n\
            <urn:s:base_bob> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:1> .\n\
            <urn:s:base_bob> <urn:owner> \"bob\" <urn:g:1> .\n";
        store
            .load(&[Source::from_bytes(
                base_nq.as_bytes().to_vec(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let delta_nq = "\
            <urn:s:delta_alice> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> <urn:g:1> .\n\
            <urn:s:delta_alice> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:1> .\n\
            <urn:s:delta_alice> <urn:owner> \"alice\" <urn:g:1> .\n\
            <urn:s:delta_bob> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> <urn:g:1> .\n\
            <urn:s:delta_bob> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:1> .\n\
            <urn:s:delta_bob> <urn:owner> \"bob\" <urn:g:1> .\n";
        store
            .load(&[Source::from_bytes(
                delta_nq.as_bytes().to_vec(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();

        let q_exact = "SELECT ?s { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> 30 \"exact:true\") }";
        let q_graph_exact = "SELECT ?s { GRAPH ?g { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> 30 \"exact:true\") } }";

        // Warm the generation vector result cache with an unmasked query first.
        let unmasked = subjects_of(&store, q_exact, None);
        assert_eq!(unmasked.len(), 5);
        assert_eq!(
            store
                .snapshot()
                .generation
                .vectors
                .result_cache_stats()
                .entries,
            1
        );

        let alice = subjects_of(&store, q_exact, Some(access_for("alice")));
        assert!(!alice.contains("<urn:s:base_bob>"));
        assert!(!alice.contains("<urn:s:delta_bob>"));
        assert!(alice.contains("<urn:s:pub>"));
        assert!(alice.contains("<urn:s:base_alice>"));
        assert!(alice.contains("<urn:s:delta_alice>"));
        assert_eq!(alice.len(), 3);

        let bob = subjects_of(&store, q_exact, Some(access_for("bob")));
        assert!(!bob.contains("<urn:s:base_alice>"));
        assert!(!bob.contains("<urn:s:delta_alice>"));
        assert!(bob.contains("<urn:s:pub>"));
        assert!(bob.contains("<urn:s:base_bob>"));
        assert!(bob.contains("<urn:s:delta_bob>"));
        assert_eq!(bob.len(), 3);

        // Masked queries must not pollute the shared generation vector cache.
        assert_eq!(
            store
                .snapshot()
                .generation
                .vectors
                .result_cache_stats()
                .entries,
            1
        );
        // Repeat unmasked query hits the cache and still returns all 5 rows.
        assert_eq!(subjects_of(&store, q_exact, None), unmasked);
        assert_eq!(
            store
                .snapshot()
                .generation
                .vectors
                .result_cache_stats()
                .hits,
            1
        );

        // Named GRAPH ?g query also isolates masks after an unmasked cache fill.
        assert_eq!(subjects_of(&store, q_graph_exact, None).len(), 5);
        let alice_g = subjects_of(&store, q_graph_exact, Some(access_for("alice")));
        assert_eq!(alice_g.len(), 3);
        assert!(alice_g.contains("<urn:s:pub>"));
        assert!(alice_g.contains("<urn:s:base_alice>"));
        assert!(alice_g.contains("<urn:s:delta_alice>"));
        assert!(!alice_g.contains("<urn:s:base_bob>"));
        assert!(!alice_g.contains("<urn:s:delta_bob>"));

        // 2) Configured HNSW index with caught-up live layer: verify exact and approximate
        //    (HNSW) modes enforce triple-access visibility on both base and live-layer rows.
        let hnsw_store = Store::in_memory(StoreOptions {
            result_cache_min_ms: 0.0,
            ..Default::default()
        });
        hnsw_store.sequential_vector_builds(true);
        hnsw_store.pause_vector_catch_up(true);
        let mut hnsw_base = String::new();
        for i in 0..32usize {
            let v = [1.0f32, (i as f32) * 0.01, 0.0];
            hnsw_base.push_str(&format!(
                "<urn:b:{i:02}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n",
                crate::vector::canonical(&v)
            ));
        }
        hnsw_base.push_str(
            "<urn:b:00> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
             <urn:b:00> <urn:owner> \"alice\" .\n\
             <urn:b:01> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
             <urn:b:01> <urn:owner> \"bob\" .\n",
        );
        hnsw_store
            .load(&[Source::from_bytes(
                hnsw_base.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        hnsw_store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            metric: Metric::Cosine,
            hnsw: Some(crate::vector::HnswConfig {
                m: 8,
                ef_construction: 32,
                ef_search: 64,
            }),
            exact_threshold: 0,
            ..crate::vector::VectorIndexConfig::new("urn:emb", 3)
        };
        hnsw_store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(hnsw_store.wait_vector_index("emb").unwrap().state, "ready");

        // Insert live-layer rows and catch up the HNSW live layer before querying.
        let hnsw_live = "\
            <urn:l:alice> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
            <urn:l:alice> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:l:alice> <urn:owner> \"alice\" .\n\
            <urn:l:bob> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
            <urn:l:bob> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:l:bob> <urn:owner> \"bob\" .\n\
            <urn:l:pub> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n";
        hnsw_store
            .load(&[Source::from_bytes(
                hnsw_live.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = hnsw_store.snapshot();
        let built = snap.generation.vectors.built("emb").unwrap();
        assert_eq!(super::super::live::catch_up(&snap, &built, &|| false), 3);

        let q_hnsw = "SELECT ?s { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> 10) }";
        let q_hnsw_exact = "SELECT ?s { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> 10 \"exact:true\") }";

        // Confirm HNSW path is taken directly on the unmasked snapshot and populates cache.
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let all_graphs = |_: u64| true;
        let (unmasked_hits, info) = search(
            &snap,
            &Search {
                pred,
                query: &[1.0, 0.0, 0.0],
                k: 10,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(info.method, "hnsw");
        assert_eq!(unmasked_hits.len(), 10);

        for sparql in [q_hnsw, q_hnsw_exact] {
            let full = subjects_of(&hnsw_store, sparql, None);
            assert_eq!(full.len(), 10);
            assert!(full.contains("<urn:b:00>"));
            assert!(full.contains("<urn:l:alice>"));
            assert!(full.contains("<urn:b:01>"));
            assert!(full.contains("<urn:l:bob>"));
            let entries_after_unmasked = snap.generation.vectors.result_cache_stats().entries;

            let alice = subjects_of(&hnsw_store, sparql, Some(access_for("alice")));
            assert_eq!(alice.len(), 10, "alice visibility mismatch for {sparql}");
            assert!(alice.contains("<urn:b:00>"));
            assert!(alice.contains("<urn:l:alice>"));
            assert!(!alice.contains("<urn:b:01>"));
            assert!(!alice.contains("<urn:l:bob>"));
            assert!(alice.contains("<urn:l:pub>"));

            let bob = subjects_of(&hnsw_store, sparql, Some(access_for("bob")));
            assert_eq!(bob.len(), 10, "bob visibility mismatch for {sparql}");
            assert!(bob.contains("<urn:b:01>"));
            assert!(bob.contains("<urn:l:bob>"));
            assert!(!bob.contains("<urn:b:00>"));
            assert!(!bob.contains("<urn:l:alice>"));
            assert!(bob.contains("<urn:l:pub>"));

            assert_eq!(
                snap.generation.vectors.result_cache_stats().entries,
                entries_after_unmasked,
                "masked HNSW/exact queries must not insert into shared generation cache"
            );
        }
    }

    #[test]
    fn implicit_dimension_mismatch_respects_triple_access_visibility_and_matches_oracle() {
        use crate::access::{
            Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
        };
        use crate::sparql::{QueryOptions, query};

        let access_for = |user: &str, read: Graphs| -> Arc<GraphAccess> {
            let p = Protection {
                name: "private-owned".into(),
                predicates: None,
                classes: Some(vec!["urn:Private".into()]),
                subclasses: false,
                graphs: None,
                pattern: Some("?s <urn:owner> ?user".into()),
                prefixes: Default::default(),
                hide_inferences: false,
            };
            let rules = TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(p),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some(user.to_string()),
                    roles: Vec::new(),
                    groups: Vec::new(),
                },
                limits: Limits::default(),
            };
            Arc::new(GraphAccess::with_triples(read.clone(), read, rules))
        };

        let run = |store: &Store,
                   sparql: &str,
                   access: Option<Arc<GraphAccess>>|
         -> std::result::Result<Vec<String>, String> {
            let opts = QueryOptions {
                graphs: access,
                ..Default::default()
            };
            query(store.snapshot(), sparql, &opts)
                .map(|res| {
                    let mut out: Vec<String> = res
                        .rows()
                        .unwrap()
                        .into_iter()
                        .map(|r| r.values()[0].as_ref().unwrap().to_string())
                        .collect();
                    out.sort();
                    out
                })
                .map_err(|e| e.to_string())
        };

        let q3 = "SELECT ?s { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> 10) }";
        let q4 = "SELECT ?s { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0,0]\"^^<urn:x-sparkles:vector> 10) }";

        // 1) All base vectors of `<urn:emb>` are hidden from `alice`: masked snapshot must
        //    match an otherwise identical oracle store omitting the protected vector.
        let full_only_hidden = Store::in_memory(StoreOptions::default());
        let hidden_nt = "\
            <urn:s:pub> <urn:tag> \"visible\" .\n\
            <urn:s:secret> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
            <urn:s:secret> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:s:secret> <urn:owner> \"bob\" .\n";
        full_only_hidden
            .load(&[Source::from_bytes(
                hidden_nt.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        full_only_hidden.compact().unwrap();

        let oracle_only_hidden = Store::in_memory(StoreOptions::default());
        oracle_only_hidden
            .load(&[Source::from_bytes(
                b"<urn:s:pub> <urn:tag> \"visible\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        oracle_only_hidden.compact().unwrap();

        // Unmasked sees the 3D vector and reports mismatch on 4D.
        let unmasked_err = run(&full_only_hidden, q4, None).unwrap_err();
        assert!(
            unmasked_err.contains("dimension mismatch") && unmasked_err.contains("dimension 3"),
            "unexpected unmasked error: {unmasked_err}"
        );
        // Masked `alice` matches oracle (empty Ok, disclosing no hidden dimension).
        assert_eq!(
            run(
                &full_only_hidden,
                q4,
                Some(access_for("alice", Graphs::All))
            ),
            run(&oracle_only_hidden, q4, None)
        );
        assert_eq!(
            run(
                &full_only_hidden,
                q4,
                Some(access_for("alice", Graphs::All))
            ),
            Ok(Vec::new())
        );

        // 2) Mixed visible (2D base) + hidden (3D base, 5D delta insert):
        //    - querying 3D (exists ONLY in hidden base rows) must report mismatch against 2D,
        //      matching the oracle store omitting the protected vectors
        //    - querying 4D must report ONLY visible dimension 2, omitting hidden 3 and 5
        let full_mixed = Store::in_memory(StoreOptions::default());
        let mixed_base = "\
            <urn:s:vis2> <urn:emb> \"[1,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:s:hid3> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
            <urn:s:hid3> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:s:hid3> <urn:owner> \"bob\" .\n";
        full_mixed
            .load(&[Source::from_bytes(
                mixed_base.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        full_mixed.compact().unwrap();
        let mixed_delta = "\
            <urn:s:hid5> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
            <urn:s:hid5> <urn:emb> \"[1,0,0,0,0]\"^^<urn:x-sparkles:vector> .\n\
            <urn:s:hid5> <urn:owner> \"bob\" .\n";
        full_mixed
            .load(&[Source::from_bytes(
                mixed_delta.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let oracle_mixed = Store::in_memory(StoreOptions::default());
        oracle_mixed
            .load(&[Source::from_bytes(
                b"<urn:s:vis2> <urn:emb> \"[1,0]\"^^<urn:x-sparkles:vector> .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        oracle_mixed.compact().unwrap();

        // Unmasked and owner `bob` see 3D hits and all dimensions (2, 3, 5) on 4D mismatch.
        assert_eq!(run(&full_mixed, q3, None), Ok(vec!["<urn:s:hid3>".into()]));
        assert_eq!(
            run(&full_mixed, q3, Some(access_for("bob", Graphs::All))),
            Ok(vec!["<urn:s:hid3>".into()])
        );
        let bob_q4 = run(&full_mixed, q4, Some(access_for("bob", Graphs::All))).unwrap_err();
        assert!(
            bob_q4.contains("dimension 2, 3, 5") && bob_q4.contains("query has 4"),
            "unexpected bob 4D error: {bob_q4}"
        );

        // `alice` querying 3D (hidden-only base dimension) must match oracle's exact mismatch.
        let oracle_q3 = run(&oracle_mixed, q3, None);
        let alice_q3 = run(&full_mixed, q3, Some(access_for("alice", Graphs::All)));
        assert_eq!(alice_q3, oracle_q3);
        let alice_q3_err = alice_q3.unwrap_err();
        assert!(
            alice_q3_err.contains("dimension 2; query has 3"),
            "hidden 3D base row must not suppress visible 2D mismatch: {alice_q3_err}"
        );

        // `alice` querying 4D must match oracle and disclose only visible dimension 2.
        let oracle_q4 = run(&oracle_mixed, q4, None);
        let alice_q4 = run(&full_mixed, q4, Some(access_for("alice", Graphs::All)));
        assert_eq!(alice_q4, oracle_q4);
        let alice_q4_err = alice_q4.unwrap_err();
        assert!(
            alice_q4_err.contains("dimension 2; query has 4")
                && !alice_q4_err.contains('3')
                && !alice_q4_err.contains('5'),
            "masked 4D mismatch must not disclose hidden dimensions: {alice_q4_err}"
        );

        // 3) Graph-scoped triple-masked view must ignore out-of-scope base and inserted
        //    vectors when computing implicit dimension mismatches.
        let graph_store = Store::in_memory(StoreOptions::default());
        let graph_base = "\
            <urn:s:gallow> <urn:tag> \"visible\" <urn:g:allow> .\n\
            <urn:s:gdeny_base> <urn:emb> \"[1,0,0]\"^^<urn:x-sparkles:vector> <urn:g:deny> .\n";
        graph_store
            .load(&[Source::from_bytes(
                graph_base.as_bytes().to_vec(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        graph_store.compact().unwrap();
        let graph_delta = "\
            <urn:s:gdeny_ins> <urn:emb> \"[1,0,0,0,0]\"^^<urn:x-sparkles:vector> <urn:g:deny> .\n";
        graph_store
            .load(&[Source::from_bytes(
                graph_delta.as_bytes().to_vec(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let q4_graph = "SELECT ?s { GRAPH ?g { (?s ?score) <urn:x-sparkles:vectorSearch> (<urn:emb> \"[1,0,0,0]\"^^<urn:x-sparkles:vector> 10) } }";
        let allow_only = Graphs::Only(GraphRule::new(["urn:g:allow"], &[]));
        assert_eq!(
            run(
                &graph_store,
                q4_graph,
                Some(access_for("alice", allow_only))
            ),
            Ok(Vec::new())
        );
    }

    #[test]
    fn implicit_dimension_mismatch_tight_admission_ignores_hidden_dimensions() {
        use crate::access::{Caller, GraphAccess, Graphs, Limits, Protection, Rule, TripleRules};

        let hidden_dims = 64usize;
        let access_for = |user: &str| -> Arc<GraphAccess> {
            let p = Protection {
                name: "private-owned".into(),
                predicates: None,
                classes: Some(vec!["urn:Private".into()]),
                subclasses: false,
                graphs: None,
                pattern: Some("?s <urn:owner> ?user".into()),
                prefixes: Default::default(),
                hide_inferences: false,
            };
            let rules = TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(p),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some(user.to_string()),
                    roles: Vec::new(),
                    groups: Vec::new(),
                },
                limits: Limits::default(),
            };
            Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules))
        };

        let make_vec_lit = |d: usize| -> String {
            let mut v = vec![0.0f32; d];
            v[0] = 1.0;
            crate::vector::canonical(&v)
        };

        // 1) Oracle with 1 visible 2D vector and 0 hidden dimensions: measure exact dims
        //    scratch admission on a 4D query mismatch.
        let oracle = Store::in_memory(StoreOptions::default());
        oracle
            .load(&[Source::from_bytes(
                b"<urn:s:vis2> <urn:emb> \"[1,0]\"^^<urn:x-sparkles:vector> .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        oracle.compact().unwrap();
        let oracle_snap = oracle.snapshot();
        let oracle_pred = oracle_snap.lookup_iri("urn:emb").unwrap().0;
        let all_graphs = |_: u64| true;
        let q4 = [1.0f32, 0.0, 0.0, 0.0];
        let mut oracle_peak = 0u64;
        let oracle_err = search_with_admit(
            &oracle_snap,
            &Search {
                pred: oracle_pred,
                query: &q4,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
            &mut |b| {
                oracle_peak = oracle_peak.max(b);
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            oracle_err.contains("dimension 2; query has 4"),
            "{oracle_err}"
        );
        assert!(oracle_peak > 0);

        // 2) Masked store with 64 distinct hidden base dimensions and 0 visible dimensions:
        //    must reserve 0 extra bytes for `dims` scratch beyond `deleted` and return Ok([]).
        let hidden_only = Store::in_memory(StoreOptions::default());
        let mut hidden_nt = String::new();
        for i in 0..hidden_dims {
            let d = 5 + i;
            hidden_nt.push_str(&format!(
                "<urn:s:hid:{d}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:Private> .\n\
                 <urn:s:hid:{d}> <urn:emb> \"{}\"^^<urn:x-sparkles:vector> .\n\
                 <urn:s:hid:{d}> <urn:owner> \"bob\" .\n",
                make_vec_lit(d)
            ));
        }
        hidden_only
            .load(&[Source::from_bytes(
                hidden_nt.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        hidden_only.compact().unwrap();
        let hidden_masked = access_for("alice").masked(&hidden_only.snapshot()).unwrap();
        let hidden_pred = hidden_masked.lookup_iri("urn:emb").unwrap().0;
        let mut del_only_peak = 0u64;
        let (empty_hits, _) = search_with_admit(
            &hidden_masked,
            &Search {
                pred: hidden_pred,
                query: &q4,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
            &mut |b| {
                del_only_peak = del_only_peak.max(b);
                Ok(())
            },
        )
        .unwrap();
        assert!(empty_hits.is_empty());

        // 3) Masked store with 1 visible 2D vector + 64 distinct hidden base dimensions:
        //    a tight budget equal to `del_only_peak + oracle_peak` (strictly below what
        //    pre-admitting `p.by_dim.len()` = 65 dimensions would require) must still return
        //    the exact oracle mismatch error instead of `BudgetExceeded`.
        let mixed = Store::in_memory(StoreOptions::default());
        let mut mixed_nt =
            "<urn:s:vis2> <urn:emb> \"[1,0]\"^^<urn:x-sparkles:vector> .\n".to_string();
        mixed_nt.push_str(&hidden_nt);
        mixed
            .load(&[Source::from_bytes(
                mixed_nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        mixed.compact().unwrap();
        let mixed_masked = access_for("alice").masked(&mixed.snapshot()).unwrap();
        let mixed_pred = mixed_masked.lookup_iri("urn:emb").unwrap().0;

        let tight_limit = del_only_peak.saturating_add(oracle_peak);
        let raw_by_dim_charge =
            del_only_peak.saturating_add(((hidden_dims + 1) as u64) * (size_of::<usize>() as u64));
        assert!(
            tight_limit < raw_by_dim_charge,
            "tight_limit ({tight_limit}) must be strictly below unfiltered by_dim charge ({raw_by_dim_charge})"
        );

        let mut mixed_peak = 0u64;
        let mixed_err = search_with_admit(
            &mixed_masked,
            &Search {
                pred: mixed_pred,
                query: &q4,
                k: 5,
                metric: Metric::Cosine,
                graph: &all_graphs,
                dedup: false,
                distinct_subject: false,
                subjects: None,
                mode: SearchMode::default(),
            },
            &|| Ok(()),
            &mut |b| {
                mixed_peak = mixed_peak.max(b);
                if b > tight_limit {
                    return Err(Error::BudgetExceeded(crate::Budget {
                        kind: crate::BudgetKind::Memory,
                        limit: tight_limit,
                        requested: b,
                    }));
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(mixed_err.to_string(), oracle_err);
        assert_eq!(
            mixed_peak, tight_limit,
            "hidden dimensions must not add any bytes to mismatch dimension scratch"
        );
    }

    /// Graph-filter fixture for cached frozen-node membership: node `i` (subject
    /// `urn:m:{i}`) has a row in `urn:g:{i % 4}`, every tenth node a second row of the same
    /// pair in `urn:g:dup`, and nodes 1 to 3 a third row in the sparse `urn:g:rare`.
    struct MemberFixture {
        store: Store,
        pred: u64,
        lits: Vec<String>,
        vecs: Vec<Vec<f32>>,
    }

    fn member_quad(subject: &str, lit: &str, g: &str) -> String {
        format!("<{subject}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> <{g}> .\n")
    }

    fn member_fixture(n: usize, m: usize, ef: usize, seed: u64) -> MemberFixture {
        let dim = 8;
        let vecs: Vec<Vec<f32>> = clustered_vecs(n, dim, 10, seed)
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        let lits: Vec<String> = vecs.iter().map(|v| crate::vector::canonical(v)).collect();
        let store = Store::in_memory(StoreOptions::default());
        store.sequential_vector_builds(true);
        store.pause_vector_catch_up(true);
        let mut nq = String::new();
        for (i, lit) in lits.iter().enumerate() {
            let s = format!("urn:m:{i:05}");
            nq.push_str(&member_quad(&s, lit, &format!("urn:g:{}", i % 4)));
            if i % 10 == 0 {
                nq.push_str(&member_quad(&s, lit, "urn:g:dup"));
            }
            if (1..=3).contains(&i) {
                nq.push_str(&member_quad(&s, lit, "urn:g:rare"));
            }
        }
        store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        store.compact().unwrap();
        let cfg = crate::vector::VectorIndexConfig {
            hnsw: Some(crate::vector::HnswConfig {
                m,
                ef_construction: ef.max(32),
                ef_search: ef,
            }),
            exact_threshold: 0,
            metric: Metric::Cosine,
            ..crate::vector::VectorIndexConfig::new("urn:emb", dim)
        };
        store.create_vector_index("emb", cfg).unwrap();
        assert_eq!(store.wait_vector_index("emb").unwrap().state, "ready");
        let pred = store.snapshot().lookup_iri("urn:emb").unwrap().0;
        MemberFixture {
            store,
            pred,
            lits,
            vecs,
        }
    }

    fn member_update(store: &Store, op: &str, quads: &[(usize, &str, &str)]) {
        let mut u = format!("{op} DATA {{\n");
        for (i, lit, g) in quads {
            u.push_str(&format!(
                "GRAPH <{g}> {{ <urn:m:{i:05}> <urn:emb> \"{lit}\"^^<urn:x-sparkles:vector> }}\n"
            ));
        }
        u.push('}');
        crate::sparql::update::update(store, &u, &crate::sparql::QueryOptions::default()).unwrap();
    }

    fn graph_ids(snap: &Snapshot, names: &[&str]) -> Vec<u64> {
        names
            .iter()
            .map(|n| snap.lookup_iri(n).unwrap().0)
            .collect()
    }

    /// Nodes and accepted rows of the mask built the way `plan_ann` did before frozen
    /// membership was cached: every frozen node's rows against the scope and the hashed
    /// deletions, then every live node's delta rows.
    fn direct_mask(
        snap: &Snapshot,
        b: &Built,
        live: &LiveState,
        q: &Search<'_>,
    ) -> (Vec<u32>, u64) {
        let pi = Perm::Pso.index();
        let lo = [q.pred, 0, 0, 0];
        let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
        let del = &snap.delta.del[pi];
        let tomb = Tombstones::new(del, q.pred, del.count_between(&lo, &hi));
        tomb.materialize(0, &|| Ok(()), &mut |_| Ok(())).unwrap();
        let ctx = Ctx {
            snap,
            q,
            qnorm: norm(q.query),
            deleted: &tomb,
        };
        let mut nodes = Vec::new();
        let mut rows = 0u64;
        let mut ex = 0usize;
        for (xi, &r) in b.node_rows.iter().enumerate() {
            let n = ctx
                .count_run_accepted(&b.segment, r as usize, q.dedup, &mut ex, &|| Ok(()))
                .unwrap();
            if n > 0 {
                nodes.push(xi as u32);
                rows += n;
            }
        }
        for j in 0..live.nodes() {
            let x = live.base() + j as u32;
            let n = ctx
                .count_live_accepted(live, x, q.dedup, &mut ex, &|| Ok(()))
                .unwrap();
            if n > 0 {
                nodes.push(x);
                rows += n;
            }
        }
        (nodes, rows)
    }

    type PlannedMask = std::result::Result<Option<(Vec<u32>, u64)>, Option<&'static str>>;

    /// `plan_ann` on `snap` with the deletions probed (as an HNSW search with many
    /// deletions does), its mask as node list and accepted rows, the membership it built
    /// for the cache, and the direct oracle.
    fn plan_vs_direct(
        snap: &Snapshot,
        b: &Built,
        q: &Search<'_>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> (PlannedMask, Option<Arc<FrozenMembership>>, (Vec<u32>, u64)) {
        let pi = Perm::Pso.index();
        let lo = [q.pred, 0, 0, 0];
        let hi = [q.pred, u64::MAX, u64::MAX, u64::MAX];
        let del = &snap.delta.del[pi];
        let tomb = Tombstones::new(del, q.pred, del.count_between(&lo, &hi));
        let ctx = Ctx {
            snap,
            q,
            qnorm: norm(q.query),
            deleted: &tomb,
        };
        let live = b.live.read();
        let total = b.graph.as_ref().unwrap().nodes + live.nodes();
        let mut fill = None;
        let planned = plan_ann(
            &ctx,
            b,
            &b.segment,
            &live,
            b.config.hnsw.unwrap(),
            0,
            &|| Ok(()),
            admit,
            &mut fill,
        )
        .unwrap();
        let got = planned.map(|p| {
            p.mask.map(|m| {
                let nodes: Vec<u32> = (0..total as u32).filter(|&x| m.get(x)).collect();
                assert_eq!(nodes.len(), m.count(), "mask count matches its bits");
                (nodes, p.accepted_rows)
            })
        });
        let direct = direct_mask(snap, b, &live, q);
        (got, fill, direct)
    }

    fn member_search<'a>(
        pred: u64,
        query: &'a [f32],
        graph: &'a (dyn Fn(u64) -> bool + Sync),
        dedup: bool,
        distinct_subject: bool,
        exact: bool,
    ) -> Search<'a> {
        Search {
            pred,
            query,
            k: 10,
            metric: Metric::Cosine,
            graph,
            dedup,
            distinct_subject,
            subjects: None,
            mode: SearchMode { exact, ef: None },
        }
    }

    /// Cached frozen membership is built once per graph scope and reused by distinct
    /// query vectors, by older pinned snapshots and by later snapshots, whose deletions
    /// (including one of two rows of a pair in two accepted graphs), re-insertions and
    /// live nodes are applied on top; every mask matches the direct scan exactly.
    #[test]
    fn membership_cache_reuses_scope_across_queries_snapshots_and_deltas() {
        let fx = member_fixture(2_000, 8, 32, 77);
        let pred = fx.pred;
        let snap0 = fx.store.snapshot();
        let gv = &snap0.generation.vectors;
        let b = gv.built("emb").unwrap();
        let gs = graph_ids(
            &snap0,
            &[
                "urn:g:0",
                "urn:g:1",
                "urn:g:2",
                "urn:g:3",
                "urn:g:dup",
                "urn:g:rare",
            ],
        );
        let (g0, g1, g2, gdup, grare) = (gs[0], gs[1], gs[2], gs[4], gs[5]);
        let scope = move |g: u64| g == g0 || g == g1 || g == gdup;
        let query: Vec<f32> = fx.vecs[0].clone();
        let mut ok = |_| Ok(());

        // First plan of the scope builds the membership; the next reuses it.
        let q = member_search(pred, &query, &scope, false, false, false);
        let (got, fill, direct) = plan_vs_direct(&snap0, &b, &q, &mut ok);
        assert_eq!(got, Ok(Some(direct)));
        let fill = fill.expect("an uncached scope builds membership");
        assert!(gv.keep_membership(&b, fill, budget()));
        let st = b.membership.stats();
        assert_eq!((st.builds, st.hits, st.entries), (1, 0, 1));
        assert!(st.bytes >= NodeMask::bytes_for(2_000).unwrap());
        for dedup in [false, true] {
            let q = member_search(pred, &fx.vecs[7], &scope, dedup, false, false);
            let (got, fill, direct) = plan_vs_direct(&snap0, &b, &q, &mut ok);
            assert!(fill.is_none(), "a cached scope builds nothing");
            assert_eq!(got, Ok(Some(direct)));
        }
        assert_eq!(b.membership.stats().hits, 2);

        // Deletions: node 4's only row (cleared), node 10's accepted duplicate row while
        // its other row is excluded (cleared), node 20's duplicate row while its g:0 row
        // stays (kept, one row fewer), both rows of node 40 (cleared) and node 6's row in
        // an excluded graph (no change).
        let l = &fx.lits;
        member_update(
            &fx.store,
            "DELETE",
            &[
                (4, &l[4], "urn:g:0"),
                (10, &l[10], "urn:g:dup"),
                (20, &l[20], "urn:g:dup"),
                (40, &l[40], "urn:g:0"),
                (40, &l[40], "urn:g:dup"),
                (6, &l[6], "urn:g:2"),
            ],
        );
        let snap1 = fx.store.snapshot();
        for dedup in [false, true] {
            let q = member_search(pred, &fx.vecs[11], &scope, dedup, false, false);
            let (got, fill, direct) = plan_vs_direct(&snap1, &b, &q, &mut ok);
            assert!(fill.is_none());
            let (nodes, rows) = got.unwrap().unwrap();
            assert_eq!((&nodes, rows), (&direct.0, direct.1), "dedup {dedup}");
            let node_of = |i: usize| {
                let s = snap1.lookup_iri(&format!("urn:m:{i:05}")).unwrap().0;
                let r = b.segment.subject_rows(s).start as u32;
                b.node_rows.iter().position(|&x| x == r).unwrap() as u32
            };
            for gone in [4, 10, 40] {
                assert!(nodes.binary_search(&node_of(gone)).is_err(), "node {gone}");
            }
            for kept in [20, 0, 1] {
                assert!(nodes.binary_search(&node_of(kept)).is_ok(), "node {kept}");
            }
        }
        // The pinned older snapshot reuses the same membership without the deletions.
        let q = member_search(pred, &fx.vecs[12], &scope, false, false, false);
        let (got, fill, direct) = plan_vs_direct(&snap0, &b, &q, &mut ok);
        assert!(fill.is_none());
        assert_eq!(got, Ok(Some(direct)));

        // Controls before any live node: an all-graph search needs no mask, and a sparse
        // scope is routed to the exact scan before any mask, so neither touches the cache.
        let st = b.membership.stats();
        let all = |_: u64| true;
        let rare = move |g: u64| g == grare;
        for (graph, method) in [
            (&all as &(dyn Fn(u64) -> bool + Sync), "hnsw"),
            (&rare, "exact"),
        ] {
            let (_, info) = search(
                &snap1,
                &member_search(pred, &fx.vecs[30], graph, false, false, false),
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(info.method, method, "{info:?}");
        }
        let st2 = b.membership.stats();
        assert_eq!((st2.builds, st2.hits), (st.builds, st.hits));

        // Re-insert node 4's row, move node 10's vector into accepted g:1, and add new
        // pairs in accepted and excluded graphs; live nodes come from catch-up.
        member_update(
            &fx.store,
            "INSERT",
            &[(4, &l[4], "urn:g:0"), (10, &l[10], "urn:g:1")],
        );
        let mut nq = String::new();
        for j in 0..120usize {
            let v: Vec<f32> = fx.vecs[j]
                .iter()
                .map(|x| x + 0.01 * (j as f32 + 1.0))
                .collect();
            let lit = crate::vector::canonical(&v);
            let g = if j % 2 == 0 { "urn:g:1" } else { "urn:g:3" };
            nq.push_str(&member_quad(&format!("urn:new:{j:04}"), &lit, g));
        }
        fx.store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let snap2 = fx.store.snapshot();
        let q = member_search(pred, &fx.vecs[13], &scope, false, false, false);
        let (got, _, direct) = plan_vs_direct(&snap2, &b, &q, &mut ok);
        assert_eq!(got, Ok(Some(direct)));
        crate::vector::live::catch_up(&snap2, &b, &|| false);
        assert!(b.live.read().nodes() >= 120);
        for dedup in [false, true] {
            let q = member_search(pred, &fx.vecs[14], &scope, dedup, false, false);
            let (got, fill, direct) = plan_vs_direct(&snap2, &b, &q, &mut ok);
            assert!(fill.is_none());
            assert_eq!(got, Ok(Some(direct)), "dedup {dedup}");
        }
        // Older snapshots ignore live nodes their delta lacks.
        let q = member_search(pred, &fx.vecs[15], &scope, false, false, false);
        let (got, _, direct) = plan_vs_direct(&snap1, &b, &q, &mut ok);
        assert_eq!(got, Ok(Some(direct)));
        assert_eq!(b.membership.stats().builds, 1, "one scope, one build");

        // Distinct query vectors through the full search: exact parity of the filter,
        // no deleted or excluded rows, recall against the exact oracle, and one build.
        let hits_before = b.membership.stats().hits;
        let mut recall = 0.0;
        let queries = 12;
        for qi in 0..queries {
            let qv: Vec<f32> = fx.vecs[100 + qi].iter().map(|x| x * 0.9 + 0.05).collect();
            for (dedup, distinct) in [(false, false), (true, false), (false, true)] {
                let (got, info) = search(
                    &snap2,
                    &member_search(pred, &qv, &scope, dedup, distinct, false),
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(info.method, "hnsw", "{info:?}");
                assert_eq!(got.len(), 10);
                for h in &got {
                    assert!(scope(h.g));
                    assert!(
                        !snap2.delta.del[Perm::Pso.index()].contains(&[pred, h.s, h.o, h.g]),
                        "a deleted row is never returned"
                    );
                }
                if distinct {
                    let mut ss: Vec<u64> = got.iter().map(|h| h.s).collect();
                    ss.sort_unstable();
                    ss.dedup();
                    assert_eq!(ss.len(), got.len(), "distinct subjects");
                }
                let (exact, _) = search(
                    &snap2,
                    &member_search(pred, &qv, &scope, dedup, distinct, true),
                    &|| Ok(()),
                )
                .unwrap();
                recall += hit_recall(&got, &exact);
            }
        }
        let recall = recall / (queries * 3) as f64;
        assert!(recall >= 0.9, "filtered recall@10 = {recall:.3}");
        let st = b.membership.stats();
        assert_eq!(st.builds, 1);
        assert_eq!(st.hits - hits_before, (queries * 3) as u64);

        // After catch-up the live nodes lift the sparse scope's safe upper bound, so the
        // planner confirms it with a mask (built once, then reused) before routing it to
        // the exact scan.
        let rare = move |g: u64| g == grare;
        for qi in 0..2 {
            let (got, info) = search(
                &snap2,
                &member_search(pred, &fx.vecs[30 + qi], &rare, false, false, false),
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(info.method, "exact", "{info:?}");
            assert!(got.iter().all(|h| h.g == grare));
        }
        let st2 = b.membership.stats();
        assert!(st2.builds <= st.builds + 1, "{st2:?}");
        assert_eq!(st2.entries, 2);
        let _ = g2;
    }

    /// Budgets: a query budget that refuses the membership falls back to the direct scan
    /// with the same mask; the generation budget refuses or keeps an entry; growth that
    /// needs the room drops it; and scopes beyond the cap evict the least recently used.
    #[test]
    fn membership_cache_respects_query_and_generation_budgets() {
        let fx = member_fixture(1_200, 6, 24, 91);
        let pred = fx.pred;
        let snap = fx.store.snapshot();
        let gv = &snap.generation.vectors;
        let b = gv.built("emb").unwrap();
        let gs = graph_ids(
            &snap,
            &["urn:g:0", "urn:g:1", "urn:g:2", "urn:g:3", "urn:g:dup"],
        );
        let (g0, g1) = (gs[0], gs[1]);
        let scope = move |g: u64| g == g0 || g == g1;
        let mask_bytes = NodeMask::bytes_for(1_200).unwrap();

        // The query budget admits the mask and the scope key but not a frozen mask.
        let q = member_search(pred, &fx.vecs[0], &scope, false, false, false);
        let mut peak = 0u64;
        let limit = mask_bytes + 16;
        let (got, fill, direct) = plan_vs_direct(&snap, &b, &q, &mut |bytes| {
            if bytes > limit {
                return Err(Error::BudgetExceeded(crate::Budget {
                    kind: crate::BudgetKind::Memory,
                    limit,
                    requested: bytes,
                }));
            }
            peak = peak.max(bytes);
            Ok(())
        });
        assert!(fill.is_none(), "a refused membership is not built");
        assert_eq!(got, Ok(Some(direct)));
        assert!(peak <= limit);
        assert_eq!(b.membership.stats().builds, 0);

        // Deletions do not change what the cache holds.
        let l = &fx.lits;
        member_update(&fx.store, "DELETE", &[(8, &l[8], "urn:g:0")]);
        let snap = fx.store.snapshot();

        // The generation budget refuses an entry with no room and keeps one with room.
        let (got, fill, direct) = plan_vs_direct(&snap, &b, &q, &mut |_| Ok(()));
        assert_eq!(got, Ok(Some(direct)));
        let m = fill.unwrap();
        let need = m.bytes();
        let used = gv.used_bytes();
        assert!(!gv.keep_membership(&b, m.clone(), used + need - 1));
        let st = b.membership.stats();
        assert_eq!((st.refused, st.entries, st.bytes), (1, 0, 0));
        assert!(gv.keep_membership(&b, m, used + need));
        assert_eq!(b.membership.stats().bytes, need);
        assert_eq!(gv.used_bytes(), used + need);
        let (got, fill, direct) = plan_vs_direct(&snap, &b, &q, &mut |_| Ok(()));
        assert!(fill.is_none());
        assert_eq!(got, Ok(Some(direct)));

        // Live-layer growth that needs the room drops cached membership.
        let r = gv.reserve_live_growth(used + need, need, |room| room);
        assert_eq!(b.membership.stats().bytes, 0);
        assert_eq!(
            gv.used_bytes(),
            used + need,
            "the room went to the reservation"
        );
        drop(r);
        assert_eq!(gv.used_bytes(), used);

        // More scopes than the cap: the least recently used is dropped.
        let plan_scope = |ex: u64| {
            let sc = move |g: u64| g != ex;
            let q = member_search(pred, &fx.vecs[3], &sc, false, false, false);
            let (got, fill, direct) = plan_vs_direct(&snap, &b, &q, &mut |_| Ok(()));
            assert_eq!(got, Ok(Some(direct)));
            fill
        };
        for &ex in &gs {
            let fill = plan_scope(ex).expect("a new scope");
            assert!(gv.keep_membership(&b, fill, budget()));
        }
        assert_eq!(
            b.membership.stats().entries,
            crate::vector::index::MAX_MEMBERSHIP_SCOPES
        );
        assert!(plan_scope(gs[0]).is_some(), "the oldest scope was dropped");
        assert!(plan_scope(gs[4]).is_none(), "the newest scope is kept");
    }

    /// Searches racing a catch-up of the live layer and each other: each sees only its
    /// own snapshot's rows, keeps cached membership under the budget lock without
    /// deadlocking against growth reservations, and the final mask matches the direct
    /// scan.
    #[test]
    fn membership_cache_with_concurrent_catch_up() {
        let fx = member_fixture(1_500, 8, 32, 123);
        let pred = fx.pred;
        let l = &fx.lits;
        member_update(
            &fx.store,
            "DELETE",
            &[
                (0, &l[0], "urn:g:0"),
                (1, &l[1], "urn:g:1"),
                (20, &l[20], "urn:g:dup"),
            ],
        );
        let mut nq = String::new();
        for j in 0..1_200usize {
            let v: Vec<f32> = fx.vecs[j]
                .iter()
                .map(|x| x - 0.02 * (j % 7) as f32)
                .collect();
            let g = format!("urn:g:{}", j % 4);
            nq.push_str(&member_quad(
                &format!("urn:new:{j:04}"),
                &crate::vector::canonical(&v),
                &g,
            ));
        }
        fx.store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let snap = fx.store.snapshot();
        let b = snap.generation.vectors.built("emb").unwrap();
        let gs = graph_ids(&snap, &["urn:g:0", "urn:g:1", "urn:g:dup"]);
        let scope = move |g: u64| gs.contains(&g);
        let del = &snap.delta.del[Perm::Pso.index()];
        std::thread::scope(|ts| {
            ts.spawn(|| crate::vector::live::catch_up(&snap, &b, &|| false));
            for t in 0..3usize {
                let (snap, vecs, scope) = (&snap, &fx.vecs, &scope);
                ts.spawn(move || {
                    for qi in 0..15usize {
                        let qv: Vec<f32> = vecs[200 + t * 50 + qi]
                            .iter()
                            .map(|x| x + 0.003 * t as f32)
                            .collect();
                        let (got, info) = search(
                            snap,
                            &member_search(pred, &qv, scope, qi % 2 == 0, false, false),
                            &|| Ok(()),
                        )
                        .unwrap();
                        assert_eq!(info.method, "hnsw", "{info:?}");
                        assert_eq!(got.len(), 10);
                        for h in &got {
                            assert!(scope(h.g));
                            assert!(!del.contains(&[pred, h.s, h.o, h.g]));
                        }
                    }
                });
            }
        });
        assert!(b.live.read().nodes() >= 1_200);
        let st = b.membership.stats();
        assert!(
            st.entries == 1 && st.builds >= 1 && st.builds + st.hits >= 45,
            "{st:?}"
        );
        let q = member_search(pred, &fx.vecs[5], &scope, false, false, false);
        let (got, _, direct) = plan_vs_direct(&snap, &b, &q, &mut |_| Ok(()));
        assert_eq!(got, Ok(Some(direct)));
    }

    /// An HNSW search of a predicate with many more deletions than it reads rows probes
    /// the delta and never admits a hashed deletion set; its results exclude every
    /// deleted row and keep their recall, and the exact fallback still hashes them.
    #[test]
    fn hnsw_search_probes_many_deletions_without_hashing_them() {
        let fx = member_fixture(2_400, 4, 16, 2718);
        let pred = fx.pred;
        let l = &fx.lits;
        // 600 deletions: more than `2 * PROBE_READS_PER_NODE * m * ef` (256), and fewer
        // than half the nodes, so an all-graph search stays on the unmasked graph.
        let dels: Vec<(usize, &str, String)> = (0..600usize)
            .map(|i| {
                (
                    i * 4 + 1,
                    l[i * 4 + 1].as_str(),
                    format!("urn:g:{}", (i * 4 + 1) % 4),
                )
            })
            .collect();
        let refs: Vec<(usize, &str, &str)> = dels
            .iter()
            .map(|(i, lit, g)| (*i, *lit, g.as_str()))
            .collect();
        member_update(&fx.store, "DELETE", &refs);
        let snap = fx.store.snapshot();
        let del = &snap.delta.del[Perm::Pso.index()];
        assert_eq!(
            del.count_between(&[pred, 0, 0, 0], &[pred, u64::MAX, u64::MAX, u64::MAX]),
            600
        );
        let set_bytes = table_bytes(table_capacity(600), size_of::<[u64; 3]>()) as u64;
        let all = |_: u64| true;
        let mut recall = 0.0;
        for qi in 0..10usize {
            let qv: Vec<f32> = fx.vecs[1_000 + qi].iter().map(|x| x + 0.01).collect();
            let mut peak = 0u64;
            let (got, info) = search_with_admit(
                &snap,
                &member_search(pred, &qv, &all, false, false, false),
                &|| Ok(()),
                &mut |bytes| {
                    peak = peak.max(bytes);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(info.method, "hnsw", "{info:?}");
            assert_eq!(info.deleted, 600);
            assert!(
                peak < set_bytes,
                "peak {peak} admitted a hashed set of {set_bytes}"
            );
            for h in &got {
                assert!(!del.contains(&[pred, h.s, h.o, h.g]));
            }
            let mut exact_peak = 0u64;
            let (exact, einfo) = search_with_admit(
                &snap,
                &member_search(pred, &qv, &all, false, false, true),
                &|| Ok(()),
                &mut |bytes| {
                    exact_peak = exact_peak.max(bytes);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(einfo.method, "exact");
            assert!(
                exact_peak >= set_bytes,
                "the exact scan hashes the deletions"
            );
            recall += hit_recall(&got, &exact);
        }
        let recall = recall / 10.0;
        assert!(
            recall >= 0.9,
            "recall@10 with probed deletions = {recall:.3}"
        );
    }

    #[test]
    fn sparse_seeks_preserve_graph_and_subject_runs_across_updates() {
        let store = Store::in_memory(StoreOptions::default());
        let load = |prefix: &str, n: usize| {
            let mut nq = String::new();
            for i in 0..n {
                let s = format!("urn:{prefix}:{i:05}");
                let lit = if i % 2 == 0 { "[1,0]" } else { "[0,1]" };
                nq.push_str(&member_quad(
                    &s,
                    lit,
                    if i % 128 == 0 {
                        "urn:g:rare"
                    } else {
                        "urn:g:other"
                    },
                ));
                if i % 256 == 0 {
                    nq.push_str(&member_quad(&s, lit, "urn:g:second"));
                    nq.push_str(&member_quad(&s, "[1,1]", "urn:g:rare"));
                }
            }
            store
                .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
                .unwrap();
        };
        load("base", 4096);
        store.compact().unwrap();
        let old = store.snapshot();
        load("delta", 4096);
        let snap = store.snapshot();
        let pred = snap.lookup_iri("urn:emb").unwrap().0;
        let rare = snap.lookup_iri("urn:g:rare").unwrap().0;
        let second = snap.lookup_iri("urn:g:second").unwrap().0;
        let mut subjects = [
            "urn:base:00000",
            "urn:delta:00000",
            "urn:delta:00000",
            "urn:delta:00128",
        ]
        .map(|s| snap.lookup_iri(s).unwrap().0);
        subjects.sort_unstable();
        let count = snap.delta.ins[Perm::Pso.index()].len();
        let graph_calls = AtomicUsize::new(0);
        let only_rare = |g| {
            graph_calls.fetch_add(1, Ordering::Relaxed);
            g == rare
        };
        let both = |g| {
            graph_calls.fetch_add(1, Ordering::Relaxed);
            g == rare || g == second
        };
        for (graph, filter, expected) in [
            (&only_rare as &(dyn Fn(u64) -> bool + Sync), None, 48),
            (&both, None, 64),
            (&both, Some(subjects.as_slice()), 4),
        ] {
            let mut q = member_search(pred, &[1., 0.], graph, false, false, true);
            q.k = 256;
            q.subjects = filter;
            let mut selected = Vec::new();
            visit_inserted(&snap, &q, count, &|| Ok(()), |k| {
                selected.push(k);
                Ok(())
            })
            .unwrap();
            let oracle: Vec<_> = snap.delta.ins[Perm::Pso.index()]
                .iter()
                .copied()
                .filter(|k| graph(k[3]) && filter.is_none_or(|ids| ids.contains(&k[1])))
                .collect();
            assert_eq!(selected, oracle);
            assert_eq!(selected.len(), expected);
            for distinct in [false, true] {
                for dedup in [false, true] {
                    q.dedup = dedup;
                    q.distinct_subject = distinct;
                    graph_calls.store(0, Ordering::Relaxed);
                    let (hits, info) = search(&snap, &q, &|| Ok(())).unwrap();
                    assert_eq!(info.inserted, expected as u64);
                    assert!(graph_calls.load(Ordering::Relaxed) < 100);
                    let mut full = member_search(pred, &[1., 0.], &|_| true, false, false, true);
                    full.k = 10000;
                    let (mut exhaustive, _) = search(&snap, &full, &|| Ok(())).unwrap();
                    exhaustive
                        .retain(|h| graph(h.g) && filter.is_none_or(|ids| ids.contains(&h.s)));
                    let mut seen = FxHashSet::default();
                    exhaustive.retain(|h| {
                        !distinct && !dedup || seen.insert((h.s, if distinct { 0 } else { h.o }))
                    });
                    let key = |h: &Hit| (h.s, h.o, h.g, h.score.to_bits());
                    assert!(hits.iter().map(key).eq(exhaustive.iter().map(key)));
                    if !distinct && !dedup && filter.is_none() && expected == 48 {
                        let (then, _) = search(&old, &q, &|| Ok(())).unwrap();
                        assert_eq!((then.len(), hits.len()), (48, 96));
                        let inspected = snap.perm(Perm::Gspo).count(&snap.cache, &[rare]).unwrap();
                        assert_eq!(inspected, info.scored);
                        eprintln!(
                            "graph seek inspected {inspected} base + {} delta rows out of {} + {}",
                            selected.len(),
                            info.rows,
                            count
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn packed_and_full_recall_peak_and_pinned_publication() {
        use crate::vector::{
            Quantization,
            index::{BuildCtl, Outcome, build_index},
        };
        use std::time::{Duration, Instant};
        for dim in [32, 384, 768] {
            let vectors = clustered_vecs(512, dim, 8, 191);
            let (store, pred, _) = indexed_clustered_store(&vectors, Metric::Cosine, 12, 64);
            store.pause_vector_catch_up(true);
            let pool =
                crate::sparql::pool::QueryPool::with_retained_capacity(1 << 20, 128 << 20).unwrap();
            store.bind_bulk_pool(&pool);
            let sampled = std::sync::atomic::AtomicU64::new(0);
            let sample = || {
                sampled.fetch_max(pool.domain_stats().retained_reserved, Ordering::Relaxed);
                false
            };
            let snap = store.snapshot();
            let gv = &snap.generation.vectors;
            let mut cfg = gv.built("emb").unwrap().config.clone();
            let ctl = BuildCtl {
                budget: budget(),
                progress: &|_| {},
                cancel: &sample,
                files: None,
                load: false,
                write: false,
                sequential: true,
                carry: None,
                carry_only: false,
            };
            let mut first_oracle = Vec::new();
            for mode in [Quantization::F32, Quantization::Sq8] {
                cfg.quantization = mode;
                let baseline = pool.domain_stats().retained_reserved;
                sampled.store(baseline, Ordering::Relaxed);
                let Outcome::Ready(build) = build_index(&snap, "emb", &cfg, &ctl, &|_| {}).unwrap()
                else {
                    panic!("build refused")
                };
                sample();
                let build_peak = sampled.load(Ordering::Relaxed) - baseline;
                assert!(build_peak >= build.bytes());
                gv.install(build.clone()).unwrap();
                let mut recall = 0.;
                let mut peak = 0;
                for (i, (_, v)) in vectors.iter().take(16).enumerate() {
                    let qv: Vec<_> = v.iter().map(|x| *x + 0.01).collect();
                    let mut q = member_search(pred, &qv, &|_| true, false, false, true);
                    let (oracle, _) = search(&snap, &q, &|| Ok(())).unwrap();
                    let exact: Vec<_> = oracle
                        .iter()
                        .map(|h| (h.s, h.o, h.g, h.score.to_bits()))
                        .collect();
                    if mode == Quantization::F32 {
                        first_oracle.push(exact);
                    } else {
                        assert_eq!(first_oracle[i], exact);
                    }
                    q.mode.exact = false;
                    let (got, info) = search_with_admit(&snap, &q, &|| Ok(()), &mut |b| {
                        peak = peak.max(b);
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(info.method, "hnsw");
                    recall += hit_recall(&got, &oracle);
                    for hit in got {
                        let row = build.segment.subject_rows(hit.s).start;
                        assert_eq!(
                            hit.score.to_bits(),
                            score(
                                q.metric,
                                &qv,
                                norm(&qv),
                                build.segment.row(row),
                                build.segment.norms[row]
                            )
                            .unwrap()
                            .to_bits()
                        );
                    }
                }
                let recall = recall / 16.;
                assert!(recall >= 0.90, "{dim} {mode:?} {recall}");
                let bytes = build
                    .graph
                    .as_ref()
                    .unwrap()
                    .quant
                    .as_ref()
                    .map_or(512 * dim * 4, |t| t.bytes() as usize);
                if mode == Quantization::Sq8 {
                    assert!(bytes < 512 * dim * 4);
                }
                eprintln!(
                    "dim={dim} mode={mode:?} recall@10={recall:.4} query_peak={peak} sampled_build_peak={build_peak} traversal_bytes={bytes} resident={}",
                    build.bytes()
                );
            }
            let add = |start: usize| {
                let mut data = String::new();
                for (i, (_, v)) in vectors.iter().enumerate().skip(start).take(16) {
                    data.push_str(&member_quad(
                        &format!("urn:new:{i}"),
                        &crate::vector::canonical(v),
                        "urn:g:0",
                    ));
                }
                store
                    .load(&[Source::from_bytes(
                        data.into_bytes(),
                        RdfFormat::NQuads,
                        None,
                    )])
                    .unwrap();
            };
            let b = gv.built("emb").unwrap();
            add(0);
            let current = store.snapshot();
            assert_eq!(crate::vector::live::catch_up(&current, &b, &|| false), 16);
            let pin = b.live.read().clone();
            let q = member_search(pred, &vectors[18].1, &|_| true, false, false, false);
            let (before, _) = search(&current, &q, &|| Ok(())).unwrap();
            gv.clear_result_cache();
            std::thread::scope(|scope| {
                let (entered, ready) = std::sync::mpsc::sync_channel(0);
                let (resume, wait) = std::sync::mpsc::sync_channel(0);
                let wait = std::sync::Mutex::new(wait);
                let paused = std::sync::atomic::AtomicBool::new(false);
                let (q, current) = (&q, &current);
                let reader = scope.spawn(move || {
                    search(current, q, &|| {
                        if !paused.swap(true, Ordering::Relaxed) {
                            entered.send(()).unwrap();
                            wait.lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(30))
                                .unwrap();
                        }
                        Ok(())
                    })
                    .unwrap()
                    .0
                });
                ready.recv_timeout(Duration::from_secs(10)).unwrap();
                add(16);
                let latest = store.snapshot();
                let query = &vectors[18].1;
                let exact = member_search(pred, query, &|_| true, false, false, true);
                let (visible, _) = search(&latest, &exact, &|| Ok(())).unwrap();
                let (mixed, info) = search(&latest, q, &|| Ok(())).unwrap();
                assert_eq!(info.pending, 16);
                let mixed_recall = hit_recall(&mixed, &visible);
                let start = Instant::now();
                let pending = crate::vector::live::overlay_split(&latest, &b);
                assert_eq!(pending, (16, 16));
                assert_eq!(crate::vector::live::catch_up(&latest, &b, &|| false), 16);
                let lag = start.elapsed();
                assert_eq!(crate::vector::live::overlay_split(&latest, &b), (32, 0));
                assert_eq!((pin.nodes(), b.live.read().nodes()), (16, 32));
                assert_eq!(gv.index_used_bytes(), b.bytes() + pin.bytes());
                let (updated, info) = search(&latest, q, &|| Ok(())).unwrap();
                assert_eq!(info.pending, 0);
                let updated_recall = hit_recall(&updated, &visible);
                assert!(
                    mixed_recall >= 0.9 && updated_recall >= 0.9,
                    "{mixed_recall} {updated_recall}"
                );
                sampled.store(0, Ordering::Relaxed);
                let rebuild = Instant::now();
                let Outcome::Ready(replacement) =
                    build_index(&latest, "emb", &cfg, &ctl, &|_| {}).unwrap()
                else {
                    panic!("rebuild refused")
                };
                sample();
                let rebuild_peak = sampled.load(Ordering::Relaxed);
                let publish = Instant::now();
                gv.install(replacement).unwrap();
                let delay = publish.elapsed();
                assert_ne!(b.build_id, gv.built("emb").unwrap().build_id);
                let (after, _) = search(&latest, &exact, &|| Ok(())).unwrap();
                let key = |h: &Hit| (h.s, h.o, h.g, h.score.to_bits());
                assert!(visible.iter().map(key).eq(after.iter().map(key)));
                eprintln!(
                    "dim={dim} mixed_recall={mixed_recall} updated_recall={updated_recall} sampled_rebuild_peak={rebuild_peak} update_lag_us={} rebuild_us={} publication_us={} pinned_bytes={}",
                    lag.as_micros(),
                    publish.duration_since(rebuild).as_micros(),
                    delay.as_micros(),
                    pin.bytes()
                );
                resume.send(()).unwrap();
                let got = reader.join().unwrap();
                assert!(
                    before
                        .iter()
                        .zip(&got)
                        .all(|(a, b)| (a.s, a.o, a.g, a.score.to_bits())
                            == (b.s, b.o, b.g, b.score.to_bits()))
                );
                assert_eq!(got.len(), before.len());
            });
            drop(pin);
            assert_eq!(gv.index_used_bytes(), gv.built("emb").unwrap().bytes());
        }
    }
}
