//! Node similarity over distinct outgoing neighbour sets. Call-owned fixed workspaces
//! are reused across contiguous source ranges; every retained output capacity is admitted.
use super::memory::{self, Buffer, Reservation, Work};
use super::{Control, Csr, Graph, Par, bad};
use crate::{Error, Result};
use std::cmp::Ordering as Cmp;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Jaccard,
    Overlap,
    Cosine,
}
#[derive(Clone, Debug)]
pub struct Params {
    pub metric: Metric,
    pub top_k: usize,
    pub similarity_cutoff: f64,
    /// Nodes with fewer neighbours are left out.
    pub degree_cutoff: usize,
    /// The most distinct ordered candidate pairs one run examines, before filters.
    pub max_pairs: u64,
}
impl Default for Params {
    fn default() -> Self {
        Self {
            metric: Metric::Jaccard,
            top_k: 10,
            similarity_cutoff: 1e-42,
            degree_cutoff: 1,
            max_pairs: 10_000_000,
        }
    }
}

// Data drops before its reservation, including partial construction and unwind.
struct DistinctCsr {
    csr: Csr,
    _reservation: Reservation,
}
impl Deref for DistinctCsr {
    type Target = Csr;
    fn deref(&self) -> &Csr {
        &self.csr
    }
}
fn distinct(c: &Csr, ctl: &Control) -> Result<Option<DistinctCsr>> {
    let mut work = Work::new(ctl)?;
    let mut repeat = false;
    'detect: for u in 0..c.n() as u32 {
        work.tick("similarity-distinct-detect")?;
        for pair in c.row(u).windows(2) {
            work.tick("similarity-distinct-detect")?;
            if pair[0] == pair[1] {
                repeat = true;
                break 'detect;
            }
        }
    }
    if !repeat {
        return Ok(None);
    }
    let offsets = c
        .n()
        .checked_add(1)
        .ok_or_else(|| bad("nodeSimilarity", "offset count overflows"))?;
    let bytes = memory::sum(&[
        memory::bytes::<u64>(offsets)?,
        memory::bytes::<u32>(c.nnz())?,
    ])?;
    let mut owned = DistinctCsr {
        csr: Csr::default(),
        _reservation: Reservation::new(ctl, bytes)?,
    };
    owned.csr.off = memory::allocate("similarity-distinct-offsets", offsets, ctl)?;
    for _ in 0..offsets {
        work.tick("similarity-distinct-fill")?;
        owned.csr.off.push(0);
    }
    owned.csr.adj = memory::allocate("similarity-distinct-adjacency", c.nnz(), ctl)?;
    for u in 0..c.n() as u32 {
        work.tick("similarity-distinct-copy")?;
        let start = owned.csr.adj.len();
        for &v in c.row(u) {
            work.tick("similarity-distinct-copy")?;
            if owned.csr.adj.len() == start || owned.csr.adj.last() != Some(&v) {
                owned.csr.adj.push(v);
            }
        }
        owned.csr.off[u as usize + 1] = u64::try_from(owned.csr.adj.len())
            .map_err(|_| bad("nodeSimilarity", "offset overflows"))?;
    }
    ctl.check()?;
    Ok(Some(owned))
}

type Pair = (u32, u32, f64);
type Candidate = (u32, f64);
struct Scratch {
    count: Buffer<u32>,
    touched: Buffer<u32>,
    heap: Buffer<Candidate>,
}
struct Workspace {
    scratch: Option<Scratch>,
    output: Buffer<Pair>,
    error: Option<Error>,
    lo: u32,
    hi: u32,
    limit: usize,
}

fn range(n: usize, w: usize, i: usize) -> Result<(usize, usize)> {
    let base = n / w;
    let rest = n % w;
    let lo = base
        .checked_mul(i)
        .and_then(|v| v.checked_add(i.min(rest)))
        .ok_or_else(|| bad("nodeSimilarity", "range overflows"))?;
    let hi = lo
        .checked_add(base + usize::from(i < rest))
        .ok_or_else(|| bad("nodeSimilarity", "range overflows"))?;
    Ok((lo, hi))
}
fn dimension(n: usize) -> Result<()> {
    if n >= u32::MAX as usize {
        return Err(bad("nodeSimilarity", "more than 4 billion nodes"));
    }
    Ok(())
}
fn admit_pairs(pairs: &AtomicU64, count: usize, max: u64) -> Result<()> {
    let count =
        u64::try_from(count).map_err(|_| bad("nodeSimilarity", "candidate count overflows"))?;
    pairs.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(count).filter(|&v|v<=max))
        .map(|_|()).map_err(|_|bad("nodeSimilarity",format!("more than {max} candidate pairs; raise algo:maxPairs, or project fewer predicates")))
}

enum Failed {
    Original(Error),
    Stopped,
}
impl From<Error> for Failed {
    fn from(e: Error) -> Self {
        Self::Original(e)
    }
}
type WorkerResult<T> = std::result::Result<T, Failed>;
struct Poll<'a> {
    work: Work<'a>,
    stop: &'a AtomicBool,
    left: usize,
}
impl<'a> Poll<'a> {
    fn new(ctl: &'a Control, stop: &'a AtomicBool) -> WorkerResult<Self> {
        if stop.load(Ordering::Acquire) {
            return Err(Failed::Stopped);
        }
        Ok(Self {
            work: Work::new(ctl)?,
            stop,
            left: super::CHECK_EVERY,
        })
    }
    fn tick(&mut self, phase: &'static str) -> WorkerResult<()> {
        self.work.tick(phase)?;
        self.left -= 1;
        if self.left == 0 {
            self.left = super::CHECK_EVERY;
            if self.stop.load(Ordering::Acquire) {
                return Err(Failed::Stopped);
            }
        }
        Ok(())
    }
}
// Less means better: larger similarity, then smaller destination ID.
fn rank(a: Candidate, b: Candidate) -> Cmp {
    b.1.total_cmp(&a.1).then(a.0.cmp(&b.0))
}
fn sift_down(
    heap: &mut [Candidate],
    len: usize,
    mut root: usize,
    poll: &mut Poll<'_>,
) -> WorkerResult<()> {
    loop {
        poll.tick("similarity-heap")?;
        let Some(left) = root
            .checked_mul(2)
            .and_then(|v| v.checked_add(1))
            .filter(|&v| v < len)
        else {
            return Ok(());
        };
        let right = left + 1;
        let worst = if right < len && rank(heap[right], heap[left]).is_gt() {
            right
        } else {
            left
        };
        if !rank(heap[worst], heap[root]).is_gt() {
            return Ok(());
        }
        heap.swap(root, worst);
        root = worst;
    }
}
fn select(
    heap: &mut Buffer<Candidate>,
    candidate: Candidate,
    poll: &mut Poll<'_>,
) -> WorkerResult<()> {
    poll.tick("similarity-select")?;
    if heap.len() < heap.capacity() {
        heap.push(candidate)?;
        let mut at = heap.len() - 1;
        while at > 0 {
            poll.tick("similarity-heap")?;
            let parent = (at - 1) / 2;
            if !rank(heap[at], heap[parent]).is_gt() {
                break;
            }
            heap.swap(at, parent);
            at = parent;
        }
    } else if !heap.is_empty() && rank(candidate, heap[0]).is_lt() {
        heap[0] = candidate;
        let len = heap.len();
        sift_down(heap, len, 0, poll)?;
    }
    Ok(())
}
fn best_first(heap: &mut [Candidate], poll: &mut Poll<'_>) -> WorkerResult<()> {
    let mut len = heap.len();
    while len > 1 {
        poll.tick("similarity-heap-sort")?;
        heap.swap(0, len - 1);
        len -= 1;
        sift_down(heap, len, 0, poll)?;
    }
    Ok(())
}
fn grow_output(
    output: &mut Buffer<Pair>,
    need: usize,
    limit: usize,
    ctl: &Control,
    poll: &mut Poll<'_>,
) -> WorkerResult<()> {
    if need <= output.capacity() {
        return Ok(());
    }
    if need > limit {
        return Err(bad("nodeSimilarity", "workspace output bound exceeded").into());
    }
    let capacity = output
        .capacity()
        .checked_mul(2)
        .map(|n| n.max(4).max(need).min(limit))
        .ok_or_else(|| bad("nodeSimilarity", "output growth overflows"))?;
    let mut next = Buffer::new("similarity-worker-output", capacity, ctl)?;
    for pair in output.drain() {
        poll.tick("similarity-output-move")?;
        next.push(pair)?;
    }
    ctl.check()?;
    *output = next;
    Ok(())
}
#[inline]
fn compute_sim(metric: Metric, du: usize, dv: usize, inter: usize) -> Result<f64> {
    let i = inter as f64;
    Ok(match metric {
        Metric::Jaccard => {
            i / (du
                .checked_add(dv)
                .ok_or_else(|| bad("nodeSimilarity", "degree sum overflows"))?
                as f64
                - i)
        }
        Metric::Overlap => i / du.min(dv) as f64,
        Metric::Cosine => {
            let denom = if du == dv {
                du as f64
            } else {
                ((du as f64) * (dv as f64)).sqrt()
            };
            i / denom
        }
    })
}

/// Exact smallest intersection `c` in `1..=du` that can reach `tau` against some
/// partner with `dv >= max(c, d_cut)` (for `Overlap`, against `dv >= du`), or `du + 1`
/// if no partner can reach `tau`.
fn min_inter_for_source(metric: Metric, du: usize, d_cut: usize, tau: f64) -> usize {
    if tau > 1.0 || du == 0 {
        return du.saturating_add(1);
    }
    if tau <= 0.0 {
        return 1;
    }
    let achieves = |c: usize| -> bool {
        let dv_min = match metric {
            Metric::Overlap => du,
            Metric::Jaccard | Metric::Cosine => c.max(d_cut),
        };
        let sim = match metric {
            Metric::Jaccard => c as f64 / (du + dv_min - c) as f64,
            Metric::Overlap => c as f64 / du as f64,
            Metric::Cosine => {
                let denom = if du == dv_min {
                    du as f64
                } else {
                    ((du as f64) * (dv_min as f64)).sqrt()
                };
                c as f64 / denom
            }
        };
        sim >= tau
    };
    if !achieves(du) {
        return du.saturating_add(1);
    }
    let mut lo = 1usize;
    let mut hi = du;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if achieves(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Exact inclusive partner degree range `[min_dv, max_dv]` for `Jaccard` and `Cosine`
/// given source degree `du`, `d_cut`, and `tau` in `(0, 1]`.
fn degree_bounds(metric: Metric, du: usize, d_cut: usize, tau: f64) -> (usize, usize) {
    let min_c = min_inter_for_source(metric, du, d_cut, tau);
    if min_c > du {
        return (1, 0);
    }
    let min_dv = min_c.max(d_cut);
    let max_dv = match metric {
        Metric::Jaccard => {
            if tau >= 1.0 {
                du
            } else {
                let est = (du as f64 / tau).floor();
                let mut hi = if est >= usize::MAX as f64 {
                    usize::MAX
                } else {
                    (est as usize).max(du)
                };
                while hi < usize::MAX && (du as f64 / (hi + 1) as f64) >= tau {
                    hi += 1;
                }
                while hi > du && (du as f64 / hi as f64) < tau {
                    hi -= 1;
                }
                hi
            }
        }
        Metric::Cosine => {
            if tau >= 1.0 {
                du
            } else {
                let est = (du as f64 / (tau * tau)).floor();
                let mut hi = if est >= usize::MAX as f64 {
                    usize::MAX
                } else {
                    (est as usize).max(du)
                };
                let ok = |dv: usize| -> bool {
                    let denom = if du == dv {
                        du as f64
                    } else {
                        ((du as f64) * (dv as f64)).sqrt()
                    };
                    (du as f64 / denom) >= tau
                };
                while hi < usize::MAX && ok(hi + 1) {
                    hi += 1;
                }
                while hi > du && !ok(hi) {
                    hi -= 1;
                }
                hi
            }
        }
        Metric::Overlap => usize::MAX,
    };
    (min_dv, max_dv)
}

/// Exact minimum integer intersection `c` in `1..=min(du, dv)` such that
/// `compute_sim(metric, du, dv, c) >= cur_tau`, or `min(du, dv) + 1` if impossible.
#[inline]
fn min_inter_pair(metric: Metric, du: usize, dv: usize, cur_tau: f64) -> usize {
    let max_c = du.min(dv);
    if cur_tau > 1.0 || max_c == 0 {
        return max_c.saturating_add(1);
    }
    if cur_tau <= 0.0 {
        return 1;
    }
    if cur_tau == 1.0 {
        return match metric {
            Metric::Jaccard | Metric::Cosine => {
                if du == dv {
                    du
                } else {
                    max_c.saturating_add(1)
                }
            }
            Metric::Overlap => max_c,
        };
    }
    let exact_ok = |c: usize| -> bool {
        let i = c as f64;
        let sim = match metric {
            Metric::Jaccard => i / ((du as f64 + dv as f64) - i),
            Metric::Overlap => i / max_c as f64,
            Metric::Cosine => {
                let denom = if du == dv {
                    du as f64
                } else {
                    ((du as f64) * (dv as f64)).sqrt()
                };
                i / denom
            }
        };
        sim >= cur_tau
    };
    let guess = match metric {
        Metric::Jaccard => (cur_tau * (du as f64 + dv as f64) / (1.0 + cur_tau)).floor(),
        Metric::Overlap => (cur_tau * max_c as f64).floor(),
        Metric::Cosine => {
            let denom = if du == dv {
                du as f64
            } else {
                ((du as f64) * (dv as f64)).sqrt()
            };
            (cur_tau * denom).floor()
        }
    };
    let mut c = (guess as usize).clamp(1, max_c);
    while c > 1 && exact_ok(c - 1) {
        c -= 1;
    }
    while c <= max_c && !exact_ok(c) {
        c += 1;
    }
    c
}

/// Exact intersection size of two sorted deduplicated slices, aborting early as soon as
/// reaching `min_req` becomes mathematically impossible. Uses galloping search when one
/// slice is much longer than the other.
fn intersect_bounded<'a>(
    mut a: &'a [u32],
    mut b: &'a [u32],
    min_req: usize,
    poll: &mut Poll<'_>,
) -> WorkerResult<Option<usize>> {
    if a.len() > b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    let la = a.len();
    let lb = b.len();
    if la < min_req {
        return Ok(None);
    }
    let mut inter = 0usize;
    if lb >= la.saturating_mul(8) {
        let mut ib = 0usize;
        for (ia, &target) in a.iter().enumerate() {
            poll.tick("similarity-intersections")?;
            if inter + (la - ia) < min_req || inter + (lb - ib) < min_req {
                return Ok(None);
            }
            if ib >= lb {
                break;
            }
            if b[ib] < target {
                let mut step = 1usize;
                let mut lo = ib;
                loop {
                    let next = lo.saturating_add(step);
                    if next < lb && b[next] < target {
                        lo = next;
                        step = step.saturating_mul(2);
                    } else {
                        break;
                    }
                }
                let hi = lo.saturating_add(step).saturating_add(1).min(lb);
                ib = lo + b[lo..hi].partition_point(|&v| v < target);
            }
            if ib < lb && b[ib] == target {
                inter += 1;
                ib += 1;
            }
        }
    } else {
        let mut ia = 0usize;
        let mut ib = 0usize;
        while ia < la && ib < lb {
            poll.tick("similarity-intersections")?;
            let rem = (la - ia).min(lb - ib);
            if inter + rem < min_req {
                return Ok(None);
            }
            let va = a[ia];
            let vb = b[ib];
            match va.cmp(&vb) {
                Cmp::Equal => {
                    inter += 1;
                    ia += 1;
                    ib += 1;
                }
                Cmp::Less => ia += 1,
                Cmp::Greater => ib += 1,
            }
        }
    }
    if inter >= min_req {
        Ok(Some(inter))
    } else {
        Ok(None)
    }
}

/// AllPairs prefix-filtered index over distinct outgoing rows ordered by ascending
/// target in-degree `(inn.deg(x), x)`.
///
/// Each qualifying node `u` keeps only its prefix of length `du - min_inter(u) + 1`,
/// pushing high-degree hubs into the unindexed suffix. Each target `x`'s inverted
/// posting list `inv_adj[inv_off[x]..inv_off[x + 1]]` is sorted by `(out.deg(v), v)` so
/// degree-range filters and degree-1 top-k queries slice in `O(log deg_in(x))`.
struct PrefixIndex {
    prefix_off: Buffer<u64>,
    prefix_adj: Buffer<u32>,
    inv_off: Buffer<u64>,
    inv_adj: Buffer<u32>,
    effective_d_cut: usize,
}

impl PrefixIndex {
    fn build(out: &Csr, inn: &Csr, p: &Params, ctl: &Control) -> Result<Option<Self>> {
        let n = out.n();
        let d_cut = p.degree_cutoff.max(1);
        let tau = p.similarity_cutoff;
        let mut work = Work::new(ctl)?;
        let offsets = n
            .checked_add(1)
            .ok_or_else(|| bad("nodeSimilarity", "offset count overflows"))?;
        let mut max_deg = 0usize;
        let mut min_qualifying_deg = usize::MAX;
        for u in 0..n as u32 {
            work.tick("similarity-prefix-plan")?;
            let du = out.deg(u);
            if du < d_cut {
                continue;
            }
            max_deg = max_deg.max(du);
            min_qualifying_deg = min_qualifying_deg.min(du);
        }
        if min_qualifying_deg == usize::MAX {
            return Ok(None);
        }
        let effective_d_cut = d_cut.max(min_qualifying_deg);
        let mut total_prefix = 0usize;
        let mut total_qualifying = 0usize;
        let mut has_deg1_hub = false;
        let hub_threshold = p.top_k.saturating_mul(4);
        for u in 0..n as u32 {
            work.tick("similarity-prefix-plan")?;
            let du = out.deg(u);
            if du < effective_d_cut {
                continue;
            }
            total_qualifying = total_qualifying
                .checked_add(du)
                .ok_or_else(|| bad("nodeSimilarity", "prefix edge count overflows"))?;
            let min_c = min_inter_for_source(p.metric, du, effective_d_cut, tau);
            if min_c <= du {
                let p_u = du - min_c + 1;
                total_prefix = total_prefix
                    .checked_add(p_u)
                    .ok_or_else(|| bad("nodeSimilarity", "prefix edge count overflows"))?;
                if du == 1 && inn.deg(out.row(u)[0]) > hub_threshold {
                    has_deg1_hub = true;
                }
            }
        }
        if total_prefix == total_qualifying && !has_deg1_hub {
            return Ok(None);
        }
        let mut prefix_off = Buffer::filled("similarity-prefix-offsets", offsets, 0u64, ctl)?;
        let mut prefix_adj = Buffer::new("similarity-prefix-edges", total_prefix, ctl)?;
        let mut inv_off = Buffer::filled("similarity-inv-offsets", offsets, 0u64, ctl)?;
        let mut row_buf = Buffer::new("similarity-prefix-row", max_deg, ctl)?;
        for u in 0..n as u32 {
            work.tick("similarity-prefix-build")?;
            let du = out.deg(u);
            if du >= effective_d_cut {
                let min_c = min_inter_for_source(p.metric, du, effective_d_cut, tau);
                if min_c <= du {
                    let p_u = du - min_c + 1;
                    let row = out.row(u);
                    if p_u == du {
                        for &x in row {
                            work.tick("similarity-prefix-build")?;
                            prefix_adj.push(x)?;
                            inv_off[x as usize + 1] += 1;
                        }
                    } else {
                        row_buf.clear();
                        for &x in row {
                            work.tick("similarity-prefix-build")?;
                            row_buf.push(x)?;
                        }
                        // Partition so `row_buf[..p_u]` holds the exact `p_u` rarest
                        // neighbours under total order `(inn.deg(x), x)`.
                        row_buf.select_nth_unstable_by_key(p_u - 1, |&x| (inn.deg(x), x));
                        for &x in &row_buf[..p_u] {
                            work.tick("similarity-prefix-build")?;
                            prefix_adj.push(x)?;
                            inv_off[x as usize + 1] += 1;
                        }
                    }
                }
            }
            prefix_off[u as usize + 1] = u64::try_from(prefix_adj.len())
                .map_err(|_| bad("nodeSimilarity", "prefix offset overflows"))?;
        }
        drop(row_buf);
        for i in 0..n {
            work.tick("similarity-prefix-build")?;
            inv_off[i + 1] += inv_off[i];
        }
        let mut cursors = Buffer::new("similarity-inv-cursors", n, ctl)?;
        for &v in &inv_off[..n] {
            work.tick("similarity-prefix-build")?;
            cursors.push(v)?;
        }
        let mut inv_adj = Buffer::filled("similarity-inv-edges", total_prefix, 0u32, ctl)?;
        for u in 0..n as u32 {
            work.tick("similarity-prefix-build")?;
            let lo = prefix_off[u as usize] as usize;
            let hi = prefix_off[u as usize + 1] as usize;
            for &x in &prefix_adj[lo..hi] {
                work.tick("similarity-prefix-build")?;
                let pos = cursors[x as usize] as usize;
                cursors[x as usize] += 1;
                inv_adj[pos] = u;
            }
        }
        drop(cursors);
        for x in 0..n {
            let lo = inv_off[x] as usize;
            let hi = inv_off[x + 1] as usize;
            let len = hi - lo;
            work.tick_n(len.saturating_add(1), "similarity-prefix-sort")?;
            if len > 1 {
                inv_adj[lo..hi].sort_unstable_by_key(|&v| (out.deg(v), v));
            }
        }
        ctl.check()?;
        Ok(Some(Self {
            prefix_off,
            prefix_adj,
            inv_off,
            inv_adj,
            effective_d_cut,
        }))
    }

    #[inline]
    fn prefix_row(&self, u: u32) -> &[u32] {
        let lo = self.prefix_off[u as usize] as usize;
        let hi = self.prefix_off[u as usize + 1] as usize;
        &self.prefix_adj[lo..hi]
    }

    #[inline]
    fn inv_row(&self, x: u32) -> &[u32] {
        let lo = self.inv_off[x as usize] as usize;
        let hi = self.inv_off[x as usize + 1] as usize;
        &self.inv_adj[lo..hi]
    }
}

struct PrefixCtx<'a> {
    out: &'a Csr,
    inn: &'a Csr,
    index: &'a PrefixIndex,
    p: &'a Params,
    pairs: &'a AtomicU64,
    stop: &'a AtomicBool,
    ctl: &'a Control,
}

fn worker_prefix(slot: &mut Workspace, ctx: &PrefixCtx<'_>) -> WorkerResult<()> {
    let (out, inn, index, p, pairs, stop, ctl) = (
        ctx.out, ctx.inn, ctx.index, ctx.p, ctx.pairs, ctx.stop, ctx.ctl,
    );
    let mut poll = Poll::new(ctl, stop)?;
    let scratch = slot
        .scratch
        .as_mut()
        .expect("workspace scratch remains owned through joins");
    let d_cut = index.effective_d_cut;
    let tau = p.similarity_cutoff;
    let k = scratch.heap.capacity();
    for u in slot.lo..slot.hi {
        poll.tick("similarity-source")?;
        let du = out.deg(u);
        if du < d_cut {
            continue;
        }
        scratch.touched.clear();
        scratch.heap.clear();
        // Fast exact O(k) path for degree-1 nodes: every shared partner has intersection 1,
        // so `inv_row(x)` (sorted by `(out.deg(v), v)`) or `inn.row(x)` (sorted by `v` for
        // Overlap) yields the exact top-k partners directly without scanning hubs.
        if du == 1 {
            if k == 0 {
                continue;
            }
            let x = out.row(u)[0];
            let mut examined = 0usize;
            match p.metric {
                Metric::Jaccard | Metric::Cosine => {
                    let postings = index.inv_row(x);
                    for &v in postings {
                        poll.tick("similarity-intersections")?;
                        if v == u {
                            continue;
                        }
                        let dv = out.deg(v);
                        if dv < d_cut {
                            continue;
                        }
                        let sim = compute_sim(p.metric, 1, dv, 1)?;
                        if sim < tau {
                            break;
                        }
                        examined += 1;
                        scratch.heap.push((v, sim))?;
                        if examined == k {
                            break;
                        }
                    }
                }
                Metric::Overlap => {
                    if tau <= 1.0 {
                        for &v in inn.row(x) {
                            poll.tick("similarity-intersections")?;
                            if v == u || out.deg(v) < d_cut {
                                continue;
                            }
                            examined += 1;
                            scratch.heap.push((v, 1.0))?;
                            if examined == k {
                                break;
                            }
                        }
                    }
                }
            }
            // Degree-1 nodes have exact raw candidate count `inn.deg(x) - 1`.
            admit_pairs(pairs, inn.deg(x).saturating_sub(1), p.max_pairs)?;
            for &(v, sim) in &*scratch.heap {
                poll.tick("similarity-output")?;
                let need = slot
                    .output
                    .len()
                    .checked_add(1)
                    .ok_or_else(|| bad("nodeSimilarity", "output count overflows"))?;
                grow_output(&mut slot.output, need, slot.limit, ctl, &mut poll)?;
                slot.output.push((u, v, sim))?;
            }
            continue;
        }
        match p.metric {
            Metric::Jaccard | Metric::Cosine => {
                let (min_dv, max_dv) = degree_bounds(p.metric, du, d_cut, tau);
                if min_dv > max_dv {
                    continue;
                }
                for &x in index.prefix_row(u) {
                    poll.tick("similarity-neighbour")?;
                    let postings = index.inv_row(x);
                    let lo = postings.partition_point(|&v| out.deg(v) < min_dv);
                    let hi = postings.partition_point(|&v| out.deg(v) <= max_dv);
                    for &v in &postings[lo..hi] {
                        poll.tick("similarity-intersections")?;
                        if v == u {
                            continue;
                        }
                        let c = &mut scratch.count[v as usize];
                        if *c == 0 {
                            *c = 1;
                            scratch.touched.push(v)?;
                        }
                    }
                }
            }
            Metric::Overlap => {
                // Partners with `dv >= du`: must intersect `u`'s prefix.
                for &x in index.prefix_row(u) {
                    poll.tick("similarity-neighbour")?;
                    for &v in inn.row(x) {
                        poll.tick("similarity-intersections")?;
                        if v == u || out.deg(v) < du {
                            continue;
                        }
                        let c = &mut scratch.count[v as usize];
                        if *c == 0 {
                            *c = 1;
                            scratch.touched.push(v)?;
                        }
                    }
                }
                // Partners with `d_cut <= dv < du`: `u` must intersect `v`'s prefix.
                for &x in out.row(u) {
                    poll.tick("similarity-neighbour")?;
                    let postings = index.inv_row(x);
                    let hi = postings.partition_point(|&v| out.deg(v) < du);
                    for &v in &postings[..hi] {
                        poll.tick("similarity-intersections")?;
                        if v == u {
                            continue;
                        }
                        let c = &mut scratch.count[v as usize];
                        if *c == 0 {
                            *c = 1;
                            scratch.touched.push(v)?;
                        }
                    }
                }
            }
        }
        admit_pairs(pairs, scratch.touched.len(), p.max_pairs)?;
        let row_u = out.row(u);
        for &v in &*scratch.touched {
            poll.tick("similarity-candidates")?;
            scratch.count[v as usize] = 0;
            let dv = out.deg(v);
            if dv < d_cut {
                continue;
            }
            let cur_tau = if scratch.heap.len() == k && !scratch.heap.is_empty() {
                tau.max(scratch.heap[0].1)
            } else {
                tau
            };
            let min_req = min_inter_pair(p.metric, du, dv, cur_tau);
            if min_req > du.min(dv) {
                continue;
            }
            if let Some(inter) = intersect_bounded(row_u, out.row(v), min_req, &mut poll)? {
                let sim = compute_sim(p.metric, du, dv, inter)?;
                if sim >= tau {
                    select(&mut scratch.heap, (v, sim), &mut poll)?;
                }
            }
        }
        best_first(&mut scratch.heap, &mut poll)?;
        for &(v, sim) in &*scratch.heap {
            poll.tick("similarity-output")?;
            let need = slot
                .output
                .len()
                .checked_add(1)
                .ok_or_else(|| bad("nodeSimilarity", "output count overflows"))?;
            grow_output(&mut slot.output, need, slot.limit, ctl, &mut poll)?;
            slot.output.push((u, v, sim))?;
        }
        #[cfg(test)]
        probe::at(
            probe::Event::Scratch {
                bytes: memory::sum(&[
                    memory::bytes::<u32>(scratch.count.capacity())?,
                    memory::bytes::<u32>(scratch.touched.capacity())?,
                    memory::bytes::<Candidate>(scratch.heap.capacity())?,
                    memory::bytes::<Pair>(slot.output.capacity())?,
                ])?,
            },
            ctl,
        );
    }
    ctl.check()?;
    Ok(())
}

fn worker(
    slot: &mut Workspace,
    out: &Csr,
    inn: &Csr,
    p: &Params,
    pairs: &AtomicU64,
    stop: &AtomicBool,
    ctl: &Control,
) -> WorkerResult<()> {
    let mut poll = Poll::new(ctl, stop)?;
    let scratch = slot
        .scratch
        .as_mut()
        .expect("workspace scratch remains owned through joins");
    for u in slot.lo..slot.hi {
        poll.tick("similarity-source")?;
        let du = out.deg(u);
        if du < p.degree_cutoff.max(1) {
            continue;
        }
        scratch.touched.clear();
        scratch.heap.clear();
        for &x in out.row(u) {
            poll.tick("similarity-neighbour")?;
            for &v in inn.row(x) {
                poll.tick("similarity-intersections")?;
                if v == u {
                    continue;
                }
                let c = &mut scratch.count[v as usize];
                if *c == 0 {
                    scratch.touched.push(v)?;
                }
                *c = c
                    .checked_add(1)
                    .ok_or_else(|| bad("nodeSimilarity", "intersection count overflows"))?;
            }
        }
        admit_pairs(pairs, scratch.touched.len(), p.max_pairs)?;
        for &v in &*scratch.touched {
            poll.tick("similarity-candidates")?;
            let inter = scratch.count[v as usize] as usize;
            scratch.count[v as usize] = 0;
            let dv = out.deg(v);
            if dv < p.degree_cutoff.max(1) {
                continue;
            }
            let sim = compute_sim(p.metric, du, dv, inter)?;
            if sim >= p.similarity_cutoff {
                select(&mut scratch.heap, (v, sim), &mut poll)?;
            }
        }
        best_first(&mut scratch.heap, &mut poll)?;
        for &(v, sim) in &*scratch.heap {
            poll.tick("similarity-output")?;
            let need = slot
                .output
                .len()
                .checked_add(1)
                .ok_or_else(|| bad("nodeSimilarity", "output count overflows"))?;
            grow_output(&mut slot.output, need, slot.limit, ctl, &mut poll)?;
            slot.output.push((u, v, sim))?;
        }
        #[cfg(test)]
        probe::at(
            probe::Event::Scratch {
                bytes: memory::sum(&[
                    memory::bytes::<u32>(scratch.count.capacity())?,
                    memory::bytes::<u32>(scratch.touched.capacity())?,
                    memory::bytes::<Candidate>(scratch.heap.capacity())?,
                    memory::bytes::<Pair>(slot.output.capacity())?,
                ])?,
            },
            ctl,
        );
    }
    ctl.check()?;
    Ok(())
}

/// Similar pairs in ascending source order, each source's best scores first.
/// Scratch is bounded by admitted logical workspaces, including sequential fallback.
pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<(u32, u32, f64)>> {
    run_view(g.as_view(), p, par, ctl)
}

#[doc(hidden)]
pub fn run_view(
    g: super::graph::GraphView<'_>,
    p: &Params,
    par: &Par,
    ctl: &Control,
) -> Result<Vec<(u32, u32, f64)>> {
    run_view_impl(g, p, par, ctl, false)
}

fn uf_find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let gp = parent[parent[x as usize] as usize];
        parent[x as usize] = gp;
        x = gp;
    }
    x
}

fn uf_union(parent: &mut [u32], comp_size: &mut [u32], a: u32, b: u32) {
    let mut ra = uf_find(parent, a);
    let mut rb = uf_find(parent, b);
    if ra == rb {
        return;
    }
    if comp_size[ra as usize] < comp_size[rb as usize] {
        std::mem::swap(&mut ra, &mut rb);
    }
    parent[rb as usize] = ra;
    comp_size[ra as usize] += comp_size[rb as usize];
}

/// Prove whether the documented raw ordered nonself candidate count `C_raw` is within
/// `p.max_pairs` without expanding quadratic hubs, while returning `(within_upper, raw_paths)`.
///
/// Pass 1 caps each source's candidates by `nonempty_out - 1` (since vertices with out-degree 0
/// never appear in any `inn.row(x)`). If `l_total <= max_pairs < u_total`, Pass 2 tightens each
/// source's cap to its bipartite connected component's active-source count `comp_sources - 1`.
fn check_raw_pair_bound(
    out: &Csr,
    inn: &Csr,
    p: &Params,
    ctl: &Control,
    force_prefix: bool,
) -> Result<(bool, u64)> {
    let n = out.n();
    let d_cut = p.degree_cutoff.max(1);
    let min_work = (out.nnz() as u64).saturating_mul(4).max(256);
    let mut plan_work = Work::new(ctl)?;
    let mut nonempty_out = 0u64;
    for u in 0..n as u32 {
        plan_work.tick("similarity-plan")?;
        if out.deg(u) > 0 {
            nonempty_out += 1;
        }
    }
    let max_partners = nonempty_out.saturating_sub(1);
    let mut l_total = 0u64;
    let mut u_total = 0u64;
    let mut raw_paths = 0u64;
    let mut within_upper = true;
    let mut can_tighten = true;
    for u in 0..n as u32 {
        plan_work.tick("similarity-plan")?;
        let du = out.deg(u);
        if du < d_cut {
            continue;
        }
        let mut max_deg_minus_one = 0u64;
        let mut sum_deg_minus_one = 0u64;
        for &x in out.row(u) {
            plan_work.tick("similarity-plan")?;
            let others = inn.deg(x).saturating_sub(1) as u64;
            if others > max_deg_minus_one {
                max_deg_minus_one = others;
            }
            sum_deg_minus_one = sum_deg_minus_one.saturating_add(others);
        }
        l_total = l_total.saturating_add(max_deg_minus_one);
        if l_total > p.max_pairs {
            within_upper = false;
            can_tighten = false;
            break;
        }
        raw_paths = raw_paths.saturating_add(sum_deg_minus_one);
        if within_upper {
            let node_upper = sum_deg_minus_one.min(max_partners);
            match u_total.checked_add(node_upper) {
                Some(next) if next <= p.max_pairs => u_total = next,
                _ => within_upper = false,
            }
        }
        if p.max_pairs == u64::MAX && (force_prefix || raw_paths >= min_work) {
            break;
        }
    }
    if within_upper || !can_tighten || (!force_prefix && raw_paths < min_work) {
        return Ok((within_upper, raw_paths));
    }
    // Pass 2: tighten per-source cap to its bipartite connected component's active sources
    // (`comp_size[root(u)] - 1`), skipping gracefully if the optional scratch does not fit.
    let uf_bytes = memory::sum(&[memory::bytes::<u32>(n)?, memory::bytes::<u32>(n)?])?;
    if ctl.require(uf_bytes).is_err() {
        return Ok((false, raw_paths));
    }
    let mut parent = Buffer::new("similarity-plan-parent", n, ctl)?;
    let mut comp_size = Buffer::new("similarity-plan-comp", n, ctl)?;
    for u in 0..n as u32 {
        plan_work.tick("similarity-plan")?;
        parent.push(u)?;
        comp_size.push(u32::from(out.deg(u) > 0))?;
    }
    for x in 0..n as u32 {
        plan_work.tick("similarity-plan")?;
        let row = inn.row(x);
        if row.len() >= 2 {
            let r0 = row[0];
            for &v in &row[1..] {
                plan_work.tick("similarity-plan")?;
                uf_union(&mut parent, &mut comp_size, r0, v);
            }
        }
    }
    let mut tight_upper = 0u64;
    let mut tight_ok = true;
    for u in 0..n as u32 {
        plan_work.tick("similarity-plan")?;
        let du = out.deg(u);
        if du < d_cut {
            continue;
        }
        let mut sum_deg_minus_one = 0u64;
        for &x in out.row(u) {
            plan_work.tick("similarity-plan")?;
            sum_deg_minus_one =
                sum_deg_minus_one.saturating_add(inn.deg(x).saturating_sub(1) as u64);
        }
        let root = uf_find(&mut parent, u) as usize;
        let comp_cap = (comp_size[root] as u64).saturating_sub(1);
        let node_upper = sum_deg_minus_one.min(comp_cap);
        match tight_upper.checked_add(node_upper) {
            Some(next) if next <= p.max_pairs => tight_upper = next,
            _ => {
                tight_ok = false;
                break;
            }
        }
    }
    drop(comp_size);
    drop(parent);
    Ok((tight_ok, raw_paths))
}

fn run_view_impl(
    g: super::graph::GraphView<'_>,
    p: &Params,
    par: &Par,
    ctl: &Control,
    force_prefix: bool,
) -> Result<Vec<(u32, u32, f64)>> {
    if p.top_k == 0 {
        return Err(bad("nodeSimilarity", "topK must be above 0"));
    }
    if p.similarity_cutoff.is_nan() {
        return Err(bad("nodeSimilarity", "similarityCutoff must not be NaN"));
    }
    #[cfg(test)]
    let _relay = probe::relay(ctl);
    let n = g.n();
    dimension(n)?;
    let owned = distinct(g.out, ctl)?;
    let out = owned.as_deref().unwrap_or(g.out);
    let local;
    let shared;
    let inn: &Csr = if g.symmetric {
        out
    } else if owned.is_some() {
        local = out.transpose(ctl)?;
        &local
    } else {
        shared = g.inn(ctl)?;
        &shared
    };
    let prefix_index = if p.similarity_cutoff > 0.0 && n > 1 {
        let min_work = (out.nnz() as u64).saturating_mul(4).max(256);
        let (within_upper, raw_paths) = check_raw_pair_bound(out, inn, p, ctl, force_prefix)?;
        if within_upper && (force_prefix || raw_paths >= min_work) {
            if p.similarity_cutoff > 1.0 {
                ctl.check()?;
                return Ok(Vec::new());
            }
            PrefixIndex::build(out, inn, p, ctl)?
        } else {
            None
        }
    } else {
        None
    };
    let w = par.threads().min(n);
    let k = p.top_k.min(n.saturating_sub(1));
    let mut slots = Buffer::new("similarity-workspaces", w, ctl)?;
    for i in 0..w {
        let (lo, hi) = range(n, w, i)?;
        let limit = (hi - lo)
            .checked_mul(k)
            .ok_or_else(|| bad("nodeSimilarity", "workspace output bound overflows"))?;
        let count = Buffer::filled("similarity-count", n, 0u32, ctl)?;
        #[cfg(test)]
        probe::at(
            probe::Event::Counter {
                capacity: count.capacity(),
            },
            ctl,
        );
        let touched = Buffer::new("similarity-touched", n.saturating_sub(1), ctl)?;
        let heap = Buffer::new("similarity-heap", k, ctl)?;
        slots.push(Workspace {
            scratch: Some(Scratch {
                count,
                touched,
                heap,
            }),
            output: Buffer::new("similarity-empty-output", 0, ctl)?,
            error: None,
            lo: lo as u32,
            hi: hi as u32,
            limit,
        })?;
    }
    let pairs = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let prefix_ref = prefix_index.as_ref();
    par.chunks_mut(&mut slots, 1, |_, chunk| {
        #[cfg(test)]
        let _relay = probe::relay(ctl);
        #[cfg(test)]
        probe::at(
            probe::Event::Worker {
                slot: chunk[0].lo as usize,
            },
            ctl,
        );
        let slot = &mut chunk[0];
        let outcome = match prefix_ref {
            Some(index) => {
                let ctx = PrefixCtx {
                    out,
                    inn,
                    index,
                    p,
                    pairs: &pairs,
                    stop: &stop,
                    ctl,
                };
                worker_prefix(slot, &ctx)
            }
            None => worker(slot, out, inn, p, &pairs, &stop, ctl),
        };
        match outcome {
            Ok(()) | Err(Failed::Stopped) => {}
            Err(Failed::Original(error)) => {
                slot.error = Some(error);
                stop.store(true, Ordering::Release);
                #[cfg(test)]
                probe::at(probe::Event::StopPublished, ctl);
            }
        }
        #[cfg(test)]
        probe::at(probe::Event::WorkerDone(slot.lo as usize), ctl);
        Ok(())
    })?;
    drop(prefix_index);
    for slot in &mut *slots {
        if let Some(error) = slot.error.take() {
            return Err(error);
        }
    }
    let mut total = 0usize;
    let mut old_bytes = 0u64;
    for slot in &mut *slots {
        drop(slot.scratch.take());
        total = total
            .checked_add(slot.output.len())
            .ok_or_else(|| bad("nodeSimilarity", "result count overflows"))?;
        old_bytes = old_bytes
            .checked_add(memory::bytes::<Pair>(slot.output.capacity())?)
            .ok_or_else(|| bad("nodeSimilarity", "output capacities overflow"))?;
    }
    let mut output = Buffer::new("similarity-result", total, ctl)?;
    #[cfg(test)]
    probe::at(
        probe::Event::Merge {
            old_bytes,
            new_bytes: memory::bytes::<Pair>(output.capacity())?,
        },
        ctl,
    );
    let _ = old_bytes;
    let mut work = Work::new(ctl)?;
    for slot in &mut *slots {
        for pair in slot.output.drain() {
            work.tick("similarity-merge")?;
            output.push(pair)?;
        }
        let empty = Buffer::new("similarity-empty-output", 0, ctl)?;
        drop(std::mem::replace(&mut slot.output, empty));
    }
    drop(slots);
    ctl.check()?;
    Ok(output.into_output())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn jaccard_of_the_spec_example() {
        // u1 = 0, u2 = 1, u3 = 2; x = 3, y = 4
        let g = digraph(5, &[(0, 3), (0, 4), (1, 3), (1, 4), (2, 3)]);
        let r = run(
            &g,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert!(r.contains(&(0, 1, 1.0)));
        assert!(r.contains(&(0, 2, 0.5)));
        assert!(r.contains(&(1, 2, 0.5)));
        let o = run(
            &g,
            &Params {
                metric: Metric::Overlap,
                ..Params::default()
            },
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        // u3's single neighbour is inside u1's set
        assert!(o.contains(&(0, 2, 1.0)));
    }

    #[test]
    fn top_k_and_cutoff() {
        let g = digraph(5, &[(0, 3), (0, 4), (1, 3), (1, 4), (2, 3)]);
        let p = Params {
            top_k: 1,
            similarity_cutoff: 0.75,
            ..Params::default()
        };
        let r = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(r, vec![(0, 1, 1.0), (1, 0, 1.0)]);
    }

    #[test]
    fn candidate_limit_fails() {
        let g = digraph(5, &[(0, 3), (0, 4), (1, 3), (1, 4), (2, 3)]);
        let p = Params {
            max_pairs: 1,
            ..Params::default()
        };
        assert!(run(&g, &p, &Par::single(), &Control::unlimited()).is_err());
    }

    #[test]
    fn matches_set_operations() {
        let mut x = 21u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        let n = 20u32;
        let mut e: Vec<(u32, u32)> = (0..80).map(|_| (rnd(n), rnd(n))).collect();
        e.sort_unstable();
        e.dedup();
        let g = digraph(n, &e);
        let p = Params {
            top_k: 100,
            ..Params::default()
        };
        let r = run(&g, &p, &Par::with_threads(2), &Control::unlimited()).unwrap();
        for u in 0..n {
            for v in 0..n {
                if u == v {
                    continue;
                }
                let a: std::collections::BTreeSet<u32> =
                    e.iter().filter(|x| x.0 == u).map(|x| x.1).collect();
                let b: std::collections::BTreeSet<u32> =
                    e.iter().filter(|x| x.0 == v).map(|x| x.1).collect();
                let inter = a.intersection(&b).count() as f64;
                let want = if inter > 0.0 {
                    inter / ((a.len() + b.len()) as f64 - inter)
                } else {
                    0.0
                };
                let got = r.iter().find(|x| x.0 == u && x.1 == v).map(|x| x.2);
                match got {
                    Some(s) => assert!((s - want).abs() < 1e-12),
                    None => assert_eq!(inter, 0.0),
                }
            }
        }
    }
    #[test]
    fn r7_deduplicated_transpose_reserves_retention_and_scratch() {
        let g = digraph(4, &[(0, 2), (0, 2), (1, 2)]);
        let ctl = Control::new(Default::default(), None, 100);
        assert!(matches!(
            run(&g, &Params::default(), &Par::single(), &ctl),
            Err(crate::Error::BudgetExceeded(_))
        ));
        // R8 owns deduplicated outgoing storage too; failed scratch admission rolls it back.
        assert_eq!(ctl.remaining(), 100);
        let got = run(
            &g,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert!(got.iter().any(|&(u, v, s)| u == 0 && v == 1 && s == 1.0));
        let sym = ugraph(3, &[(0, 1), (0, 1), (1, 2)]);
        let _ = run(
            &sym,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod probe {
    use super::*;
    use std::sync::{Arc, Mutex};
    #[derive(Clone, Copy, Debug)]
    pub(super) enum Event {
        Counter {
            capacity: usize,
        },
        Worker {
            slot: usize,
        },
        Scratch {
            bytes: u64,
        },
        Merge {
            old_bytes: u64,
            new_bytes: u64,
        },
        Admission {
            name: &'static str,
            capacity: usize,
            bytes: u64,
        },
        Work(&'static str),
        StopPublished,
        WorkerDone(usize),
        Physical(&'static str, u64, bool),
    }
    type Callback = Arc<dyn Fn(Event, &Control) + Send + Sync>;
    static HOOK: Mutex<Option<(Control, Callback)>> = Mutex::new(None);
    pub(super) struct Scope;
    pub(super) fn install(
        ctl: &Control,
        f: impl Fn(Event, &Control) + Send + Sync + 'static,
    ) -> Scope {
        let mut hook = HOOK.lock().unwrap();
        assert!(hook.is_none());
        *hook = Some((ctl.clone(), Arc::new(f)));
        Scope
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            *HOOK.lock().unwrap() = None;
        }
    }
    pub(super) fn relay(ctl: &Control) -> Option<super::super::memory::probe::Scope> {
        if !HOOK
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(target, _)| target.same(ctl))
        {
            return None;
        }
        let ctl = ctl.clone();
        Some(super::super::memory::probe::install(
            move |point| match point {
                super::super::memory::probe::Point::Allocation(name, capacity) => {
                    let bytes = match name {
                        "similarity-workspaces" => {
                            super::super::memory::bytes::<Workspace>(capacity)
                        }
                        "similarity-count"
                        | "similarity-touched"
                        | "similarity-distinct-adjacency"
                        | "similarity-prefix-edges"
                        | "similarity-prefix-row"
                        | "similarity-inv-edges"
                        | "similarity-plan-parent"
                        | "similarity-plan-comp" => super::super::memory::bytes::<u32>(capacity),
                        "similarity-heap" => super::super::memory::bytes::<Candidate>(capacity),
                        "similarity-worker-output"
                        | "similarity-empty-output"
                        | "similarity-result" => super::super::memory::bytes::<Pair>(capacity),
                        "incoming-offsets" | "incoming-cursors" => {
                            super::super::memory::bytes::<u64>(capacity)
                        }
                        "incoming-edges" => super::super::memory::bytes::<u32>(capacity),
                        "incoming-weights" => super::super::memory::bytes::<f32>(capacity),
                        "similarity-distinct-offsets"
                        | "similarity-prefix-offsets"
                        | "similarity-inv-offsets"
                        | "similarity-inv-cursors" => super::super::memory::bytes::<u64>(capacity),
                        _ => return,
                    }
                    .unwrap();
                    at(
                        Event::Admission {
                            name,
                            capacity,
                            bytes,
                        },
                        &ctl,
                    );
                }
                super::super::memory::probe::Point::Work(phase, _) => at(Event::Work(phase), &ctl),
                super::super::memory::probe::Point::Physical(name, bytes, add) => {
                    at(Event::Physical(name, bytes, add), &ctl)
                }
                _ => {}
            },
            None,
        ))
    }
    pub(super) fn at(event: Event, ctl: &Control) {
        let hook = HOOK
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(c, _)| c.same(ctl))
            .map(|(_, f)| f.clone());
        if let Some(f) = hook {
            f(event, ctl);
        }
    }
}
#[cfg(test)]
mod r8_before {
    use super::super::testutil::*;
    use super::*;
    use std::sync::{Arc, atomic::AtomicUsize};
    pub(super) fn isolated(name: &str, body: impl FnOnce()) {
        if std::env::var("F14_R8_CASE").as_deref() == Ok(name) {
            body();
            return;
        }
        let full = if name.contains("::") {
            format!("similarity::{name}")
        } else {
            format!("similarity::r8_before::{name}")
        };
        let logs = tempfile::tempdir().unwrap();
        let stdout = logs.path().join("stdout");
        let stderr = logs.path().join("stderr");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &full, "--nocapture", "--test-threads=1"])
            .env("F14_R8_CASE", name)
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let status = child.wait().unwrap();
                panic!(
                    "owned R8 probe {name} exceeded 30s; reaped {status:?}\n{}\n{}",
                    std::fs::read_to_string(&stdout).unwrap(),
                    std::fs::read_to_string(&stderr).unwrap()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let output = std::process::Output {
            status,
            stdout: std::fs::read(stdout).unwrap(),
            stderr: std::fs::read(stderr).unwrap(),
        };
        println!(
            "R8 isolated {name} status {:?}\n{}\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "child {:?}\n{}\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn counters(threads: usize) {
        let g = digraph(9 * 1024 + 1, &[(0, 1)]);
        let ctl = Control::unlimited();
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let main = std::thread::current().id();
        let rayon = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let witness = rayon.clone();
        let scope = probe::install(&ctl, move |event, _| match event {
            probe::Event::Counter { capacity } => {
                assert_eq!(capacity, g_n());
                observed.fetch_add(1, Ordering::Relaxed);
            }
            probe::Event::Worker { slot } => {
                println!(
                    "R8 worker slot={slot} thread={:?}",
                    std::thread::current().id()
                );
                if std::thread::current().id() != main {
                    witness.store(true, Ordering::Relaxed);
                }
            }
            _ => {}
        });
        let par = Par::with_threads(threads);
        assert_eq!(par.threads(), threads);
        assert!(run(&g, &Params::default(), &par, &ctl).unwrap().is_empty());
        drop(scope);
        assert!(
            rayon.load(Ordering::Relaxed),
            "actual Rayon worker witness missing"
        );
        let actual = count.load(Ordering::Relaxed);
        println!("R8 actual counters={actual} admitted={threads}");
        assert!(
            actual <= threads,
            "counter allocations {actual} exceed workspace bound {threads}"
        );
    }
    fn g_n() -> usize {
        9 * 1024 + 1
    }
    #[test]
    fn r8_counter_allocations_two() {
        isolated("r8_counter_allocations_two", || counters(2));
    }
    #[test]
    fn r8_counter_allocations_four() {
        isolated("r8_counter_allocations_four", || counters(4));
    }
    fn qualifying() -> Graph {
        digraph(65, &(0..64).map(|u| (u, 64)).collect::<Vec<_>>())
    }
    #[test]
    fn r8_scratch_growth_is_admitted() {
        isolated("r8_scratch_growth_is_admitted", || {
            let g = qualifying();
            let ctl = Control::unlimited();
            let scope = probe::install(&ctl, |event, ctl| {
                if let probe::Event::Scratch { bytes } = event {
                    assert!(
                        ctl.observed_used() >= bytes,
                        "known live scratch {bytes} exceeds all admitted {}",
                        ctl.observed_used()
                    );
                }
            });
            run(
                &g,
                &Params {
                    top_k: 64,
                    ..Default::default()
                },
                &Par::single(),
                &ctl,
            )
            .unwrap();
            drop(scope);
        });
    }
    #[test]
    fn r8_merge_overlap_is_admitted() {
        isolated("r8_merge_overlap_is_admitted", || {
            let g = qualifying();
            let ctl = Control::unlimited();
            let scope = probe::install(&ctl, |event, ctl| {
                if let probe::Event::Merge {
                    old_bytes,
                    new_bytes,
                } = event
                {
                    assert!(
                        ctl.observed_used() >= old_bytes + new_bytes,
                        "old outputs {old_bytes} + final {new_bytes} exceed all admitted {}",
                        ctl.observed_used()
                    );
                }
            });
            let output = run(
                &g,
                &Params {
                    top_k: 64,
                    ..Default::default()
                },
                &Par::single(),
                &ctl,
            )
            .unwrap();
            drop(scope);
            assert_eq!(output.len(), 64 * 63);
        });
    }
}

#[cfg(test)]
mod owned_tests {
    use super::super::testutil::*;
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    fn isolated(name: &str, f: impl FnOnce()) {
        super::r8_before::isolated(&format!("owned_tests::{name}"), f);
    }
    fn graph() -> Graph {
        digraph(
            7,
            &[
                (0, 3),
                (0, 3),
                (0, 4),
                (1, 3),
                (1, 4),
                (2, 3),
                (3, 3),
                (4, 5),
                (5, 4),
            ],
        )
    }
    fn oracle(g: &Graph, p: &Params) -> (Vec<Pair>, u64) {
        let rows: Vec<BTreeSet<u32>> = (0..g.n() as u32)
            .map(|u| g.out.row(u).iter().copied().collect())
            .collect();
        let mut output = Vec::new();
        let mut candidates = 0;
        for u in 0..g.n() as u32 {
            let a = &rows[u as usize];
            if a.len() < p.degree_cutoff.max(1) {
                continue;
            }
            let mut mine = Vec::new();
            for v in 0..g.n() as u32 {
                if u == v {
                    continue;
                }
                let b = &rows[v as usize];
                let inter = a.intersection(b).count();
                if inter == 0 {
                    continue;
                }
                candidates += 1;
                if b.len() < p.degree_cutoff.max(1) {
                    continue;
                }
                let sim = match p.metric {
                    Metric::Jaccard => inter as f64 / (a.len() + b.len() - inter) as f64,
                    Metric::Overlap => inter as f64 / a.len().min(b.len()) as f64,
                    Metric::Cosine => {
                        let denom = if a.len() == b.len() {
                            a.len() as f64
                        } else {
                            ((a.len() as f64) * (b.len() as f64)).sqrt()
                        };
                        inter as f64 / denom
                    }
                };
                if sim >= p.similarity_cutoff {
                    mine.push((u, v, sim));
                }
            }
            // Independent full sorting, with no shared heap comparator/helper.
            mine.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.1.cmp(&b.1)));
            mine.truncate(p.top_k);
            output.extend(mine);
        }
        (output, candidates)
    }
    fn bits(rows: &[Pair]) -> Vec<(u32, u32, u64)> {
        rows.iter().map(|&(u, v, s)| (u, v, s.to_bits())).collect()
    }
    #[test]
    fn complete_order_matches_full_set_oracle_at_one_two_four_threads() {
        let g = graph();
        for threads in [1, 2, 4] {
            let par = Par::with_threads(threads);
            for metric in [Metric::Jaccard, Metric::Overlap, Metric::Cosine] {
                for top_k in [1, 3, 100] {
                    for degree_cutoff in [0, 1, 2, 4] {
                        for similarity_cutoff in [0., 0.5, 1., 1.1] {
                            let p = Params {
                                metric,
                                top_k,
                                degree_cutoff,
                                similarity_cutoff,
                                ..Default::default()
                            };
                            let (expected, candidates) = oracle(&g, &p);
                            let ctl = Control::unlimited();
                            let got = run(&g, &p, &par, &ctl).unwrap();
                            assert_eq!(bits(&got), bits(&expected), "threads={threads} {p:?}");
                            assert_eq!(
                                u64::MAX - ctl.remaining(),
                                memory::bytes::<Pair>(got.capacity()).unwrap()
                            );
                            let mut exact = p.clone();
                            exact.max_pairs = candidates;
                            assert_eq!(
                                bits(&run(&g, &exact, &par, &Control::unlimited()).unwrap()),
                                bits(&expected)
                            );
                            if candidates > 0 {
                                exact.max_pairs -= 1;
                                assert!(
                                    run(&g, &exact, &par, &Control::unlimited())
                                        .unwrap_err()
                                        .to_string()
                                        .contains("candidate pairs")
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn candidates_count_before_filters_and_checked_arithmetic() {
        let g = digraph(6, &[(0, 4), (0, 5), (1, 4), (2, 4), (3, 5)]);
        for threads in [1, 2, 4] {
            let p = Params {
                degree_cutoff: 2,
                similarity_cutoff: 1.1,
                max_pairs: 3,
                ..Default::default()
            };
            assert_eq!(oracle(&g, &p).1, 3);
            assert!(
                run(&g, &p, &Par::with_threads(threads), &Control::unlimited())
                    .unwrap()
                    .is_empty()
            );
            assert!(
                run(
                    &g,
                    &Params { max_pairs: 2, ..p },
                    &Par::with_threads(threads),
                    &Control::unlimited()
                )
                .is_err()
            );
        }
        let total = AtomicU64::new(u64::MAX - 1);
        admit_pairs(&total, 1, u64::MAX).unwrap();
        assert!(admit_pairs(&total, 1, u64::MAX).is_err());
        assert_eq!(total.load(Ordering::Relaxed), u64::MAX);
        dimension(u32::MAX as usize - 1).unwrap();
        assert!(dimension(u32::MAX as usize).is_err());
        let ranges = (0..4).map(|i| range(17, 4, i).unwrap()).collect::<Vec<_>>();
        assert_eq!(ranges, vec![(0, 5), (5, 9), (9, 13), (13, 17)]);
        for g in [digraph(0, &[]), digraph(5, &[]), ugraph(1, &[(0, 0)])] {
            let ctl = Control::unlimited();
            let output = run(
                &g,
                &Params {
                    max_pairs: 0,
                    ..Default::default()
                },
                &Par::single(),
                &ctl,
            )
            .unwrap();
            assert!(output.is_empty());
            assert_eq!(output.capacity(), 0);
            assert_eq!(ctl.remaining(), u64::MAX);
        }
    }
    #[test]
    fn allocation_errors_and_unwind_release_and_retry() {
        isolated("allocation_errors_and_unwind_release_and_retry", || {
            for name in [
                "similarity-distinct-offsets",
                "similarity-distinct-adjacency",
                "similarity-workspaces",
                "similarity-count",
                "similarity-touched",
                "similarity-heap",
                "similarity-worker-output",
                "similarity-result",
            ] {
                for unwind in [false, true] {
                    let g = graph();
                    let ctl = Control::new(Default::default(), None, 1 << 20);
                    let hook = memory::probe::install(
                        move |point| {
                            if let memory::probe::Point::Allocation(stage, capacity) = point
                                && stage == name
                                && capacity > 0
                                && unwind
                            {
                                panic!("owned R8 allocation unwind {stage}");
                            }
                        },
                        (!unwind).then_some(name),
                    );
                    let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run(&g, &Params::default(), &Par::single(), &ctl)
                    }));
                    drop(hook);
                    if unwind {
                        assert!(got.is_err(), "{name}");
                    } else {
                        assert!(matches!(got.unwrap(), Err(Error::Invalid(_))), "{name}");
                    }
                    assert_eq!(ctl.remaining(), 1 << 20, "{name}");
                    let output = run(&g, &Params::default(), &Par::single(), &ctl).unwrap();
                    assert_eq!(
                        (1 << 20) - ctl.remaining(),
                        memory::bytes::<Pair>(output.capacity()).unwrap()
                    );
                }
            }

            let g = digraph(65, &(0..64).map(|u| (u, 64)).collect::<Vec<_>>());
            let ctl = Control::new(Default::default(), None, 1 << 20);
            let hook = probe::install(&ctl, |event, _| {
                if let probe::Event::Admission {
                    name: "similarity-worker-output",
                    ..
                } = event
                {
                    panic!("Rayon output allocation unwind");
                }
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&g, &Params::default(), &Par::with_threads(4), &ctl)
            }));
            drop(hook);
            assert!(result.is_err());
            assert_eq!(ctl.remaining(), 1 << 20);
            let output = run(&g, &Params::default(), &Par::with_threads(4), &ctl).unwrap();
            assert_eq!(
                (1 << 20) - ctl.remaining(),
                memory::bytes::<Pair>(output.capacity()).unwrap()
            );
        });
    }
    #[test]
    fn preallocation_observations_exact_budget_and_retained_output() {
        isolated(
            "preallocation_observations_exact_budget_and_retained_output",
            || {
                let g = graph();
                let ctl = Control::unlimited();
                let seen = Arc::new(Mutex::new(BTreeSet::new()));
                let observed = seen.clone();
                let hook = probe::install(&ctl, move |event, ctl| {
                    if let probe::Event::Admission {
                        name,
                        capacity,
                        bytes,
                    } = event
                    {
                        assert!(ctl.observed_used() >= bytes, "{name} {capacity}");
                        observed.lock().unwrap().insert(name);
                    }
                });
                let output = run(
                    &g,
                    &Params {
                        top_k: 100,
                        ..Default::default()
                    },
                    &Par::single(),
                    &ctl,
                )
                .unwrap();
                drop(hook);
                assert_eq!(
                    u64::MAX - ctl.remaining(),
                    memory::bytes::<Pair>(output.capacity()).unwrap()
                );
                for name in [
                    "similarity-workspaces",
                    "similarity-count",
                    "similarity-touched",
                    "similarity-heap",
                    "similarity-worker-output",
                    "similarity-result",
                    "similarity-distinct-offsets",
                    "similarity-distinct-adjacency",
                ] {
                    assert!(
                        seen.lock().unwrap().contains(name),
                        "missing actual allocation {name}"
                    );
                }
                let peak = ctl.peak();
                println!("R8 exact requested-capacity peak={peak}");
                let exact = Control::new(Default::default(), None, peak);
                run(
                    &g,
                    &Params {
                        top_k: 100,
                        ..Default::default()
                    },
                    &Par::single(),
                    &exact,
                )
                .unwrap();
                assert_eq!(exact.peak(), peak);
                let short = Control::new(Default::default(), None, peak - 1);
                assert!(matches!(
                    run(
                        &g,
                        &Params {
                            top_k: 100,
                            ..Default::default()
                        },
                        &Par::single(),
                        &short
                    ),
                    Err(Error::BudgetExceeded(_))
                ));
                assert_eq!(short.remaining(), peak - 1);
                let g = digraph(65, &(0..64).map(|u| (u, 64)).collect::<Vec<_>>());
                let parallel = Control::new(Default::default(), None, 1 << 20);
                let main = std::thread::current().id();
                let worker = Arc::new(AtomicBool::new(false));
                let observed = worker.clone();
                let hook = probe::install(&parallel, move |event, ctl| {
                    if let probe::Event::Admission {
                        name: "similarity-worker-output",
                        capacity,
                        bytes,
                    } = event
                    {
                        assert!(capacity <= 65usize.div_ceil(4) * 64);
                        assert!(ctl.observed_used() >= bytes);
                        if std::thread::current().id() != main {
                            observed.store(true, Ordering::Relaxed);
                        }
                    }
                });
                let params = Params {
                    top_k: 64,
                    ..Default::default()
                };
                let output = run(&g, &params, &Par::with_threads(4), &parallel).unwrap();
                drop(hook);
                assert!(
                    worker.load(Ordering::Relaxed),
                    "parallel output allocation observer never reached Rayon"
                );
                assert_eq!(bits(&output), bits(&oracle(&g, &params).0));
                assert_eq!(
                    (1 << 20) - parallel.remaining(),
                    memory::bytes::<Pair>(output.capacity()).unwrap()
                );
            },
        );
    }
    #[test]
    fn phase_cancellation_and_actual_deadline_keep_original_errors() {
        isolated(
            "phase_cancellation_and_actual_deadline_keep_original_errors",
            || {
                for phase in [
                    "similarity-distinct-detect",
                    "similarity-distinct-copy",
                    "buffer-fill",
                    "similarity-intersections",
                    "similarity-candidates",
                    "similarity-select",
                    "similarity-heap",
                    "similarity-output-move",
                    "similarity-merge",
                ] {
                    let g = graph();
                    let flag = Arc::new(AtomicBool::new(false));
                    let ctl = Control::new(flag.clone(), None, 1 << 20);
                    let seen = Arc::new(AtomicBool::new(false));
                    let observed = seen.clone();
                    let hook = probe::install(&ctl, move |event, _| {
                        if let probe::Event::Work(at) = event
                            && at == phase
                        {
                            observed.store(true, Ordering::Relaxed);
                            flag.store(true, Ordering::Relaxed);
                        }
                    });
                    let result = run(
                        &g,
                        &Params {
                            top_k: 100,
                            ..Default::default()
                        },
                        &Par::with_threads(2),
                        &ctl,
                    );
                    drop(hook);
                    assert!(seen.load(Ordering::Relaxed), "phase not exercised {phase}");
                    assert!(
                        matches!(result, Err(Error::Cancelled)),
                        "{phase}: {result:?}"
                    );
                    assert_eq!(ctl.remaining(), 1 << 20, "{phase}");
                }
                let g = digraph(260, &(0..259).map(|u| (u, 259)).collect::<Vec<_>>());
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
                let ctl = Control::new(Default::default(), Some(deadline), 1 << 20);
                let seen = Arc::new(AtomicBool::new(false));
                let observed = seen.clone();
                let hook = probe::install(&ctl, move |event, _| {
                    if let probe::Event::Work("similarity-intersections") = event
                        && !observed.swap(true, Ordering::Relaxed)
                        && let Some(wait) =
                            deadline.checked_duration_since(std::time::Instant::now())
                    {
                        std::thread::sleep(wait);
                    }
                });
                let result = run(&g, &Params::default(), &Par::with_threads(2), &ctl);
                drop(hook);
                assert!(seen.load(Ordering::Relaxed));
                assert!(matches!(result, Err(Error::Timeout)));
                assert_eq!(ctl.remaining(), 1 << 20);
            },
        );
    }
    #[test]
    fn symmetric_and_weighted_duplicates_preserve_incoming_ownership() {
        isolated(
            "symmetric_and_weighted_duplicates_preserve_incoming_ownership",
            || {
                let g = ugraph(7, &[(0, 3), (0, 3), (1, 3), (1, 4), (2, 4)]);
                let ctl = Control::unlimited();
                let incoming = Arc::new(AtomicU64::new(0));
                let observed = incoming.clone();
                let hook = probe::install(&ctl, move |event, _| {
                    if let probe::Event::Admission { name, .. } = event
                        && name.starts_with("incoming-")
                    {
                        observed.fetch_add(1, Ordering::Relaxed);
                    }
                });
                let got = run(&g, &Params::default(), &Par::with_threads(4), &ctl).unwrap();
                drop(hook);
                assert_eq!(bits(&got), bits(&oracle(&g, &Params::default()).0));
                assert_eq!(incoming.load(Ordering::Relaxed), 0);
                let edges = [(0, 3), (0, 3), (0, 4), (1, 3), (1, 4)];
                let weighted = Graph::build(
                    super::super::RawEdges {
                        nodes: (0..6).collect(),
                        src: edges.iter().map(|e| e.0).collect(),
                        dst: edges.iter().map(|e| e.1).collect(),
                        w: Some(vec![9., 1., 2., 3., 4.]),
                        symmetric: false,
                    },
                    super::super::Aggregate::None,
                    &Par::single(),
                    &Control::unlimited(),
                )
                .unwrap();
                let got = run(
                    &weighted,
                    &Params::default(),
                    &Par::with_threads(2),
                    &Control::unlimited(),
                )
                .unwrap();
                assert_eq!(bits(&got), bits(&oracle(&weighted, &Params::default()).0));
                let g = digraph(5, &[(0, 3), (0, 4), (1, 3), (1, 4), (2, 3)]);
                for _ in 0..2 {
                    let ctl = Control::unlimited();
                    let output = run(&g, &Params::default(), &Par::single(), &ctl).unwrap();
                    assert_eq!(bits(&output), bits(&oracle(&g, &Params::default()).0));
                    assert_eq!(
                        u64::MAX - ctl.remaining(),
                        memory::bytes::<Pair>(output.capacity()).unwrap()
                    );
                }
            },
        );
    }
}

#[cfg(test)]
mod regression_tests {
    use super::super::testutil::*;
    use super::*;
    use std::sync::{Arc, Condvar, Mutex, atomic::AtomicUsize};
    use std::time::{Duration, Instant};
    fn isolated(name: &str, f: impl FnOnce()) {
        super::r8_before::isolated(&format!("regression_tests::{name}"), f);
    }
    fn dense() -> Graph {
        let edges: Vec<_> = (0..450)
            .flat_map(|u| (450..900).map(move |v| (u, v)))
            .collect();
        digraph(900, &edges)
    }
    fn bounded(deadline: bool) {
        let g = dense();
        let flag = Arc::new(AtomicBool::new(false));
        let expires = Instant::now() + Duration::from_secs(2);
        let ctl = Control::new(flag.clone(), deadline.then_some(expires), 1 << 24);
        let seen = Arc::new(AtomicBool::new(false));
        let operations = Arc::new(AtomicUsize::new(0));
        let worker = Arc::new(AtomicBool::new(false));
        let main = std::thread::current().id();
        let owner = Arc::new(Mutex::new(None));
        let peer_done = Arc::new((Mutex::new(false), Condvar::new()));
        let (seen2, operations2, worker2) = (seen.clone(), operations.clone(), worker.clone());
        let hook = probe::install(&ctl, move |event, _| {
            if let probe::Event::WorkerDone(450) = event {
                *peer_done.0.lock().unwrap() = true;
                peer_done.1.notify_all();
            }
            if let probe::Event::Work(phase) = event {
                if phase == "similarity-intersections" && !seen2.swap(true, Ordering::SeqCst) {
                    let (done, wait) = peer_done
                        .1
                        .wait_timeout_while(
                            peer_done.0.lock().unwrap(),
                            Duration::from_secs(5),
                            |done| !*done,
                        )
                        .unwrap();
                    assert!(
                        !wait.timed_out() && *done,
                        "empty peer must finish before injection"
                    );
                    drop(done);
                    *owner.lock().unwrap() = Some(std::thread::current().id());
                    if std::thread::current().id() != main
                        && rayon::current_thread_index().is_some()
                    {
                        worker2.store(true, Ordering::SeqCst);
                    }
                    if deadline {
                        if let Some(wait) = expires.checked_duration_since(Instant::now()) {
                            std::thread::sleep(wait);
                        }
                    } else {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
                if seen2.load(Ordering::SeqCst)
                    && *owner.lock().unwrap() == Some(std::thread::current().id())
                {
                    operations2.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        // One worker runs a >CHECK_EVERY first source; Rayon is still the actual executor.
        let result = run(&g, &Params::default(), &Par::with_threads(2), &ctl);
        drop(hook);
        assert!(seen.load(Ordering::SeqCst));
        assert!(
            worker.load(Ordering::SeqCst),
            "observer did not reach actual Rayon"
        );
        if deadline {
            assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        } else {
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        }
        assert_eq!(ctl.remaining(), 1 << 24);
        let actual = operations.load(Ordering::SeqCst);
        println!(
            "VALIDATION bounded deadline={deadline} operations_after_injection={actual} bound={}",
            super::super::CHECK_EVERY
        );
        assert!(
            actual <= super::super::CHECK_EVERY,
            "unbounded work: {actual}"
        );
    }
    #[test]
    fn cancellation_has_bounded_actual_work() {
        isolated("cancellation_has_bounded_actual_work", || bounded(false));
    }
    #[test]
    fn timeout_has_bounded_actual_work() {
        isolated("timeout_has_bounded_actual_work", || bounded(true));
    }

    #[test]
    fn peer_error_stops_started_worker_without_caller_cancel() {
        isolated(
            "peer_error_stops_started_worker_without_caller_cancel",
            || {
                // Both contiguous source ranges have a long first source.
                let edges: Vec<_> = (0..900)
                    .flat_map(|u| (900..1350).map(move |v| (u, v)))
                    .collect();
                let g = digraph(1350, &edges);
                let flag = Arc::new(AtomicBool::new(false));
                let ctl = Control::new(flag.clone(), None, 1 << 25);
                #[derive(Default)]
                struct State {
                    roles: std::collections::HashMap<std::thread::ThreadId, usize>,
                    peer_started: bool,
                    stopped: bool,
                    peer_ops: usize,
                    threads: std::collections::HashSet<std::thread::ThreadId>,
                    rayon_workers: usize,
                }
                let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
                let observed = state.clone();
                let hook = probe::install(&ctl, move |event, _| {
                    let (lock, cv) = &*observed;
                    match event {
                        probe::Event::Worker { slot } => {
                            let id = std::thread::current().id();
                            let mut s = lock.lock().unwrap();
                            s.roles.insert(id, slot);
                            s.threads.insert(id);
                            s.rayon_workers += usize::from(rayon::current_thread_index().is_some());
                            if slot == 0 {
                                let (s2, wait) = cv
                                    .wait_timeout_while(s, Duration::from_secs(5), |s| {
                                        !s.peer_started
                                    })
                                    .unwrap();
                                assert!(!wait.timed_out() && s2.peer_started, "peer never started");
                            }
                        }
                        probe::Event::Work(phase) => {
                            let id = std::thread::current().id();
                            let mut s = lock.lock().unwrap();
                            if s.roles.get(&id) == Some(&675) {
                                if phase == "similarity-intersections" && !s.peer_started {
                                    s.peer_started = true;
                                    cv.notify_all();
                                    let (s2, wait) = cv
                                        .wait_timeout_while(s, Duration::from_secs(5), |s| {
                                            !s.stopped
                                        })
                                        .unwrap();
                                    assert!(
                                        !wait.timed_out() && s2.stopped,
                                        "original error never published"
                                    );
                                    s = s2;
                                }
                                if s.stopped {
                                    s.peer_ops += 1;
                                }
                            }
                        }
                        probe::Event::StopPublished => {
                            let mut s = lock.lock().unwrap();
                            s.stopped = true;
                            cv.notify_all();
                        }
                        _ => {}
                    }
                });
                let result = run(
                    &g,
                    &Params {
                        max_pairs: 0,
                        ..Default::default()
                    },
                    &Par::with_threads(2),
                    &ctl,
                );
                drop(hook);
                assert!(result.unwrap_err().to_string().contains("candidate pairs"));
                assert!(!flag.load(Ordering::SeqCst));
                assert_eq!(ctl.remaining(), 1 << 25);
                let s = state.0.lock().unwrap();
                assert!(s.peer_started && s.stopped && s.threads.len() == 2);
                assert_eq!(
                    s.rayon_workers, 2,
                    "both callbacks must reach actual Rayon jobs"
                );
                println!(
                    "VALIDATION private_stop peer_operations={} bound={} actual_threads={:?} caller_cancel={}",
                    s.peer_ops,
                    super::super::CHECK_EVERY,
                    s.threads,
                    flag.load(Ordering::SeqCst)
                );
                assert!(
                    s.peer_ops <= super::super::CHECK_EVERY,
                    "peer polling missing: {}",
                    s.peer_ops
                );
            },
        );
    }

    struct Physical {
        live: AtomicU64,
        violated: AtomicBool,
        calls: AtomicUsize,
        peak: AtomicU64,
    }
    fn physical(ctl: &Control, target: &'static str) -> (Arc<Physical>, probe::Scope) {
        let state = Arc::new(Physical {
            live: AtomicU64::new(0),
            violated: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            peak: AtomicU64::new(0),
        });
        let observed = state.clone();
        let hook = probe::install(ctl, move |event, ctl| match event {
            probe::Event::Physical(name, bytes, add) => {
                // These symmetric fixtures have only Buffer allocations; no graph/transposition charge.
                if add {
                    observed
                        .live
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(bytes))
                        .expect("physical capacity overflow");
                } else {
                    observed
                        .live
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(bytes))
                        .expect("physical capacity owner underflow");
                }
                let _ = name;
            }
            probe::Event::Admission {
                name,
                capacity,
                bytes,
            } => {
                let required = observed
                    .live
                    .load(Ordering::SeqCst)
                    .checked_add(bytes)
                    .expect("physical capacity plus proposal overflow");
                observed.peak.fetch_max(required, Ordering::SeqCst);
                if ctl.observed_used() < required {
                    println!(
                        "VALIDATION precharge violation {name} capacity={capacity} physical_plus_new={required} charged={}",
                        ctl.observed_used()
                    );
                    observed.violated.store(true, Ordering::SeqCst);
                }
                if name == target {
                    observed.calls.fetch_add(1, Ordering::SeqCst);
                }
            }
            _ => {}
        });
        (state, hook)
    }
    #[test]
    fn growth_precharges_complete_overlap_and_short_refuses_before_callback() {
        isolated(
            "growth_precharges_complete_overlap_and_short_refuses_before_callback",
            || {
                let mut violation = false;
                for short in [false, true] {
                    // Independent physical capacity: 256 u32 + 4 Pair + replacement 8 Pair.
                    let required =
                        256 * std::mem::size_of::<u32>() + 12 * std::mem::size_of::<Pair>();
                    let budget = required as u64 - u64::from(short);
                    let ctl = Control::new(Default::default(), None, budget);
                    let (state, hook) = physical(&ctl, "similarity-worker-output");
                    let relay = probe::relay(&ctl);
                    let scratch = Buffer::<u32>::new("similarity-touched", 256, &ctl).unwrap();
                    let mut output = Buffer::new("similarity-worker-output", 4, &ctl).unwrap();
                    for i in 0..4 {
                        output.push((i, i, 1.)).unwrap();
                    }
                    state.calls.store(0, Ordering::SeqCst);
                    let stop = AtomicBool::new(false);
                    let mut poll = Poll::new(&ctl, &stop).unwrap_or_else(|_| panic!("poll setup"));
                    let result = grow_output(&mut output, 5, 16, &ctl, &mut poll);
                    if short {
                        assert!(matches!(
                            result,
                            Err(Failed::Original(Error::BudgetExceeded(_)))
                        ));
                        assert_eq!(
                            state.calls.load(Ordering::SeqCst),
                            0,
                            "allocation reached before refusal"
                        );
                        assert_eq!(output.capacity(), 4);
                        assert_eq!(&*output, &[(0, 0, 1.), (1, 1, 1.), (2, 2, 1.), (3, 3, 1.)]);
                    } else {
                        assert!(result.is_ok());
                        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
                        assert_eq!(output.capacity(), 8);
                        assert_eq!(&*output, &[(0, 0, 1.), (1, 1, 1.), (2, 2, 1.), (3, 3, 1.)]);
                    }
                    drop(output);
                    drop(scratch);
                    assert_eq!(ctl.remaining(), budget);
                    assert_eq!(state.live.load(Ordering::SeqCst), 0);
                    drop(relay);
                    drop(hook);
                    println!(
                        "VALIDATION growth short={short} independent_required={required} callbacks={} physical_violation={}",
                        state.calls.load(Ordering::SeqCst),
                        state.violated.load(Ordering::SeqCst)
                    );
                    violation |= state.violated.load(Ordering::SeqCst);
                }
                assert!(
                    !violation,
                    "physical live-capacity oracle found missing precharge"
                );
            },
        );
    }
    #[test]
    fn concatenation_precharges_all_live_capacities_and_short_refuses_before_callback() {
        isolated(
            "concatenation_precharges_all_live_capacities_and_short_refuses_before_callback",
            || {
                let mut violation = false;
                for short in [false, true] {
                    let g = ugraph(65, &(0..64).map(|u| (u, 64)).collect::<Vec<_>>());
                    // 64 sources retain 63 rows each. Growth retains capacity4096, final len4032.
                    // Scratch has already dropped at final allocation; descriptor remains live.
                    let required = std::mem::size_of::<Workspace>()
                        + (4096 + 64 * 63) * std::mem::size_of::<Pair>();
                    let budget = required as u64 - u64::from(short);
                    let ctl = Control::new(Default::default(), None, budget);
                    let (state, hook) = physical(&ctl, "similarity-result");
                    let result = run(
                        &g,
                        &Params {
                            top_k: 64,
                            ..Default::default()
                        },
                        &Par::single(),
                        &ctl,
                    );
                    drop(hook);
                    if short {
                        assert!(matches!(result, Err(Error::BudgetExceeded(_))));
                        assert_eq!(
                            state.calls.load(Ordering::SeqCst),
                            0,
                            "final allocation reached before refusal"
                        );
                        assert_eq!(ctl.remaining(), budget);
                        assert_eq!(state.live.load(Ordering::SeqCst), 0);
                    } else {
                        let output = result.unwrap();
                        assert_eq!(output.len(), 64 * 63);
                        let expected: Vec<Pair> = (0..64)
                            .flat_map(|u| (0..64).filter(move |&v| v != u).map(move |v| (u, v, 1.)))
                            .collect();
                        assert_eq!(
                            output, expected,
                            "complete ordered source/partner/score oracle"
                        );
                        assert_eq!(output.capacity(), 4032);
                        assert_eq!(
                            budget - ctl.remaining(),
                            (output.capacity() * std::mem::size_of::<Pair>()) as u64
                        );
                        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
                        assert_eq!(state.peak.load(Ordering::SeqCst), required as u64);
                        assert_eq!(
                            state.live.load(Ordering::SeqCst),
                            (output.capacity() * std::mem::size_of::<Pair>()) as u64
                        );
                    }
                    println!(
                        "VALIDATION concat short={short} independent_required={required} callbacks={} physical_violation={}",
                        state.calls.load(Ordering::SeqCst),
                        state.violated.load(Ordering::SeqCst)
                    );
                    violation |= state.violated.load(Ordering::SeqCst);
                }
                assert!(
                    !violation,
                    "physical live-capacity oracle found missing precharge"
                );
            },
        );
    }
    #[test]
    fn physical_capacity_events_reach_actual_rayon_workers() {
        isolated(
            "physical_capacity_events_reach_actual_rayon_workers",
            || {
                let g = ugraph(65, &(0..64).map(|u| (u, 64)).collect::<Vec<_>>());
                let ctl = Control::new(Default::default(), None, 1 << 20);
                let caller = std::thread::current().id();
                let threads = Arc::new(Mutex::new(std::collections::HashSet::new()));
                let seen = threads.clone();
                let started =
                    Arc::new((Mutex::new(std::collections::HashSet::new()), Condvar::new()));
                let hook = probe::install(&ctl, move |event, _| {
                    if let probe::Event::Worker { .. } = event {
                        let mut ids = started.0.lock().unwrap();
                        ids.insert(std::thread::current().id());
                        started.1.notify_all();
                        let (ids, timeout) = started
                            .1
                            .wait_timeout_while(ids, Duration::from_secs(5), |ids| ids.len() != 2)
                            .unwrap();
                        assert!(
                            !timeout.timed_out() && ids.len() == 2,
                            "both actual jobs must start before allocation"
                        );
                    }
                    if let probe::Event::Physical("similarity-worker-output", bytes, true) = event {
                        assert!(bytes > 0);
                        assert_ne!(std::thread::current().id(), caller);
                        assert!(rayon::current_thread_index().is_some());
                        seen.lock().unwrap().insert(std::thread::current().id());
                    }
                });
                let output = run(
                    &g,
                    &Params {
                        top_k: 64,
                        ..Default::default()
                    },
                    &Par::with_threads(2),
                    &ctl,
                )
                .unwrap();
                drop(hook);
                let expected: Vec<Pair> = (0..64)
                    .flat_map(|u| (0..64).filter(move |&v| v != u).map(move |v| (u, v, 1.)))
                    .collect();
                assert_eq!(output, expected);
                assert_eq!(
                    threads.lock().unwrap().len(),
                    2,
                    "each actual Rayon job must relay physical events"
                );
                assert_eq!(
                    (1 << 20) - ctl.remaining(),
                    (output.capacity() * std::mem::size_of::<Pair>()) as u64
                );
                println!(
                    "R8 physical relay reached two actual Rayon workers; serial tests alone assert complete coherent capacity snapshots"
                );
            },
        );
    }
    #[test]
    fn empty_output_has_zero_physical_capacity() {
        isolated("empty_output_has_zero_physical_capacity", || {
            let g = ugraph(3, &[]);
            let ctl = Control::new(Default::default(), None, 1 << 20);
            let (state, hook) = physical(&ctl, "similarity-result");
            let output = run(&g, &Params::default(), &Par::single(), &ctl).unwrap();
            drop(hook);
            assert!(output.is_empty());
            assert_eq!(output.capacity(), 0);
            assert_eq!(ctl.remaining(), 1 << 20);
            assert_eq!(state.live.load(Ordering::SeqCst), 0);
            assert!(!state.violated.load(Ordering::SeqCst));
        });
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::super::testutil::*;
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    fn oracle(g: &Graph, p: &Params) -> Vec<Pair> {
        let rows: Vec<BTreeSet<u32>> = (0..g.n() as u32)
            .map(|u| g.out.row(u).iter().copied().collect())
            .collect();
        let mut output = Vec::new();
        let d_cut = p.degree_cutoff.max(1);
        for u in 0..g.n() as u32 {
            let a = &rows[u as usize];
            if a.len() < d_cut {
                continue;
            }
            let mut mine = Vec::new();
            for v in 0..g.n() as u32 {
                if u == v {
                    continue;
                }
                let b = &rows[v as usize];
                if b.len() < d_cut {
                    continue;
                }
                let inter = a.intersection(b).count();
                if inter == 0 {
                    continue;
                }
                let sim = compute_sim(p.metric, a.len(), b.len(), inter).unwrap();
                if sim >= p.similarity_cutoff {
                    mine.push((u, v, sim));
                }
            }
            mine.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.1.cmp(&b.1)));
            mine.truncate(p.top_k);
            output.extend(mine);
        }
        output
    }

    fn bits(rows: &[Pair]) -> Vec<(u32, u32, u64)> {
        rows.iter().map(|&(u, v, s)| (u, v, s.to_bits())).collect()
    }

    #[test]
    fn prefix_filtered_matches_oracle_bit_for_bit_across_metrics_and_edge_cases() {
        // Construct a rich graph with hubs, self-loops, duplicate edges, degree-1 nodes,
        // disconnected nodes, and skewed degrees.
        let mut x = 1337u64;
        let mut rnd = |m: u32| -> u32 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((x >> 33) as u32) % m
        };
        let n = 40u32;
        let mut edges = vec![
            (0, 0),
            (1, 1),
            (0, 39),
            (0, 39), // duplicate edge
            (2, 39),
            (3, 39),
        ];
        // Giant hub 38 connected from many nodes (some degree-1, some higher degree).
        for u in 0..30u32 {
            edges.push((u, 38));
        }
        // Extra random edges on nodes 0..25 (leaving 25..30 degree-1 and 30..38 disconnected).
        for u in 0..25u32 {
            let deg = 1 + rnd(7);
            for _ in 0..deg {
                edges.push((u, rnd(38)));
            }
        }
        let graphs = [digraph(n, &edges), ugraph(n, &edges)];
        for (gi, g) in graphs.iter().enumerate() {
            for metric in [Metric::Jaccard, Metric::Overlap, Metric::Cosine] {
                for similarity_cutoff in [1e-6, 1.0 / 7.0, 1.0 / 3.0, 0.5, 0.75, 0.999999, 1.0, 1.1]
                {
                    for degree_cutoff in [1, 2, 4] {
                        for top_k in [1, 3, 10, 50] {
                            let p = Params {
                                metric,
                                top_k,
                                similarity_cutoff,
                                degree_cutoff,
                                max_pairs: 10_000_000,
                            };
                            let expected = oracle(g, &p);
                            for threads in [1, 2, 4] {
                                let ctl = Control::unlimited();
                                let got = run_view_impl(
                                    g.as_view(),
                                    &p,
                                    &Par::with_threads(threads),
                                    &ctl,
                                    true,
                                )
                                .unwrap();
                                assert_eq!(
                                    bits(&got),
                                    bits(&expected),
                                    "graph={gi} threads={threads} {p:?}"
                                );
                                assert_eq!(
                                    u64::MAX - ctl.remaining(),
                                    memory::bytes::<Pair>(got.capacity()).unwrap()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn prefix_filtering_avoids_hub_quadratic_blowup_with_exact_results() {
        // 3,000 source nodes each connect to a shared giant hub (node 3999) plus 3 rare
        // neighbors inside small 5-node groups. Raw 2-hop candidates through `hub` are
        // 3,000 * 2,999 = 8,997,000: a lower `max_pairs` must still fail per the documented
        // contract, while `max_pairs >= U_total` engages prefix filtering and skips `hub`.
        let num_sources = 3_000u32;
        let hub = 3_999u32;
        let mut edges = Vec::with_capacity(num_sources as usize * 4);
        for u in 0..num_sources {
            edges.push((u, hub));
            let group = u / 5;
            let base = num_sources + (group % 300) * 3;
            edges.push((u, base));
            edges.push((u, base + 1));
            edges.push((u, base + 2));
        }
        let g = digraph(hub + 1, &edges);
        for metric in [Metric::Jaccard, Metric::Cosine, Metric::Overlap] {
            let under_limit = Params {
                metric,
                top_k: 4,
                similarity_cutoff: 0.5,
                degree_cutoff: 1,
                max_pairs: 200_000,
            };
            assert!(
                run(
                    &g,
                    &under_limit,
                    &Par::with_threads(4),
                    &Control::unlimited()
                )
                .unwrap_err()
                .to_string()
                .contains("candidate pairs")
            );
            let p = Params {
                max_pairs: 10_000_000,
                ..under_limit
            };
            let ctl = Control::unlimited();
            let got = run(&g, &p, &Par::with_threads(4), &ctl).unwrap();
            assert_eq!(got.len(), num_sources as usize * 4);
            for &(u, v, sim) in &got {
                assert_ne!(u, v);
                assert_eq!(
                    (u / 5) % 300,
                    (v / 5) % 300,
                    "metric={metric:?} u={u} v={v} sim={sim}"
                );
                assert!((sim - 1.0).abs() < 1e-12);
            }
            assert_eq!(
                u64::MAX - ctl.remaining(),
                memory::bytes::<Pair>(got.capacity()).unwrap()
            );
        }
    }

    #[test]
    fn degree_one_hub_fast_path_preserves_max_pairs_and_exact_top_k() {
        // Exact reviewer reproduction: 18 vertices with edges `u -> 17` for `u in 0..17`
        // (272 ordered nonself candidate pairs). `max_pairs = 17` MUST fail, including when
        // `similarity_cutoff > 1.0`, while `max_pairs = 272` succeeds.
        let small_edges: Vec<(u32, u32)> = (0..17).map(|u| (u, 17)).collect();
        let small = digraph(18, &small_edges);
        for cutoff in [0.5, 1.1] {
            let under = Params {
                metric: Metric::Jaccard,
                top_k: 1,
                similarity_cutoff: cutoff,
                degree_cutoff: 1,
                max_pairs: 17,
            };
            assert!(
                run(&small, &under, &Par::single(), &Control::unlimited())
                    .unwrap_err()
                    .to_string()
                    .contains("candidate pairs"),
                "cutoff={cutoff} bypassed max_pairs=17"
            );
            let exact = Params {
                max_pairs: 272,
                ..under
            };
            let got = run(&small, &exact, &Par::single(), &Control::unlimited()).unwrap();
            if cutoff > 1.0 {
                assert!(got.is_empty());
            } else {
                assert_eq!(got.len(), 17);
            }
        }

        // 2,000 degree-1 nodes all connect solely to hub 2000 (3,998,000 raw pairs).
        // Under default `max_pairs = 10_000_000`, O(k) fast path returns exact top-5 fast.
        let n_leaves = 2_000u32;
        let hub = n_leaves;
        let edges: Vec<(u32, u32)> = (0..n_leaves).map(|u| (u, hub)).collect();
        let g = digraph(hub + 1, &edges);
        for metric in [Metric::Jaccard, Metric::Cosine, Metric::Overlap] {
            let p = Params {
                metric,
                top_k: 5,
                similarity_cutoff: 0.5,
                degree_cutoff: 1,
                max_pairs: 10_000_000,
            };
            let got = run(&g, &p, &Par::with_threads(2), &Control::unlimited()).unwrap();
            assert_eq!(got.len(), n_leaves as usize * 5);
            for u in 0..n_leaves {
                let row: Vec<u32> = got
                    .iter()
                    .filter(|&&(src, _, _)| src == u)
                    .map(|&(_, dst, sim)| {
                        assert_eq!(sim, 1.0);
                        dst
                    })
                    .collect();
                let want: Vec<u32> = (0..n_leaves).filter(|&v| v != u).take(5).collect();
                assert_eq!(row, want, "metric={metric:?} u={u}");
            }
        }
    }

    #[test]
    fn path_selection_scan_polls_cancellation_within_check_every() {
        use std::sync::atomic::AtomicUsize;
        // Large sparse graph (3 * CHECK_EVERY nodes, 1 undirected edge) with positive cutoff:
        // injecting cancel at the start of `similarity-plan` must stop within `CHECK_EVERY` ops.
        let n = (3 * super::super::CHECK_EVERY) as u32;
        let g = ugraph(n, &[(0, 1)]);
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let seen = Arc::new(AtomicBool::new(false));
        let s = seen.clone();
        let after = Arc::new(AtomicUsize::new(0));
        let a = after.clone();
        let ctl = Control::new(flag, None, 1 << 24);
        let _hook = memory::probe::install(
            move |point| {
                if let memory::probe::Point::Work(phase, units) = point {
                    if s.load(Ordering::Relaxed) {
                        a.fetch_add(units, Ordering::Relaxed);
                    } else if phase == "similarity-plan" {
                        s.store(true, Ordering::Relaxed);
                        f.store(true, Ordering::Relaxed);
                    }
                }
            },
            None,
        );
        let res = run(
            &g,
            &Params {
                similarity_cutoff: 0.5,
                ..Default::default()
            },
            &Par::single(),
            &ctl,
        );
        assert!(seen.load(Ordering::Relaxed));
        assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
        assert!(
            after.load(Ordering::Relaxed) <= super::super::CHECK_EVERY,
            "unbounded plan scan: {}",
            after.load(Ordering::Relaxed)
        );
        assert_eq!(ctl.remaining(), 1 << 24);
    }

    #[test]
    fn shared_hubs_plus_private_sinks_stay_on_prefix_path_with_zero_hub_intersections() {
        use std::sync::atomic::AtomicUsize;
        // Scaled-down version of the exact round-2 reviewer workload:
        // 300 sources each point to 128 shared sinks and 1 private sink (n = 728).
        // Exact ordered nonself candidate pairs = 300 * 299 = 89,700.
        // With `max_pairs = 100_000`, the naive `n - 1` cap (300 * 727 = 218,100) exceeded
        // `max_pairs` and fell back to direct expansion (300 * 128 * 299 = 11.48M visits).
        // With `nonempty_out - 1 = 299`, Pass 1 proves `U_total = 89,700 <= 100,000` and
        // selects the 1-edge private-sink prefix with 0 intersection visits!
        let num_sources = 300u32;
        let num_shared = 128u32;
        let shared_base = num_sources;
        let private_base = shared_base + num_shared;
        let mut edges = Vec::with_capacity(num_sources as usize * (num_shared as usize + 1));
        for u in 0..num_sources {
            for s in 0..num_shared {
                edges.push((u, shared_base + s));
            }
            edges.push((u, private_base + u));
        }
        let g = digraph(private_base + num_sources, &edges);
        let p = Params {
            metric: Metric::Jaccard,
            top_k: 1,
            similarity_cutoff: 1.0,
            degree_cutoff: 1,
            max_pairs: 100_000,
        };
        let intersections = Arc::new(AtomicUsize::new(0));
        let observed = intersections.clone();
        let ctl = Control::unlimited();
        let _hook = memory::probe::install(
            move |point| {
                if let memory::probe::Point::Work("similarity-intersections", units) = point {
                    observed.fetch_add(units, Ordering::Relaxed);
                }
            },
            None,
        );
        let got = run(&g, &p, &Par::single(), &ctl).unwrap();
        assert!(got.is_empty());
        // Each private sink's posting list has length 1 (`[u]` itself), so prefix path
        // performs at most `num_sources` (300) ticks instead of ~11.48M direct hub visits.
        assert_eq!(
            intersections.load(Ordering::Relaxed),
            num_sources as usize,
            "fell back to quadratic hub expansion instead of 1-edge private-sink prefix"
        );
        // One below exact 89,700 must still enforce the documented raw `maxPairs` error.
        assert!(
            run(
                &g,
                &Params {
                    max_pairs: 89_699,
                    ..p
                },
                &Par::single(),
                &Control::unlimited()
            )
            .unwrap_err()
            .to_string()
            .contains("candidate pairs")
        );

        // Two-component variant where Pass 1's `nonempty_out - 1` (299) exceeds `max_pairs`
        // (200 * 299 = 59,800 > 50,000), so Pass 2's bipartite component cap tightens it to
        // `200 * 199 + 100 * 99 = 49,700 <= 50,000` and keeps the prefix path active!
        let a_sources = 200u32;
        let b_sources = 100u32;
        let a_shared = 64u32;
        let a_shared_base = a_sources + b_sources;
        let a_priv_base = a_shared_base + a_shared;
        let b_sink = a_priv_base + a_sources;
        let mut edges2 = Vec::new();
        for u in 0..a_sources {
            for s in 0..a_shared {
                edges2.push((u, a_shared_base + s));
            }
            edges2.push((u, a_priv_base + u));
        }
        for u in a_sources..(a_sources + b_sources) {
            edges2.push((u, b_sink));
        }
        let g2 = digraph(b_sink + 1, &edges2);
        let p2 = Params {
            metric: Metric::Jaccard,
            top_k: 1,
            similarity_cutoff: 1.0,
            degree_cutoff: 1,
            max_pairs: 50_000,
        };
        let inter2 = Arc::new(AtomicUsize::new(0));
        let obs2 = inter2.clone();
        let ctl2 = Control::unlimited();
        let _hook2 = memory::probe::install(
            move |point| {
                if let memory::probe::Point::Work("similarity-intersections", units) = point {
                    obs2.fetch_add(units, Ordering::Relaxed);
                }
            },
            None,
        );
        let got2 = run(&g2, &p2, &Par::single(), &ctl2).unwrap();
        assert_eq!(bits(&got2), bits(&oracle(&g2, &p2)));
        // Direct expansion would do > 2.5M intersection ticks on Component A alone;
        // prefix + O(k) degree-1 path does ~400 ticks total (1 per A-source + <=2 per B-source).
        assert!(
            inter2.load(Ordering::Relaxed) <= 450,
            "Pass 2 component tightening missed prefix path: {} intersection ops",
            inter2.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn prefix_budget_enforcement_cancellation_and_nan_refusal() {
        let mut edges = Vec::new();
        for u in 0..80u32 {
            edges.push((u, 199));
            edges.push((u, 80 + (u / 4)));
            edges.push((u, 120 + (u / 4)));
        }
        let g = digraph(200, &edges);
        // NaN cutoff refused cleanly.
        assert!(matches!(
            run(
                &g,
                &Params {
                    similarity_cutoff: f64::NAN,
                    ..Default::default()
                },
                &Par::single(),
                &Control::unlimited()
            ),
            Err(Error::Invalid(_))
        ));

        // Warm incoming CSR so cold/warm transpose scratch is excluded from peak test.
        drop(g.inn(&Control::unlimited()).unwrap());
        let p = Params {
            metric: Metric::Jaccard,
            top_k: 5,
            similarity_cutoff: 0.5,
            degree_cutoff: 1,
            max_pairs: 100_000,
        };
        let unlimited = Control::unlimited();
        let out = run_view_impl(g.as_view(), &p, &Par::single(), &unlimited, true).unwrap();
        let retained = memory::bytes::<Pair>(out.capacity()).unwrap();
        assert_eq!(u64::MAX - unlimited.remaining(), retained);
        let peak = unlimited.peak();
        let exact = Control::new(Default::default(), None, peak);
        run_view_impl(g.as_view(), &p, &Par::single(), &exact, true).unwrap();
        assert_eq!(exact.remaining(), peak - retained);
        let short = Control::new(Default::default(), None, peak - 1);
        assert!(matches!(
            run_view_impl(g.as_view(), &p, &Par::single(), &short, true),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(short.remaining(), peak - 1);

        // Allocation failure rollback for every prefix-index buffer.
        for name in [
            "similarity-prefix-offsets",
            "similarity-prefix-edges",
            "similarity-inv-offsets",
            "similarity-prefix-row",
            "similarity-inv-cursors",
            "similarity-inv-edges",
        ] {
            let ctl = Control::new(Default::default(), None, 1 << 20);
            let _hook = memory::probe::install(|_| {}, Some(name));
            assert!(
                matches!(
                    run_view_impl(g.as_view(), &p, &Par::single(), &ctl, true),
                    Err(Error::Invalid(_))
                ),
                "{name}"
            );
            assert_eq!(ctl.remaining(), 1 << 20, "{name}");
        }

        // Cancellation during prefix planning, building, sorting, and verification.
        for phase in [
            "similarity-prefix-plan",
            "similarity-prefix-build",
            "similarity-prefix-sort",
            "similarity-intersections",
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let f = flag.clone();
            let seen = Arc::new(AtomicBool::new(false));
            let s = seen.clone();
            let ctl = Control::new(flag, None, 1 << 20);
            let _hook = memory::probe::install(
                move |point| {
                    if let memory::probe::Point::Work(at, _) = point
                        && at == phase
                    {
                        s.store(true, Ordering::Relaxed);
                        f.store(true, Ordering::Relaxed);
                    }
                },
                None,
            );
            let res = run_view_impl(g.as_view(), &p, &Par::single(), &ctl, true);
            assert!(seen.load(Ordering::Relaxed), "phase not reached: {phase}");
            assert!(matches!(res, Err(Error::Cancelled)), "{phase}: {res:?}");
            assert_eq!(ctl.remaining(), 1 << 20, "{phase}");
        }
    }
}
