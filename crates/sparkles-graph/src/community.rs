//! Louvain and Leiden community detection (spec F14 §4).
//!
//! The graph is read as undirected and weighted (parallel edges add their weights, a
//! self-loop is ignored at the first level). Each level moves nodes between communities
//! while modularity improves, then aggregates the communities into the nodes of the next
//! level. Leiden adds a refinement step before the aggregation, which merges nodes only
//! into well-connected parts of their community, so every aggregated node is connected,
//! and reports each level with its communities split into connected pieces.
//!
//! Full sweeps and sparse late active-set waves both move nodes in ascending index order,
//! and a confirming full sweep checks termination before stopping. Ties keep the current
//! community, so a run is deterministic for a seed. The moving phases are sequential.

use super::memory::{Buffer, Growing, Work};
use super::{Control, Csr, Graph, Rng, bad};
use crate::Result;

#[derive(Clone, Debug)]
pub struct Params {
    pub resolution: f64,
    pub max_levels: u32,
    /// the modularity gain of a level below which the run stops
    pub tolerance: f64,
    pub leiden: bool,
    /// Leiden's randomness in choosing a community to refine into
    pub randomness: f64,
    pub seed: u64,
    /// the most sweeps over the nodes in one local-moving phase
    pub max_sweeps: u32,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            resolution: 1.0,
            max_levels: 10,
            tolerance: 1e-4,
            leiden: false,
            randomness: 0.01,
            seed: 0,
            max_sweeps: 100,
        }
    }
}

pub struct Output {
    /// for each level, from the finest, the community of each node, numbered by the
    /// first node in each
    pub levels: Vec<Vec<u32>>,
    /// the modularity of each level
    pub modularity: Vec<f64>,
}

/// A weighted graph of one level: rows without self-loops, with the weight of the
/// self-loops of each node held apart. Every array is charged to the call and given
/// back when the level drops.
struct Level {
    off: Buffer<usize>,
    adj: Growing<u32>,
    w: Growing<f64>,
    selfw: Buffer<f64>,
    /// the weighted degree: row sum plus twice the self-loop weight
    k: Buffer<f64>,
    /// the sum of the degrees
    m2: f64,
}

impl Level {
    fn n(&self) -> usize {
        self.k.len()
    }

    fn row(&self, u: usize) -> (&[u32], &[f64]) {
        let r = self.off[u]..self.off[u + 1];
        (&self.adj[r.clone()], &self.w[r])
    }

    #[cfg(test)]
    fn from_csr(c: &Csr, ctl: &Control) -> Result<Level> {
        Self::from_csr_parallel(c, &super::Par::single(), ctl)
    }

    fn from_csr_parallel(c: &Csr, par: &super::Par, ctl: &Control) -> Result<Level> {
        let n = c.n();
        let mut work = Work::new(ctl)?;
        let off = Buffer::collect(
            "community-offsets",
            n + 1,
            c.off.iter().map(|&o| o as usize),
            ctl,
        )?;
        let mut adj = Growing::new("community-edges", ctl)?;
        adj.reserve(c.adj.len())?;
        for row in c.adj.chunks(super::CHECK_EVERY) {
            work.tick_n(row.len(), "community-edges")?;
            for &v in row {
                adj.push(v)?;
            }
        }
        let mut w = Growing::new("community-weights", ctl)?;
        w.reserve(c.adj.len())?;
        for i in 0..c.adj.len() {
            work.tick("community-weights")?;
            w.push(c.w.as_ref().map_or(1.0, |w| w[i] as f64))?;
        }
        let mut k = Buffer::<f64>::zeroed("community-degrees", n, ctl)?;
        par.chunks_mut(&mut k, super::BLOCK, |lo, chunk| {
            let mut work = Work::new(ctl)?;
            for (i, degree) in chunk.iter_mut().enumerate() {
                let u = lo + i;
                work.tick_n(off[u + 1] - off[u] + 1, "community-degrees")?;
                *degree = w[off[u]..off[u + 1]].iter().sum();
            }
            Ok(())
        })?;
        let m2 = k.iter().sum();
        Ok(Level {
            off,
            adj,
            w,
            selfw: Buffer::zeroed("community-self-loops", n, ctl)?,
            k,
            m2,
        })
    }

    /// The modularity of a partition, with community numbers below `n`.
    fn modularity(&self, comm: &[u32], res: f64, ctl: &Control) -> Result<f64> {
        if self.m2 <= 0.0 {
            return Ok(0.0);
        }
        let n = self.n();
        let mut inside = Buffer::<f64>::zeroed("community-inside", n, ctl)?;
        let mut tot = Buffer::<f64>::zeroed("community-totals", n, ctl)?;
        let mut work = Work::new(ctl)?;
        for u in 0..n {
            let c = comm[u] as usize;
            tot[c] += self.k[u];
            inside[c] += 2.0 * self.selfw[u];
            let (r, w) = self.row(u);
            work.tick_n(r.len() + 1, "community-modularity")?;
            for (i, &v) in r.iter().enumerate() {
                if comm[v as usize] as usize == c {
                    inside[c] += w[i];
                }
            }
        }
        Ok((0..n)
            .map(|c| inside[c] / self.m2 - res * (tot[c] / self.m2).powi(2))
            .sum())
    }

    /// Merge the nodes of each community into one node. `comm` has dense numbers.
    fn aggregate(&self, comm: &[u32], count: usize, ctl: &Control) -> Result<Level> {
        let n = self.n();
        let mut work = Work::new(ctl)?;
        // members by community
        let mut start = Buffer::<usize>::zeroed("community-start", count + 1, ctl)?;
        for &c in comm {
            work.tick("community-start")?;
            start[c as usize + 1] += 1;
        }
        for c in 0..count {
            work.tick("community-start")?;
            start[c + 1] += start[c];
        }
        let mut at = Buffer::collect("community-cursor", count + 1, start.iter().copied(), ctl)?;
        let mut members = Buffer::<u32>::zeroed("community-members", n, ctl)?;
        for u in 0..n {
            work.tick("community-members")?;
            members[at[comm[u] as usize]] = u as u32;
            at[comm[u] as usize] += 1;
        }
        drop(at);
        let mut off = Buffer::<usize>::zeroed("community-offsets", count + 1, ctl)?;
        let mut adj = Growing::new("community-edges", ctl)?;
        let mut w = Growing::new("community-weights", ctl)?;
        let mut selfw = Buffer::<f64>::zeroed("community-self-loops", count, ctl)?;
        let mut k = Buffer::<f64>::zeroed("community-degrees", count, ctl)?;
        let mut acc = Buffer::<f64>::zeroed("community-accumulator", count, ctl)?;
        let mut stamp = Buffer::splat("community-stamp", count, usize::MAX, ctl)?;
        let mut touched: Growing<u32> = Growing::new("community-touched", ctl)?;
        for c in 0..count {
            touched.clear();
            let mut internal = 0.0;
            for &u in &members[start[c]..start[c + 1]] {
                let u = u as usize;
                selfw[c] += self.selfw[u];
                k[c] += self.k[u];
                let (r, ws) = self.row(u);
                work.tick_n(r.len() + 1, "community-aggregate")?;
                for (i, &v) in r.iter().enumerate() {
                    let d = comm[v as usize] as usize;
                    if d == c {
                        internal += ws[i];
                    } else {
                        if stamp[d] != c {
                            stamp[d] = c;
                            acc[d] = 0.0;
                            touched.push(d as u32)?;
                        }
                        acc[d] += ws[i];
                    }
                }
            }
            // an internal edge is seen from both ends
            selfw[c] += internal / 2.0;
            touched.sort_unstable();
            adj.reserve(touched.len())?;
            w.reserve(touched.len())?;
            for &d in touched.iter() {
                adj.push(d)?;
                w.push(acc[d as usize])?;
            }
            off[c + 1] = adj.len();
        }
        Ok(Level {
            off,
            adj,
            w,
            selfw,
            k,
            m2: self.m2,
        })
    }
}

/// Number the communities by first appearance. Returns the count.
fn renumber(comm: &mut [u32], ctl: &Control) -> Result<usize> {
    let mut map = Buffer::splat("community-renumber", comm.len(), u32::MAX, ctl)?;
    let mut work = Work::new(ctl)?;
    let mut next = 0u32;
    for c in comm.iter_mut() {
        work.tick("community-renumber")?;
        if map[*c as usize] == u32::MAX {
            map[*c as usize] = next;
            next += 1;
        }
        *c = map[*c as usize];
    }
    Ok(next as usize)
}

/// Bounded double-buffered active-set queue with O(1) membership deduplication.
///
/// Capacity equals the level's node count, which always suffices because two flag bits
/// (`cur_bit` and `next_bit`) ensure each node appears at most once in the current wave
/// and at most once in the next wave. Sorting each sparse wave before draining keeps
/// vertex evaluation in ascending index order with sequential memory access.
struct ActiveSet {
    cur: Buffer<u32>,
    next: Buffer<u32>,
    flags: Buffer<u8>,
    cur_bit: u8,
    next_bit: u8,
}

impl ActiveSet {
    fn new(cap: usize, ctl: &Control) -> Result<Self> {
        Ok(Self {
            cur: Buffer::new("community-active-cur", cap, ctl)?,
            next: Buffer::new("community-active-next", cap, ctl)?,
            flags: Buffer::zeroed("community-active-flags", cap, ctl)?,
            cur_bit: 1,
            next_bit: 2,
        })
    }

    #[inline]
    fn cur_is_empty(&self) -> bool {
        self.cur.is_empty()
    }

    #[inline]
    fn cur_len(&self) -> usize {
        self.cur.len()
    }

    #[inline]
    fn next_is_empty(&self) -> bool {
        self.next.is_empty()
    }

    #[inline]
    fn next_len(&self) -> usize {
        self.next.len()
    }

    /// Queue `v` for the next wave unless it is already upcoming in the current wave or
    /// already queued for the next wave.
    #[inline]
    fn push_next(&mut self, v: usize) {
        if (self.flags[v] & (self.cur_bit | self.next_bit)) == 0 {
            self.flags[v] |= self.next_bit;
            self.next.push_within(v as u32);
        }
    }

    /// Mark `u` as popped from the current wave so later moves in this wave may re-queue
    /// `u` into the next wave.
    #[inline]
    fn mark_visited(&mut self, u: usize) {
        self.flags[u] &= !self.cur_bit;
    }

    /// Promote `next` to `cur` after the current wave has been fully drained.
    fn advance_wave(&mut self) {
        self.cur.clear();
        std::mem::swap(&mut self.cur, &mut self.next);
        std::mem::swap(&mut self.cur_bit, &mut self.next_bit);
    }

    /// Sort `cur` in ascending node-index order while polling cancellation and deadlines
    /// every `<= CHECK_EVERY` operations. Uses `next` (which must be empty) as scratch
    /// for bottom-up merges when the wave exceeds `BLOCK`.
    fn sort_cur(&mut self, work: &mut Work<'_>) -> Result<()> {
        debug_assert!(self.next.is_empty());
        let len = self.cur.len();
        if len <= 1 {
            return Ok(());
        }
        const RUN: usize = super::BLOCK;
        if len <= RUN {
            work.tick_n(len, "community-active-sort")?;
            self.cur.sort_unstable();
            return Ok(());
        }
        for chunk in self.cur.chunks_mut(RUN) {
            work.tick_n(chunk.len(), "community-active-sort")?;
            chunk.sort_unstable();
        }
        let mut width = RUN;
        while width < len {
            self.next.clear();
            let mut lo = 0;
            while lo < len {
                let mid = (lo + width).min(len);
                let hi = (lo + 2 * width).min(len);
                let (mut i, mut j) = (lo, mid);
                while i < mid || j < hi {
                    let step = super::CHECK_EVERY.min((mid - i) + (hi - j));
                    work.tick_n(step, "community-active-sort")?;
                    let mut rem = step;
                    while rem > 0 && i < mid && j < hi {
                        if self.cur[i] <= self.cur[j] {
                            self.next.push_within(self.cur[i]);
                            i += 1;
                        } else {
                            self.next.push_within(self.cur[j]);
                            j += 1;
                        }
                        rem -= 1;
                    }
                    if rem > 0 && i < mid {
                        let take = rem.min(mid - i);
                        for &x in &self.cur[i..i + take] {
                            self.next.push_within(x);
                        }
                        i += take;
                        rem -= take;
                    }
                    if rem > 0 && j < hi {
                        let take = rem.min(hi - j);
                        for &x in &self.cur[j..j + take] {
                            self.next.push_within(x);
                        }
                        j += take;
                    }
                }
                lo = hi;
            }
            std::mem::swap(&mut self.cur, &mut self.next);
            width *= 2;
        }
        self.next.clear();
        Ok(())
    }

    /// Clear both buffers and all membership flags, polling cancellation and deadlines
    /// in bounded chunks.
    fn clear_all(&mut self, work: &mut Work<'_>) -> Result<()> {
        if self.cur.is_empty() && self.next.is_empty() {
            return Ok(());
        }
        if (self.cur.len() + self.next.len()) * 4 >= self.flags.len() {
            for chunk in self.flags.chunks_mut(super::CHECK_EVERY) {
                work.tick_n(chunk.len(), "community-active-clear")?;
                chunk.fill(0);
            }
        } else {
            for chunk in self.cur.chunks(super::CHECK_EVERY) {
                work.tick_n(chunk.len(), "community-active-clear")?;
                for &u in chunk {
                    self.flags[u as usize] = 0;
                }
            }
            for chunk in self.next.chunks(super::CHECK_EVERY) {
                work.tick_n(chunk.len(), "community-active-clear")?;
                for &u in chunk {
                    self.flags[u as usize] = 0;
                }
            }
        }
        self.cur.clear();
        self.next.clear();
        Ok(())
    }
}

enum MoveOutcome {
    Stayed,
    Moved { ku: f64, best: usize },
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LocalMovingStats {
    full_sweeps: u64,
    confirming_sweeps: u64,
    sparse_visits: u64,
    total_visits: u64,
    late_visits: u64,
    moves: u64,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn evaluate_node(
    lv: &Level,
    u: usize,
    comm: &mut [u32],
    tot: &mut [f64],
    acc: &mut [f64],
    stamp: &mut [u64],
    visit_id: u64,
    touched: &mut Growing<u32>,
    res: f64,
    work: &mut Work<'_>,
) -> Result<MoveOutcome> {
    let (r, ws) = lv.row(u);
    work.tick_n(r.len() + 1, "community-local-moving")?;
    if r.is_empty() {
        return Ok(MoveOutcome::Stayed);
    }
    touched.clear();
    for (i, &v) in r.iter().enumerate() {
        let c = comm[v as usize] as usize;
        if stamp[c] != visit_id {
            stamp[c] = visit_id;
            acc[c] = 0.0;
            touched.push(c as u32)?;
        }
        acc[c] += ws[i];
    }
    let cu = comm[u] as usize;
    let ku = lv.k[u];
    tot[cu] -= ku;
    let own = if stamp[cu] == visit_id { acc[cu] } else { 0.0 };
    let mut best = cu;
    let mut best_gain = own - res * tot[cu] * ku / lv.m2;
    for &c in touched.iter() {
        let c = c as usize;
        let gain = acc[c] - res * tot[c] * ku / lv.m2;
        if gain > best_gain + 1e-12 {
            best = c;
            best_gain = gain;
        }
    }
    tot[best] += ku;
    if best != cu {
        comm[u] = best as u32;
        Ok(MoveOutcome::Moved { ku, best })
    } else {
        Ok(MoveOutcome::Stayed)
    }
}

/// Enqueue neighbours of a moved node `u` that may have gained an improving move.
///
/// During a full index-order sweep starting from an empty queue (`only_before_u`),
/// neighbours `v > u` are evaluated later in the same sweep and need not be queued.
/// A neighbour already in `best` only needs reactivation when the added community-volume
/// penalty `res * ku * k[v] / m2` can outweigh the new internal edge weight `w(u, v)`.
#[allow(clippy::too_many_arguments)]
#[inline]
fn enqueue_affected_neighbors(
    lv: &Level,
    u: usize,
    ku: f64,
    best: usize,
    comm: &[u32],
    res: f64,
    only_before_u: bool,
    active: &mut ActiveSet,
    work: &mut Work<'_>,
) -> Result<()> {
    let (r, ws) = lv.row(u);
    let limit = if only_before_u {
        r.partition_point(|&v| (v as usize) < u)
    } else {
        r.len()
    };
    if limit == 0 {
        return Ok(());
    }
    let vol_scale = res * ku / lv.m2;
    let mut start = 0;
    while start < limit {
        let end = (start + super::CHECK_EVERY).min(limit);
        work.tick_n(end - start, "community-local-moving")?;
        for i in start..end {
            let v = r[i] as usize;
            if v == u {
                continue;
            }
            if comm[v] as usize != best || ws[i] <= vol_scale * lv.k[v] + 1e-11 {
                active.push_next(v);
            }
        }
        start = end;
    }
    Ok(())
}

/// Move nodes to the neighbouring community of the best modularity gain until a
/// confirming full sweep moves none. Returns whether any node moved.
///
/// Early dense sweeps run in ascending index order; once the active neighbourhood shrinks
/// below a quarter of the nodes, late sweeps drain ascending active-set waves and then
/// run a confirming full sweep so no improving move caused by non-adjacent community
/// volume shifts is ever missed.
fn local_moving(
    lv: &Level,
    comm: &mut [u32],
    res: f64,
    max_sweeps: u32,
    ctl: &Control,
) -> Result<bool> {
    local_moving_inner(
        lv,
        comm,
        res,
        max_sweeps,
        ctl,
        #[cfg(test)]
        None,
    )
}

/// Minimum level size for sparse active-set waves. Below this size (e.g., coarse
/// aggregated levels with a handful of supernodes), a full sweep is already trivial and
/// avoids extra confirming passes when each supernode shifts a large share of total volume.
const MIN_SPARSE_NODES: usize = 32;

fn local_moving_inner(
    lv: &Level,
    comm: &mut [u32],
    res: f64,
    max_sweeps: u32,
    ctl: &Control,
    #[cfg(test)] mut stats: Option<&mut LocalMovingStats>,
) -> Result<bool> {
    ctl.check()?;
    let n = lv.n();
    if n <= 1 || max_sweeps == 0 || lv.m2 <= 0.0 {
        return Ok(false);
    }
    let mut tot = Buffer::<f64>::zeroed("community-totals", n, ctl)?;
    let mut work = Work::new(ctl)?;
    for u in 0..n {
        work.tick("community-totals")?;
        tot[comm[u] as usize] += lv.k[u];
    }
    let mut acc = Buffer::<f64>::zeroed("community-accumulator", n, ctl)?;
    let mut stamp = Buffer::<u64>::zeroed("community-stamp", n, ctl)?;
    let mut touched: Growing<u32> = Growing::new("community-touched", ctl)?;
    let use_sparse = max_sweeps > 1 && n >= MIN_SPARSE_NODES;
    let mut active = ActiveSet::new(if use_sparse { n } else { 0 }, ctl)?;

    let visit_budget = (max_sweeps as u64).saturating_mul(n as u64);
    let n_u64 = n as u64;
    let dense_threshold = (n / 4).max(1);
    let mut visits = 0u64;
    let mut visit_id = 0u64;
    let mut any = false;
    #[cfg(test)]
    let mut after_sparse = false;

    while visit_budget.saturating_sub(visits) >= n_u64 {
        ctl.check()?;
        debug_assert!(active.cur_is_empty() && active.next_is_empty());

        #[cfg(test)]
        {
            if let Some(s) = stats.as_deref_mut() {
                s.full_sweeps += 1;
                if after_sparse {
                    s.confirming_sweeps += 1;
                }
            }
            after_sparse = false;
        }

        let mut moved = false;
        for u in 0..n {
            visit_id += 1;
            visits += 1;
            if let MoveOutcome::Moved { ku, best } = evaluate_node(
                lv,
                u,
                comm,
                &mut tot,
                &mut acc,
                &mut stamp,
                visit_id,
                &mut touched,
                res,
                &mut work,
            )? {
                moved = true;
                #[cfg(test)]
                if let Some(s) = stats.as_deref_mut() {
                    s.moves += 1;
                }
                if use_sparse && active.next_len() < dense_threshold {
                    enqueue_affected_neighbors(
                        lv,
                        u,
                        ku,
                        best,
                        comm,
                        res,
                        true,
                        &mut active,
                        &mut work,
                    )?;
                }
            }
        }
        if !moved {
            break;
        }
        any = true;
        let remaining = visit_budget.saturating_sub(visits);
        if remaining < n_u64 {
            break;
        }
        if !use_sparse {
            continue;
        }
        if active.next_is_empty() {
            // Every move only affected forward neighbours evaluated later in this sweep
            // (or strong same-community neighbours), yet community volumes still shifted;
            // continue to run a confirming full sweep.
            #[cfg(test)]
            {
                after_sparse = true;
            }
            continue;
        }
        if active.next_len() >= dense_threshold {
            // Most nodes remain active; another dense full sweep avoids draining a
            // near-full wave before confirming.
            active.clear_all(&mut work)?;
            continue;
        }
        if remaining < n_u64.saturating_add(active.next_len() as u64) {
            // Remaining visit budget cannot fit both a sparse wave and the confirming
            // full sweep; spend the remaining budget directly on a full sweep so total
            // visits stay strictly within `max_sweeps * n`.
            active.clear_all(&mut work)?;
            #[cfg(test)]
            {
                after_sparse = true;
            }
            continue;
        }

        active.advance_wave();
        #[cfg(test)]
        {
            after_sparse = true;
        }
        while !active.cur_is_empty() {
            if active.cur_len() >= dense_threshold {
                active.clear_all(&mut work)?;
                #[cfg(test)]
                {
                    after_sparse = false;
                }
                break;
            }
            let remaining = visit_budget.saturating_sub(visits);
            if remaining < n_u64.saturating_add(active.cur_len() as u64) {
                // Reserve the remaining `>= n` visits for the confirming full sweep.
                active.clear_all(&mut work)?;
                break;
            }
            active.sort_cur(&mut work)?;
            ctl.check()?;
            for i in 0..active.cur.len() {
                debug_assert!(i == 0 || active.cur[i - 1] < active.cur[i]);
                let u = active.cur[i] as usize;
                active.mark_visited(u);
                visit_id += 1;
                visits += 1;
                #[cfg(test)]
                if let Some(s) = stats.as_deref_mut() {
                    s.sparse_visits += 1;
                }
                if let MoveOutcome::Moved { ku, best } = evaluate_node(
                    lv,
                    u,
                    comm,
                    &mut tot,
                    &mut acc,
                    &mut stamp,
                    visit_id,
                    &mut touched,
                    res,
                    &mut work,
                )? {
                    #[cfg(test)]
                    if let Some(s) = stats.as_deref_mut() {
                        s.moves += 1;
                    }
                    enqueue_affected_neighbors(
                        lv,
                        u,
                        ku,
                        best,
                        comm,
                        res,
                        false,
                        &mut active,
                        &mut work,
                    )?;
                }
            }
            active.advance_wave();
        }
    }

    #[cfg(test)]
    if let Some(s) = stats {
        s.total_visits = visits;
        s.late_visits = visits.saturating_sub(n as u64);
    }

    Ok(any)
}

/// Leiden's refinement: inside each community, singletons merge into well-connected
/// parts of it. Returns the refined partition with dense numbers, and its count.
///
/// A singleton chooses among the parts it may join with probability proportional to
/// `exp(gain / theta)`. The gain is measured in units of edge weight, so multiplying
/// every weight by a factor has the effect of dividing `theta` by it.
fn refine(
    lv: &Level,
    comm: &[u32],
    res: f64,
    theta: f64,
    rng: &mut Rng,
    ctl: &Control,
) -> Result<(Buffer<u32>, usize)> {
    let n = lv.n();
    let mut work = Work::new(ctl)?;
    let mut refined = Buffer::collect("leiden-refined", n, 0..n as u32, ctl)?;
    let mut size = Buffer::splat("leiden-size", n, 1u32, ctl)?;
    // K_R: the degree of each refined community
    let mut kr = Buffer::collect("leiden-degrees", n, lv.k.iter().copied(), ctl)?;
    // the degree of each community of the partition
    let mut kc = Buffer::<f64>::zeroed("leiden-community-degrees", n, ctl)?;
    for u in 0..n {
        work.tick("leiden-community-degrees")?;
        kc[comm[u] as usize] += lv.k[u];
    }
    // E(R, C - R): the weight between a refined community and the rest of its community
    let mut ext = Buffer::<f64>::zeroed("leiden-external", n, ctl)?;
    for u in 0..n {
        let (r, ws) = lv.row(u);
        work.tick_n(r.len() + 1, "leiden-external")?;
        for (i, &v) in r.iter().enumerate() {
            if comm[v as usize] == comm[u] {
                ext[u] += ws[i];
            }
        }
    }
    let mut order = Buffer::collect("leiden-order", n, 0..n as u32, ctl)?;
    for i in (1..n).rev() {
        work.tick("leiden-order")?;
        order.swap(i, rng.below(i + 1));
    }
    let mut acc = Buffer::<f64>::zeroed("leiden-accumulator", n, ctl)?;
    let mut stamp = Buffer::splat("leiden-stamp", n, usize::MAX, ctl)?;
    let mut touched: Growing<u32> = Growing::new("leiden-touched", ctl)?;
    let mut cand: Growing<(u32, f64)> = Growing::new("leiden-candidates", ctl)?;
    let mut weights: Growing<f64> = Growing::new("leiden-weights", ctl)?;
    for (step, &v) in order.iter().enumerate() {
        let v = v as usize;
        work.tick("leiden-refine")?;
        if size[refined[v] as usize] != 1 {
            continue;
        }
        let c = comm[v];
        let kv = lv.k[v];
        // v must be well connected to its community
        if ext[v] < res * kv * (kc[c as usize] - kv) / lv.m2 {
            continue;
        }
        touched.clear();
        let (r, ws) = lv.row(v);
        work.tick_n(r.len(), "leiden-refine")?;
        for (i, &x) in r.iter().enumerate() {
            if comm[x as usize] != c {
                continue;
            }
            let rr = refined[x as usize] as usize;
            if stamp[rr] != step {
                stamp[rr] = step;
                acc[rr] = 0.0;
                touched.push(rr as u32)?;
            }
            acc[rr] += ws[i];
        }
        cand.clear();
        let mut top = 0.0f64;
        for &rr in touched.iter() {
            let rr = rr as usize;
            if rr == refined[v] as usize {
                continue;
            }
            // the part must itself be well connected to the community
            if ext[rr] < res * kr[rr] * (kc[c as usize] - kr[rr]) / lv.m2 {
                continue;
            }
            // the gain of the move in units of edge weight, as local moving measures it
            let gain = acc[rr] - res * kr[rr] * kv / lv.m2;
            if gain >= 0.0 {
                top = top.max(gain);
                cand.push((rr as u32, gain))?;
            }
        }
        if cand.is_empty() {
            continue;
        }
        // staying alone has gain 0 and is a choice too
        weights.clear();
        for c in cand.iter() {
            weights.push(((c.1 - top) / theta).exp())?;
        }
        let stay = ((0.0 - top) / theta).exp();
        let total: f64 = weights.iter().sum::<f64>() + stay;
        let mut pick = rng.next_f64() * total;
        let mut chosen = None;
        for (i, wgt) in weights.iter().enumerate() {
            if pick < *wgt {
                chosen = Some(i);
                break;
            }
            pick -= wgt;
        }
        let Some(i) = chosen else { continue };
        let (target, _) = cand[i];
        let target = target as usize;
        let old = refined[v] as usize;
        let to_target = acc[target];
        refined[v] = target as u32;
        size[old] = 0;
        size[target] += 1;
        kr[target] += kv;
        ext[target] = ext[target] + ext[old] - 2.0 * to_target;
    }
    let count = renumber(&mut refined, ctl)?;
    Ok((refined, count))
}

/// Split each community into its connected pieces in `g`.
fn split_connected(g: &Csr, labels: &[u32], ctl: &Control) -> Result<Buffer<u32>> {
    let n = g.n();
    let mut out = Buffer::splat("community-pieces", n, u32::MAX, ctl)?;
    let mut work = Work::new(ctl)?;
    let mut next = 0u32;
    let mut stack: Growing<u32> = Growing::new("community-piece-stack", ctl)?;
    for s in 0..n {
        work.tick("community-pieces")?;
        if out[s] != u32::MAX {
            continue;
        }
        out[s] = next;
        stack.push(s as u32)?;
        while let Some(u) = stack.pop() {
            let row = g.row(u);
            work.tick_n(row.len() + 1, "community-pieces")?;
            for &v in row {
                if out[v as usize] == u32::MAX && labels[v as usize] == labels[s] {
                    out[v as usize] = next;
                    stack.push(v)?;
                }
            }
        }
        next += 1;
    }
    Ok(out)
}

pub fn run(g: &Graph, p: &Params, ctl: &Control) -> Result<Output> {
    run_view(g.as_view(), p, ctl)
}

#[doc(hidden)]
pub fn run_view(g: super::graph::GraphView<'_>, p: &Params, ctl: &Control) -> Result<Output> {
    run_parallel(g, p, &super::Par::single(), ctl)
}

#[doc(hidden)]
pub fn run_parallel(
    g: super::graph::GraphView<'_>,
    p: &Params,
    par: &super::Par,
    ctl: &Control,
) -> Result<Output> {
    if p.resolution <= 0.0 {
        return Err(bad("louvain", "resolution must be above 0"));
    }
    let sym = g.weighted_sym(ctl)?;
    let n = sym.n();
    let mut levels: Vec<Vec<u32>> = Vec::new();
    let mut modularity: Vec<f64> = Vec::new();
    if n == 0 {
        return Ok(Output { levels, modularity });
    }
    let base = Level::from_csr_parallel(&sym, par, ctl)?;
    let mut rng = Rng::new(p.seed);
    // The first local sweep reads exactly the level used for modularity.
    // Keep one copy until a coarser level is actually built.
    let mut coarse = None;
    let mut comm = Buffer::collect("community-membership", n, 0..n as u32, ctl)?;
    // the node of the current level that each original node is in
    let mut node_of = Buffer::collect("community-node-of", n, 0..n as u32, ctl)?;
    let mut last_q = f64::NEG_INFINITY;
    for level in 0..p.max_levels.max(1) {
        ctl.check()?;
        let lv = coarse.as_ref().unwrap_or(&base);
        local_moving(lv, &mut comm, p.resolution, p.max_sweeps, ctl)?;
        let mut dense = Buffer::collect("community-dense", comm.len(), comm.iter().copied(), ctl)?;
        let count = renumber(&mut dense, ctl)?;
        let mut flat = Buffer::collect(
            "community-level",
            n,
            node_of.iter().map(|&x| dense[x as usize]),
            ctl,
        )?;
        if p.leiden {
            // Leiden reports each community split into its connected pieces
            flat = split_connected(&sym, &flat, ctl)?;
        }
        renumber(&mut flat, ctl)?;
        let q = base.modularity(&flat, p.resolution, ctl)?;
        // a later level that changes nothing ends the run
        if level > 0 && levels.last().is_some_and(|l| l[..] == flat[..]) {
            break;
        }
        let gain = q - last_q;
        levels.push(flat.into_output());
        modularity.push(q);
        last_q = q;
        if level > 0 && gain < p.tolerance {
            break;
        }
        if level + 1 >= p.max_levels.max(1) || count == lv.n() {
            break;
        }
        // aggregate: by the communities (Louvain) or by the refinement of them (Leiden)
        let (parts, pcount) = if p.leiden {
            refine(
                lv,
                &dense,
                p.resolution,
                p.randomness.max(1e-9),
                &mut rng,
                ctl,
            )?
        } else {
            let copy = Buffer::collect("community-parts", dense.len(), dense.iter().copied(), ctl)?;
            (copy, count)
        };
        if pcount == lv.n() {
            // nothing merged: another level would be the same
            break;
        }
        let next = lv.aggregate(&parts, pcount, ctl)?;
        // each aggregated node starts in the community its members were in
        let mut start = Buffer::<u32>::zeroed("community-membership", pcount, ctl)?;
        for u in 0..lv.n() {
            start[parts[u] as usize] = dense[u];
        }
        par.chunks_mut(&mut node_of, super::BLOCK, |_, rows| {
            let mut work = Work::new(ctl)?;
            for x in rows {
                work.tick("community-node-of")?;
                *x = parts[*x as usize];
            }
            Ok(())
        })?;
        coarse = Some(next);
        comm = start;
    }
    Ok(Output { levels, modularity })
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    fn two_cliques() -> Graph {
        let mut e = Vec::new();
        for a in 0..5u32 {
            for b in a + 1..5 {
                e.push((a, b));
                e.push((a + 5, b + 5));
            }
        }
        e.push((4, 5));
        ugraph(10, &e)
    }

    #[test]
    fn louvain_finds_two_cliques() {
        let o = run(&two_cliques(), &Params::default(), &Control::unlimited()).unwrap();
        let top = o.levels.last().unwrap();
        assert!(top[..5].iter().all(|&c| c == top[0]));
        assert!(top[5..].iter().all(|&c| c == top[5]));
        assert_ne!(top[0], top[5]);
        assert!(*o.modularity.last().unwrap() > 0.4);
    }

    fn connected(g: &Graph, labels: &[u32]) -> bool {
        let s = g.simple(&Control::unlimited()).unwrap();
        split_connected(&s, labels, &Control::unlimited())
            .unwrap()
            .iter()
            .max()
            == labels.iter().max()
    }

    #[test]
    fn leiden_on_the_karate_club() {
        let g = ugraph(34, &karate());
        assert_eq!(g.m(), 156);
        let p = Params {
            leiden: true,
            seed: 1,
            ..Params::default()
        };
        let a = run(&g, &p, &Control::unlimited()).unwrap();
        let b = run(&g, &p, &Control::unlimited()).unwrap();
        assert_eq!(a.levels, b.levels, "same seed, same result");
        let q = *a.modularity.last().unwrap();
        assert!(q >= 0.41, "modularity {q}");
        for l in &a.levels {
            assert!(connected(&g, l));
        }
        let lou = run(&g, &Params::default(), &Control::unlimited()).unwrap();
        assert!(*lou.modularity.last().unwrap() >= 0.38);
    }

    /// Planted groups with noisy links between them, from a fixed generator.
    fn planted(n: u32, groups: u32, seed: u64) -> Graph {
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut e = Vec::new();
        for a in 0..n {
            for _ in 0..4 {
                let same = next() % 10 < 7;
                let b = if same {
                    (next() % (n / groups) as u64) as u32 * groups + a % groups
                } else {
                    (next() % n as u64) as u32
                };
                if a != b && b < n {
                    e.push((a.min(b), a.max(b)));
                }
            }
        }
        e.sort_unstable();
        e.dedup();
        ugraph(n, &e)
    }

    #[test]
    fn leiden_is_connected_and_no_worse_than_louvain_on_random_graphs() {
        for (n, groups, seed) in [(200, 5, 11), (300, 8, 12), (400, 4, 13), (150, 3, 14)] {
            let g = planted(n, groups, seed);
            let lou = run(&g, &Params::default(), &Control::unlimited()).unwrap();
            let lei = run(
                &g,
                &Params {
                    leiden: true,
                    seed: 3,
                    ..Params::default()
                },
                &Control::unlimited(),
            )
            .unwrap();
            let (ql, qe) = (
                *lou.modularity.last().unwrap(),
                *lei.modularity.last().unwrap(),
            );
            // Leiden refines each level, so it may only differ from Louvain by a small margin
            assert!(qe >= ql - 0.01, "n={n}: leiden {qe} against louvain {ql}");
            for l in &lei.levels {
                assert!(connected(&g, l), "n={n}: a community is split");
            }
        }
    }

    /// Modularity from its definition over an undirected edge list without repeats.
    fn reference_modularity(n: usize, edges: &[(u32, u32)], labels: &[u32], res: f64) -> f64 {
        let m = edges.len() as f64;
        let mut deg = vec![0.0; n];
        let mut inside = std::collections::BTreeMap::<u32, f64>::new();
        let mut tot = std::collections::BTreeMap::<u32, f64>::new();
        for &(a, b) in edges {
            deg[a as usize] += 1.0;
            deg[b as usize] += 1.0;
            if labels[a as usize] == labels[b as usize] {
                *inside.entry(labels[a as usize]).or_default() += 1.0;
            }
        }
        for u in 0..n {
            *tot.entry(labels[u]).or_default() += deg[u];
        }
        tot.iter()
            .map(|(c, t)| inside.get(c).unwrap_or(&0.0) / m - res * (t / (2.0 * m)).powi(2))
            .sum()
    }

    fn edges_of(g: &Graph) -> Vec<(u32, u32)> {
        (0..g.n() as u32)
            .flat_map(|u| g.out.row(u).iter().map(move |&v| (u, v)))
            .filter(|&(u, v)| u < v)
            .collect()
    }

    /// The modularity a run reports for each level is the modularity of that level's
    /// partition of the original graph, for Louvain and for Leiden, at several
    /// resolutions. Louvain reaches the known optimum region on the karate club.
    #[test]
    fn reported_modularity_matches_a_recomputation() {
        let mut graphs = vec![ugraph(34, &karate())];
        for (n, groups, seed) in [(200, 5, 21), (300, 8, 22), (150, 3, 23)] {
            graphs.push(planted(n, groups, seed));
        }
        for g in &graphs {
            let e = edges_of(g);
            for leiden in [false, true] {
                for resolution in [0.5, 1.0, 2.0] {
                    let p = Params {
                        leiden,
                        resolution,
                        seed: 4,
                        ..Params::default()
                    };
                    let o = run(g, &p, &Control::unlimited()).unwrap();
                    assert!(!o.levels.is_empty());
                    for (l, q) in o.levels.iter().zip(&o.modularity) {
                        let want = reference_modularity(g.n(), &e, l, resolution);
                        assert!(
                            (q - want).abs() < 1e-9,
                            "n={} leiden={leiden} res={resolution}: {q} against {want}",
                            g.n()
                        );
                    }
                    // each level is no worse than the one below it
                    for w in o.modularity.windows(2) {
                        assert!(w[1] >= w[0] - 1e-12, "{:?}", o.modularity);
                    }
                }
            }
        }
        let karate = run(&graphs[0], &Params::default(), &Control::unlimited()).unwrap();
        assert!(*karate.modularity.last().unwrap() >= 0.41);
    }

    /// Each part of `refined` is connected through edges inside it.
    fn parts_are_connected(lv: &Level, refined: &[u32]) -> bool {
        let n = lv.n();
        let mut seen = vec![false; n];
        let mut pieces = std::collections::BTreeMap::<u32, u32>::new();
        for s in 0..n {
            if seen[s] {
                continue;
            }
            *pieces.entry(refined[s]).or_default() += 1;
            seen[s] = true;
            let mut stack = vec![s];
            while let Some(u) = stack.pop() {
                for &v in lv.row(u).0 {
                    let v = v as usize;
                    if !seen[v] && refined[v] == refined[s] {
                        seen[v] = true;
                        stack.push(v);
                    }
                }
            }
        }
        pieces.values().all(|&k| k == 1)
    }

    /// Leiden's refinement on its own, without the split that `run` applies to what it
    /// reports. Each refined part lies inside one community and is connected inside it,
    /// even when a community is given as two pieces with no edge between them, and the
    /// refinement merges nodes rather than leaving every node alone.
    #[test]
    fn refinement_parts_are_connected_and_inside_their_communities() {
        let ctl = Control::unlimited();
        let mut cases = Vec::new();
        // two cliques with no edge between them, given as one community
        let mut e = Vec::new();
        for a in 0..5u32 {
            for b in a + 1..5 {
                e.push((a, b));
                e.push((a + 5, b + 5));
            }
        }
        cases.push((ugraph(10, &e), Some(vec![0u32; 10])));
        cases.push((ugraph(34, &karate()), None));
        for (n, groups, seed) in [(200, 5, 31), (300, 8, 32), (400, 4, 33)] {
            cases.push((planted(n, groups, seed), None));
        }
        for (g, given) in cases {
            let lv = Level::from_csr(&g.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
            let comm = match given {
                Some(c) => c,
                None => {
                    let mut c: Vec<u32> = (0..lv.n() as u32).collect();
                    local_moving(&lv, &mut c, 1.0, 50, &ctl).unwrap();
                    c
                }
            };
            for (seed, theta) in [(1, 0.01), (2, 0.01), (3, 0.5)] {
                let (refined, count) =
                    refine(&lv, &comm, 1.0, theta, &mut Rng::new(seed), &ctl).unwrap();
                assert!(count < lv.n(), "the refinement merged nothing");
                for u in 0..lv.n() {
                    for v in 0..lv.n() {
                        if refined[u] == refined[v] {
                            assert_eq!(comm[u], comm[v], "a part spans two communities");
                        }
                    }
                }
                assert!(
                    parts_are_connected(&lv, &refined),
                    "a refined part is disconnected (n={}, seed {seed})",
                    lv.n()
                );
            }
        }
    }

    #[test]
    fn isolated_nodes_and_empty_graph() {
        let g = ugraph(3, &[]);
        let o = run(&g, &Params::default(), &Control::unlimited()).unwrap();
        assert_eq!(o.levels[0], vec![0, 1, 2]);
        let g = ugraph(0, &[]);
        assert!(
            run(&g, &Params::default(), &Control::unlimited())
                .unwrap()
                .levels
                .is_empty()
        );
    }

    /// Reference full-sweep local moving (the pre-active-set baseline), recording visit
    /// and sweep counts for differential comparison.
    fn local_moving_full_baseline(
        lv: &Level,
        comm: &mut [u32],
        res: f64,
        max_sweeps: u32,
        ctl: &Control,
        stats: &mut LocalMovingStats,
    ) -> Result<bool> {
        ctl.check()?;
        let n = lv.n();
        if n <= 1 || max_sweeps == 0 || lv.m2 <= 0.0 {
            return Ok(false);
        }
        let mut tot = Buffer::<f64>::zeroed("community-totals", n, ctl)?;
        let mut work = Work::new(ctl)?;
        for u in 0..n {
            work.tick("community-totals")?;
            tot[comm[u] as usize] += lv.k[u];
        }
        let mut acc = Buffer::<f64>::zeroed("community-accumulator", n, ctl)?;
        let mut stamp = Buffer::<u64>::zeroed("community-stamp", n, ctl)?;
        let mut touched: Growing<u32> = Growing::new("community-touched", ctl)?;
        let mut visit_id = 0u64;
        let mut any = false;
        for _ in 0..max_sweeps {
            ctl.check()?;
            stats.full_sweeps += 1;
            let mut moved = false;
            for u in 0..n {
                visit_id += 1;
                stats.total_visits += 1;
                if let MoveOutcome::Moved { .. } = evaluate_node(
                    lv,
                    u,
                    comm,
                    &mut tot,
                    &mut acc,
                    &mut stamp,
                    visit_id,
                    &mut touched,
                    res,
                    &mut work,
                )? {
                    moved = true;
                    stats.moves += 1;
                }
            }
            if !moved {
                break;
            }
            any = true;
        }
        stats.late_visits = stats.total_visits.saturating_sub(n as u64);
        Ok(any)
    }

    /// End-to-end multi-level Louvain/Leiden using `local_moving_full_baseline`.
    fn run_full_baseline(g: &Graph, p: &Params, ctl: &Control) -> Result<Output> {
        if p.resolution <= 0.0 {
            return Err(bad("louvain", "resolution must be above 0"));
        }
        let sym = g.weighted_sym(ctl)?;
        let n = sym.n();
        let mut levels: Vec<Vec<u32>> = Vec::new();
        let mut modularity: Vec<f64> = Vec::new();
        if n == 0 {
            return Ok(Output { levels, modularity });
        }
        let base = Level::from_csr(&sym, ctl)?;
        let mut rng = Rng::new(p.seed);
        let mut lv = Level::from_csr(&sym, ctl)?;
        let mut comm = Buffer::collect("community-membership", n, 0..n as u32, ctl)?;
        let mut node_of = Buffer::collect("community-node-of", n, 0..n as u32, ctl)?;
        let mut last_q = f64::NEG_INFINITY;
        for level in 0..p.max_levels.max(1) {
            ctl.check()?;
            let mut stats = LocalMovingStats::default();
            local_moving_full_baseline(
                &lv,
                &mut comm,
                p.resolution,
                p.max_sweeps,
                ctl,
                &mut stats,
            )?;
            let mut dense =
                Buffer::collect("community-dense", comm.len(), comm.iter().copied(), ctl)?;
            let count = renumber(&mut dense, ctl)?;
            let mut flat = Buffer::collect(
                "community-level",
                n,
                node_of.iter().map(|&x| dense[x as usize]),
                ctl,
            )?;
            if p.leiden {
                flat = split_connected(&sym, &flat, ctl)?;
            }
            renumber(&mut flat, ctl)?;
            let q = base.modularity(&flat, p.resolution, ctl)?;
            if level > 0 && levels.last().is_some_and(|l| l[..] == flat[..]) {
                break;
            }
            let gain = q - last_q;
            levels.push(flat.into_output());
            modularity.push(q);
            last_q = q;
            if level > 0 && gain < p.tolerance {
                break;
            }
            if level + 1 >= p.max_levels.max(1) || count == lv.n() {
                break;
            }
            let (parts, pcount) = if p.leiden {
                refine(
                    &lv,
                    &dense,
                    p.resolution,
                    p.randomness.max(1e-9),
                    &mut rng,
                    ctl,
                )?
            } else {
                let copy =
                    Buffer::collect("community-parts", dense.len(), dense.iter().copied(), ctl)?;
                (copy, count)
            };
            if pcount == lv.n() {
                break;
            }
            let next = lv.aggregate(&parts, pcount, ctl)?;
            let mut start = Buffer::<u32>::zeroed("community-membership", pcount, ctl)?;
            for u in 0..lv.n() {
                start[parts[u] as usize] = dense[u];
            }
            let mut work = Work::new(ctl)?;
            for x in node_of.iter_mut() {
                work.tick("community-node-of")?;
                *x = parts[*x as usize];
            }
            lv = next;
            comm = start;
        }
        Ok(Output { levels, modularity })
    }

    /// Verify that no single vertex in `lv` has a strictly improving modularity move
    /// (> 1e-12) to any neighbouring community.
    fn assert_local_optimum(lv: &Level, comm: &[u32], res: f64) {
        let n = lv.n();
        if n <= 1 || lv.m2 <= 0.0 {
            return;
        }
        let mut tot = vec![0.0f64; n];
        for u in 0..n {
            tot[comm[u] as usize] += lv.k[u];
        }
        for u in 0..n {
            let (r, ws) = lv.row(u);
            if r.is_empty() {
                continue;
            }
            let mut weights = std::collections::BTreeMap::<usize, f64>::new();
            for (i, &v) in r.iter().enumerate() {
                *weights.entry(comm[v as usize] as usize).or_default() += ws[i];
            }
            let cu = comm[u] as usize;
            let ku = lv.k[u];
            let own = *weights.get(&cu).unwrap_or(&0.0);
            let own_gain = own - res * (tot[cu] - ku) * ku / lv.m2;
            for (&c, &w_c) in &weights {
                if c == cu {
                    continue;
                }
                let gain = w_c - res * tot[c] * ku / lv.m2;
                assert!(
                    gain <= own_gain + 1e-11,
                    "missed improving move: node {u} from comm {cu} (gain={own_gain}) to {c} (gain={gain}, diff={})",
                    gain - own_gain
                );
            }
        }
    }

    fn weighted_ugraph(n: u32, edges: &[(u32, u32, f32)]) -> Graph {
        let mut src = Vec::with_capacity(edges.len() * 2);
        let mut dst = Vec::with_capacity(edges.len() * 2);
        let mut w = Vec::with_capacity(edges.len() * 2);
        for &(a, b, wt) in edges {
            src.push(a as u64);
            dst.push(b as u64);
            w.push(wt);
            if a != b {
                src.push(b as u64);
                dst.push(a as u64);
                w.push(wt);
            }
        }
        Graph::build(
            super::super::RawEdges {
                nodes: (0..n as u64).collect(),
                src,
                dst,
                w: Some(w),
                symmetric: true,
            },
            super::super::Aggregate::Sum,
            &super::super::Par::single(),
            &Control::unlimited(),
        )
        .unwrap()
    }

    /// Skewed multi-hub graph: `hubs` high-degree hubs each tied to `spokes_per_hub`
    /// low-degree spokes, plus deterministic cross-cluster links and a reverse-indexed
    /// boundary chain that triggers multi-sweep cascading moves.
    fn skewed_hub_graph(hubs: u32, spokes_per_hub: u32, chain_len: u32, seed: u64) -> Graph {
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let hub_block = hubs * (1 + spokes_per_hub);
        let total = hub_block + chain_len;
        let mut e = Vec::new();
        for h in 0..hubs {
            let base = h * (1 + spokes_per_hub);
            for s in 1..=spokes_per_hub {
                let u = base + s;
                e.push((base, u));
                // local triangles around spokes so communities are cohesive
                if s > 1 {
                    e.push((u - 1, u));
                }
            }
            // sparse cross-hub bridge edges
            if h + 1 < hubs {
                let next_base = (h + 1) * (1 + spokes_per_hub);
                e.push((base + spokes_per_hub, next_base + 1));
            }
        }
        // noisy skewed links biased toward hubs
        for _ in 0..(hub_block / 3) {
            let h = (next() % hubs as u64) as u32 * (1 + spokes_per_hub);
            let v = (next() % hub_block as u64) as u32;
            if h != v {
                e.push((h.min(v), h.max(v)));
            }
        }
        // reverse-indexed ladder chain attached to hub 0 at its high end so a full
        // ascending sweep propagates changes only 1-2 hops per sweep while the sparse
        // active-set queue resolves the cascade locally
        if chain_len >= 4 {
            for i in 0..chain_len {
                let u = hub_block + i;
                if i + 1 < chain_len {
                    e.push((u, u + 1));
                }
                if i + 2 < chain_len {
                    e.push((u, u + 2));
                }
            }
            // anchor the high end of the chain to hub 0
            e.push((0, total - 1));
            e.push((1, total - 1));
            e.push((2, total - 2));
        }
        e.sort_unstable();
        e.dedup();
        ugraph(total, &e)
    }

    /// Many settled disconnected cliques plus one slow-converging reverse-weighted
    /// cascade component and a few isolated vertices.
    ///
    /// Edge weights along the chain strictly increase toward the high-index anchor
    /// clique, so an ascending full sweep moves nodes forward one hop per sweep while a
    /// sparse active-set queue resolves the cascade locally in a tiny fraction of visits.
    fn disconnected_with_slow_component(
        settled_cliques: u32,
        clique_size: u32,
        chain_len: u32,
        isolated: u32,
    ) -> Graph {
        let mut e = Vec::new();
        for c in 0..settled_cliques {
            let base = c * clique_size;
            for a in 0..clique_size {
                for b in a + 1..clique_size {
                    e.push((base + a, base + b, 10.0f32));
                }
            }
        }
        let chain_base = settled_cliques * clique_size;
        let anchor_size = 6u32;
        let anchor_base = chain_base + chain_len;
        let anchor_w = 10.0f32 + chain_len as f32 * 2.0;
        for a in 0..anchor_size {
            for b in a + 1..anchor_size {
                e.push((anchor_base + a, anchor_base + b, anchor_w));
            }
        }
        for i in 0..chain_len {
            let u = chain_base + i;
            if i + 1 < chain_len {
                // Strictly increasing weights toward the high-index anchor ensure each
                // ascending sweep shifts nodes only one step right before the next node
                // moves away.
                e.push((u, u + 1, 1.0 + (i as f32) * 1.5));
            }
        }
        if chain_len >= 1 {
            e.push((chain_base + chain_len - 1, anchor_base, anchor_w));
        }
        let total = anchor_base + anchor_size + isolated;
        weighted_ugraph(total, &e)
    }

    #[test]
    fn confirming_full_sweep_catches_non_adjacent_community_volume_shift() {
        // Construct a graph where node z = 0 starts in community B (1) and strictly
        // prefers B over C (2) before any moves:
        //   - z = 0 (comm B): edges (0,1):10 [to B], (0,2):8 [to C], k[0]=18
        //   - b_anchor = 1, b_mate = 3 (comm B): edge (1,3):50
        //   - c_anchor = 2, c_mate = 4 (comm C): edge (2,4):500 -> tot[C]=1008
        //   - b_hub = 5, b_hub2 = 6 (comm B): edge (5,6):300, (5,7):150, (5,8):150
        //     -> initial tot[B] = 1028, tot[B] - k[0] = 1010
        //   - u1 = 7 (comm 7), u2 = 8 (comm 8): NOT adjacent to z = 0!
        //   - plus 20 settled disjoint 3-cliques (nodes 9..69) so queue stays sparse.
        //
        // During sweep 0:
        //   - At u = 0 (z): gain(B) = 10 - 1010*18/2456 = 2.60 > gain(C) = 8 - 1008*18/2456 = 0.61 -> stays in B!
        //   - At u = 7, 8: both move into B, raising tot[B] from 1028 to 1328 (+300).
        // Now z = 0 has gain(B) = 10 - 1310*18/2456 = 0.40 < gain(C) = 0.61 -> z MUST move to C!
        // Neither neighbour of z (1 or 2) moved, so ONLY the confirming full sweep finds z -> C.
        let mut edges = vec![
            (0, 1, 10.0f32),
            (0, 2, 8.0),
            (1, 3, 50.0),
            (2, 4, 500.0),
            (5, 6, 300.0),
            (5, 7, 150.0),
            (5, 8, 150.0),
        ];
        let mut init_comm = vec![1u32, 1, 2, 1, 2, 1, 1, 7, 8];
        for c in 0..20u32 {
            let b = 9 + c * 3;
            edges.push((b, b + 1, 1.0));
            edges.push((b + 1, b + 2, 1.0));
            edges.push((b, b + 2, 1.0));
            init_comm.extend([b, b, b]);
        }
        let n = init_comm.len() as u32;
        let g = weighted_ugraph(n, &edges);
        let ctl = Control::unlimited();
        let lv = Level::from_csr(&g.weighted_sym(&ctl).unwrap(), &ctl).unwrap();

        let mut comm_sparse = init_comm.clone();
        let mut stats_sparse = LocalMovingStats::default();
        let moved_sparse = local_moving_inner(
            &lv,
            &mut comm_sparse,
            1.0,
            100,
            &ctl,
            Some(&mut stats_sparse),
        )
        .unwrap();

        let mut comm_base = init_comm;
        let mut stats_base = LocalMovingStats::default();
        let moved_base =
            local_moving_full_baseline(&lv, &mut comm_base, 1.0, 100, &ctl, &mut stats_base)
                .unwrap();

        assert!(moved_sparse);
        assert!(moved_base);
        assert_eq!(
            comm_sparse[0], 2,
            "confirming sweep must move z=0 from B(1) to C(2) after non-adjacent volume shift"
        );
        assert_eq!(comm_sparse, comm_base);
        assert!(
            stats_sparse.confirming_sweeps >= 1,
            "expected confirming full sweep, got {stats_sparse:?}"
        );
        assert_local_optimum(&lv, &comm_sparse, 1.0);
    }

    #[test]
    fn same_community_neighbor_volume_penalty_triggers_reactivation() {
        // At resolution = 2.0, vertex 0 starts in B (1) with a positive stay margin
        // (+1.0) over C (2) before vertex 5 moves into B:
        //   - 0 (B): (0,1):20 [B], (0,2):19 [C], (0,5):1 [comm 5] -> k[0] = 40
        //   - 1, 3 (B): (1,3):40 -> k[1] = 60, k[3] = 40
        //   - 6, 7 (B): (5,6):120, (6,7):120 -> k[5] = 121, k[6] = 240, k[7] = 120
        //   - initial tot[B] = 500, tot[B] - k[0] = 460
        //   - 2, 4 (C): (2,4):220.5 -> k[2] = 239.5, k[4] = 220.5, tot[C] = 460
        //   - plus 20 settled 3-cliques (weight 20 each, +2400 to m2) -> m2 = 3481, n = 68
        //
        // Before 5 joins B: gain_0(B) - gain_0(C) = +1.0 > 0, so 0 stays in B during
        // sweep 0. When 5 moves into B via (5,6), its backward neighbour 0 is already in
        // B, yet res * k[5] * k[0] / m2 = 2.78 > w(0,5) = 1.0, so 0 is reactivated into
        // the sparse wave and leaves B for C (gain_0(B) - gain_0(C) = -0.78 < 0).
        let mut edges = vec![
            (0, 1, 20.0f32),
            (0, 2, 19.0),
            (1, 3, 40.0),
            (2, 4, 220.5),
            (0, 5, 1.0),
            (5, 6, 120.0),
            (6, 7, 120.0),
        ];
        // comm: 0,1,3,6,7 in B(1); 2,4 in C(2); 5 starts alone in 5 and joins B(1) via (5,6)
        let mut init_comm = vec![1u32, 1, 2, 1, 2, 5, 1, 1];
        for c in 0..20u32 {
            let b = 8 + c * 3;
            edges.push((b, b + 1, 20.0));
            edges.push((b + 1, b + 2, 20.0));
            edges.push((b, b + 2, 20.0));
            init_comm.extend([b, b, b]);
        }
        let g = weighted_ugraph(init_comm.len() as u32, &edges);
        let ctl = Control::unlimited();
        let lv = Level::from_csr(&g.weighted_sym(&ctl).unwrap(), &ctl).unwrap();

        let res = 2.0;
        // Verify initial stay margin for vertex 0 is strictly positive before 5 joins B,
        // and becomes strictly negative once 5 joins B.
        let mut tot = vec![0.0f64; lv.n()];
        for (u, &c) in init_comm.iter().enumerate() {
            tot[c as usize] += lv.k[u];
        }
        let k0 = lv.k[0];
        let k5 = lv.k[5];
        let stay_before =
            (20.0 - res * (tot[1] - k0) * k0 / lv.m2) - (19.0 - res * tot[2] * k0 / lv.m2);
        let stay_after =
            (21.0 - res * (tot[1] + k5 - k0) * k0 / lv.m2) - (19.0 - res * tot[2] * k0 / lv.m2);
        assert!(
            stay_before > 0.5,
            "expected positive stay margin before move: {stay_before}"
        );
        assert!(
            stay_after < -0.5,
            "expected negative stay margin after move: {stay_after}"
        );

        let mut comm_sparse = init_comm.clone();
        let mut stats_sparse = LocalMovingStats::default();
        local_moving_inner(
            &lv,
            &mut comm_sparse,
            res,
            100,
            &ctl,
            Some(&mut stats_sparse),
        )
        .unwrap();

        let mut comm_base = init_comm;
        let mut stats_base = LocalMovingStats::default();
        local_moving_full_baseline(&lv, &mut comm_base, res, 100, &ctl, &mut stats_base).unwrap();

        assert_eq!(comm_sparse[5], 1, "vertex 5 should join B(1)");
        assert_eq!(
            comm_sparse[0], 2,
            "vertex 0 should be reactivated and move from B(1) to C(2)"
        );
        assert_eq!(comm_sparse, comm_base);
        assert!(
            stats_sparse.sparse_visits >= 1,
            "vertex 0 must be reactivated in a sparse wave: {stats_sparse:?}"
        );
        assert_eq!(
            stats_sparse.moves, 2,
            "expected exactly two moves (5->B in sweep 0, 0->C in sparse wave): {stats_sparse:?}"
        );
        assert_eq!(
            stats_sparse.full_sweeps, 2,
            "expected sweep 0 + one zero-move confirming sweep (proving 0 moved in sparse wave): {stats_sparse:?}"
        );
        assert_local_optimum(&lv, &comm_sparse, res);
        assert_local_optimum(&lv, &comm_base, res);
        let q_sparse = lv.modularity(&comm_sparse, res, &ctl).unwrap();
        let q_base = lv.modularity(&comm_base, res, &ctl).unwrap();
        assert!(
            (q_sparse - q_base).abs() < 1e-9,
            "modularity mismatch: sparse={q_sparse} base={q_base}"
        );
    }

    #[test]
    fn differential_matches_baseline_on_skewed_and_disconnected_graphs() {
        let ctl = Control::unlimited();
        let graphs: Vec<(&str, Graph, bool)> = vec![
            ("karate", ugraph(34, &karate()), true),
            ("planted-200", planted(200, 5, 41), true),
            ("skewed-hubs", skewed_hub_graph(6, 25, 18, 51), true),
            (
                "disconnected-mixed",
                disconnected_with_slow_component(30, 5, 20, 7),
                false,
            ),
            (
                "disconnected-unweighted",
                {
                    let mut e = Vec::new();
                    for c in 0..20u32 {
                        let base = c * 5;
                        for a in 0..5 {
                            for b in a + 1..5 {
                                e.push((base + a, base + b));
                            }
                        }
                    }
                    // Add a second component from karate shifted by 100
                    for &(a, b) in &karate() {
                        e.push((100 + a, 100 + b));
                    }
                    ugraph(140, &e)
                },
                true,
            ),
            (
                "weighted-skewed",
                weighted_ugraph(
                    60,
                    &(0..60u32)
                        .flat_map(|u| {
                            let hub = (u / 15) * 15;
                            let mut v = Vec::new();
                            if u != hub {
                                v.push((hub, u, 3.0 + (u % 5) as f32));
                            }
                            if u + 1 < 60 {
                                v.push((u, u + 1, if u % 15 == 14 { 0.5 } else { 2.0 }));
                            }
                            v
                        })
                        .collect::<Vec<_>>(),
                ),
                false,
            ),
        ];

        for (name, g, unweighted) in &graphs {
            let sym = g.weighted_sym(&ctl).unwrap();
            let lv = Level::from_csr(&sym, &ctl).unwrap();
            let edge_list = if *unweighted { Some(edges_of(g)) } else { None };

            for res in [0.5, 1.0, 2.0] {
                // Single-level local_moving differential check
                let mut comm_sparse: Vec<u32> = (0..lv.n() as u32).collect();
                let mut stats_sparse = LocalMovingStats::default();
                let moved_sparse = local_moving_inner(
                    &lv,
                    &mut comm_sparse,
                    res,
                    100,
                    &ctl,
                    Some(&mut stats_sparse),
                )
                .unwrap();

                let mut comm_base: Vec<u32> = (0..lv.n() as u32).collect();
                let mut stats_base = LocalMovingStats::default();
                let moved_base = local_moving_full_baseline(
                    &lv,
                    &mut comm_base,
                    res,
                    100,
                    &ctl,
                    &mut stats_base,
                )
                .unwrap();

                assert_eq!(moved_sparse, moved_base, "{name} res={res}");
                assert_local_optimum(&lv, &comm_sparse, res);
                let q_lm_sparse = lv.modularity(&comm_sparse, res, &ctl).unwrap();
                let q_lm_base = lv.modularity(&comm_base, res, &ctl).unwrap();
                assert!(
                    q_lm_sparse >= q_lm_base - 0.015,
                    "{name} res={res}: local_moving sparse Q={q_lm_sparse} worse than baseline Q={q_lm_base}"
                );

                // Full multi-level Louvain (deterministic) & Leiden (multi-seed average
                // to avoid single-seed RNG variance at low resolution).
                let p_lou = Params {
                    leiden: false,
                    resolution: res,
                    seed: 7,
                    ..Params::default()
                };
                let out_sparse = run(g, &p_lou, &ctl).unwrap();
                let out_base = run_full_baseline(g, &p_lou, &ctl).unwrap();
                assert!(!out_sparse.levels.is_empty(), "{name}");
                for (l, &q) in out_sparse.levels.iter().zip(&out_sparse.modularity) {
                    let want = if let Some(ref e) = edge_list {
                        reference_modularity(g.n(), e, l, res)
                    } else {
                        lv.modularity(l, res, &ctl).unwrap()
                    };
                    assert!(
                        (q - want).abs() < 1e-9,
                        "{name} louvain res={res}: {q} vs {want}"
                    );
                }
                let q_top_sparse = *out_sparse.modularity.last().unwrap();
                let q_top_base = *out_base.modularity.last().unwrap();
                // Both runs reach exact local optima; at low resolution (0.5) on a small
                // random graph, merging two coarse groups differently can shift final
                // greedy Louvain modularity by ~0.02.
                let tol = if res < 1.0 { 0.025 } else { 0.01 };
                assert!(
                    q_top_sparse >= q_top_base - tol,
                    "{name} louvain res={res}: top Q sparse={q_top_sparse} vs base={q_top_base}"
                );

                let seeds = [1u64, 3, 7, 11, 19];
                let mut sum_sparse = 0.0;
                let mut sum_base = 0.0;
                for &seed in &seeds {
                    let p_lei = Params {
                        leiden: true,
                        resolution: res,
                        seed,
                        ..Params::default()
                    };
                    let out_sparse = run(g, &p_lei, &ctl).unwrap();
                    let out_base = run_full_baseline(g, &p_lei, &ctl).unwrap();
                    assert!(!out_sparse.levels.is_empty(), "{name}");
                    for (l, &q) in out_sparse.levels.iter().zip(&out_sparse.modularity) {
                        let want = if let Some(ref e) = edge_list {
                            reference_modularity(g.n(), e, l, res)
                        } else {
                            lv.modularity(l, res, &ctl).unwrap()
                        };
                        assert!(
                            (q - want).abs() < 1e-9,
                            "{name} leiden seed={seed} res={res}: {q} vs {want}"
                        );
                        assert!(
                            connected(g, l),
                            "{name} seed={seed} res={res}: Leiden community disconnected"
                        );
                    }
                    sum_sparse += *out_sparse.modularity.last().unwrap();
                    sum_base += *out_base.modularity.last().unwrap();
                }
                let mean_sparse = sum_sparse / seeds.len() as f64;
                let mean_base = sum_base / seeds.len() as f64;
                assert!(
                    mean_sparse >= mean_base - tol,
                    "{name} leiden res={res}: mean top Q sparse={mean_sparse} vs base={mean_base}"
                );
            }
        }
    }

    #[test]
    fn active_set_sharply_reduces_late_sweep_vertex_visits() {
        let ctl = Control::unlimited();

        // Case 1: Many settled disconnected cliques + one slow reverse-indexed cascade.
        // Baseline rescans all ~950 nodes on every cascade sweep; active-set touches only
        // the small active neighbourhood and finishes with a confirming full sweep.
        let disc = disconnected_with_slow_component(180, 5, 40, 10);
        let lv_disc = Level::from_csr(&disc.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm_sparse: Vec<u32> = (0..lv_disc.n() as u32).collect();
        let mut comm_base = comm_sparse.clone();
        // Start with the 180 cliques already converged and the chain in singletons to
        // isolate late-sweep behaviour cleanly (as happens after sweep 0 or level 1+).
        for c in 0..180u32 {
            let base = c * 5;
            for k in 0..5 {
                comm_sparse[(base + k) as usize] = base;
                comm_base[(base + k) as usize] = base;
            }
        }
        let mut stats_sparse = LocalMovingStats::default();
        let mut stats_base = LocalMovingStats::default();
        local_moving_inner(
            &lv_disc,
            &mut comm_sparse,
            1.0,
            100,
            &ctl,
            Some(&mut stats_sparse),
        )
        .unwrap();
        local_moving_full_baseline(&lv_disc, &mut comm_base, 1.0, 100, &ctl, &mut stats_base)
            .unwrap();

        assert_local_optimum(&lv_disc, &comm_sparse, 1.0);
        assert!(
            stats_base.full_sweeps >= 6,
            "baseline should need many sweeps, got {stats_base:?}"
        );
        assert!(
            stats_sparse.sparse_visits > 0 && stats_sparse.confirming_sweeps >= 1,
            "expected active-set sparse phase + confirming sweep, got {stats_sparse:?}"
        );
        assert!(
            stats_sparse.late_visits * 3 < stats_base.late_visits,
            "expected >=3x reduction in late-sweep visits: sparse={stats_sparse:?} base={stats_base:?}"
        );
        assert!(
            stats_sparse.sparse_visits * 10 < stats_base.late_visits,
            "expected >=10x reduction in active-phase visits vs baseline late visits: sparse={stats_sparse:?} base={stats_base:?}"
        );

        // Case 2: Cold-start (singleton initial communities) on an unweighted skewed
        // multi-hub graph where late sweeps only touch a small boundary set.
        let skewed = skewed_hub_graph(12, 70, 36, 99);
        let lv_skew = Level::from_csr(&skewed.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm_sparse: Vec<u32> = (0..lv_skew.n() as u32).collect();
        let mut comm_base = comm_sparse.clone();
        let mut stats_sparse = LocalMovingStats::default();
        let mut stats_base = LocalMovingStats::default();
        local_moving_inner(
            &lv_skew,
            &mut comm_sparse,
            1.0,
            100,
            &ctl,
            Some(&mut stats_sparse),
        )
        .unwrap();
        local_moving_full_baseline(&lv_skew, &mut comm_base, 1.0, 100, &ctl, &mut stats_base)
            .unwrap();

        assert_local_optimum(&lv_skew, &comm_sparse, 1.0);
        let q_sparse = lv_skew.modularity(&comm_sparse, 1.0, &ctl).unwrap();
        let q_base = lv_skew.modularity(&comm_base, 1.0, &ctl).unwrap();
        assert!(
            q_sparse >= q_base - 0.01,
            "skewed Q regression: sparse={q_sparse} base={q_base}"
        );
        assert!(
            stats_base.full_sweeps >= 5,
            "baseline should take multiple sweeps on skewed graph, got {stats_base:?}"
        );
        assert!(
            stats_sparse.sparse_visits > 0 && stats_sparse.confirming_sweeps >= 1,
            "expected sparse phase + confirming sweep on skewed graph, got {stats_sparse:?}"
        );
        assert!(
            stats_sparse.sparse_visits * 20 < stats_base.late_visits,
            "expected >20x reduction in active-phase visits vs baseline late visits on skewed graph: sparse={stats_sparse:?} base={stats_base:?}"
        );
        assert!(
            stats_sparse.total_visits < stats_base.total_visits,
            "expected fewer total visits on skewed graph: sparse={stats_sparse:?} base={stats_base:?}"
        );

        // Case 3: Cold-start skewed multi-hub graph with a reverse-weighted boundary
        // cascade that forces many late sweeps in baseline while active-set touches only
        // the chain after the hubs settle.
        let mut w_edges = Vec::new();
        let hubs = 10u32;
        let spokes = 80u32;
        let hub_block = hubs * (1 + spokes);
        for h in 0..hubs {
            let base = h * (1 + spokes);
            for s in 1..=spokes {
                w_edges.push((base, base + s, 10.0f32));
                if s > 1 {
                    w_edges.push((base + s - 1, base + s, 4.0f32));
                }
            }
            if h + 1 < hubs {
                w_edges.push((base + spokes, (h + 1) * (1 + spokes) + 1, 0.5f32));
            }
        }
        let chain_len = 24u32;
        for i in 0..chain_len {
            let u = hub_block + i;
            if i + 1 < chain_len {
                w_edges.push((u, u + 1, 1.0 + (i as f32) * 1.5));
            }
        }
        w_edges.push((hub_block + chain_len - 1, 0, 50.0f32));
        let skewed_cascade = weighted_ugraph(hub_block + chain_len, &w_edges);
        let lv_sc = Level::from_csr(&skewed_cascade.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm_sparse: Vec<u32> = (0..lv_sc.n() as u32).collect();
        let mut comm_base = comm_sparse.clone();
        let mut stats_sparse = LocalMovingStats::default();
        let mut stats_base = LocalMovingStats::default();
        local_moving_inner(
            &lv_sc,
            &mut comm_sparse,
            1.0,
            100,
            &ctl,
            Some(&mut stats_sparse),
        )
        .unwrap();
        local_moving_full_baseline(&lv_sc, &mut comm_base, 1.0, 100, &ctl, &mut stats_base)
            .unwrap();

        assert_local_optimum(&lv_sc, &comm_sparse, 1.0);
        let q_sc_sparse = lv_sc.modularity(&comm_sparse, 1.0, &ctl).unwrap();
        let q_sc_base = lv_sc.modularity(&comm_base, 1.0, &ctl).unwrap();
        assert!(
            q_sc_sparse >= q_sc_base - 0.01,
            "skewed cascade Q regression: sparse={q_sc_sparse} base={q_sc_base}"
        );
        assert!(
            stats_base.full_sweeps >= 8,
            "baseline should need >=8 sweeps on skewed cascade, got {stats_base:?}"
        );
        assert!(
            stats_sparse.sparse_visits > 0 && stats_sparse.confirming_sweeps >= 1,
            "expected sparse phase + confirming sweep on skewed cascade, got {stats_sparse:?}"
        );
        assert!(
            stats_sparse.late_visits * 3 < stats_base.late_visits,
            "expected >3x reduction in late-sweep visits on skewed cascade: sparse={stats_sparse:?} base={stats_base:?}"
        );
        assert!(
            stats_sparse.total_visits * 2 < stats_base.total_visits,
            "expected >2x reduction in total visits on skewed cascade: sparse={stats_sparse:?} base={stats_base:?}"
        );
    }

    #[test]
    fn seeded_repeatability_and_max_sweeps_bounds() {
        let ctl = Control::unlimited();
        let graphs = [
            ugraph(34, &karate()),
            planted(200, 5, 71),
            skewed_hub_graph(5, 25, 16, 72),
            disconnected_with_slow_component(25, 4, 16, 5),
        ];

        for g in &graphs {
            for leiden in [false, true] {
                for seed in [0u64, 1, 42] {
                    let p = Params {
                        leiden,
                        seed,
                        ..Params::default()
                    };
                    let a = run(g, &p, &ctl).unwrap();
                    let b = run(g, &p, &ctl).unwrap();
                    assert_eq!(a.levels, b.levels, "seeded repeatability failed");
                    assert_eq!(a.modularity, b.modularity);
                }
            }

            // max_sweeps = 1 must have exact bit-for-bit parity with baseline,
            // including Leiden's seeded RNG refinement sequence.
            for leiden in [false, true] {
                let p = Params {
                    leiden,
                    seed: 13,
                    max_sweeps: 1,
                    ..Params::default()
                };
                let sparse = run(g, &p, &ctl).unwrap();
                let base = run_full_baseline(g, &p, &ctl).unwrap();
                assert_eq!(sparse.levels, base.levels);
                assert_eq!(sparse.modularity, base.modularity);
            }
        }

        // max_sweeps = 0 performs zero visits and leaves communities unchanged
        let lv = Level::from_csr(&graphs[0].weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm: Vec<u32> = (0..lv.n() as u32).collect();
        let orig = comm.clone();
        let mut stats = LocalMovingStats::default();
        assert!(!local_moving_inner(&lv, &mut comm, 1.0, 0, &ctl, Some(&mut stats)).unwrap());
        assert_eq!(comm, orig);
        assert_eq!(stats.total_visits, 0);

        // max_sweeps = 2 caps both full sweeps and total vertex visits strictly within
        // `max_sweeps * n`, including on the 32-vertex sparse-threshold boundary.
        let slow = disconnected_with_slow_component(20, 4, 30, 0);
        let lv_slow = Level::from_csr(&slow.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm: Vec<u32> = (0..lv_slow.n() as u32).collect();
        let mut stats = LocalMovingStats::default();
        local_moving_inner(&lv_slow, &mut comm, 1.0, 2, &ctl, Some(&mut stats)).unwrap();
        assert!(
            stats.full_sweeps <= 2,
            "full sweeps exceeded max_sweeps=2: {stats:?}"
        );
        assert!(
            stats.total_visits <= 2 * lv_slow.n() as u64,
            "total visits exceeded max_sweeps*n: {stats:?}"
        );

        // 32-vertex boundary fixture: (0,1,6), (1,2,5), (2,3,13) + 28 isolated nodes,
        // resolution = 1.0.
        // At max_sweeps = 2: remaining budget after sweep 0 (32) cannot fit both the
        // 1-vertex sparse wave and the 32-vertex confirming sweep, so it goes straight
        // to the confirming full sweep (total_visits == 64, sparse_visits == 0,
        // confirming_sweeps == 1).
        // At max_sweeps = 3: the 1-vertex sparse wave fits with room for the confirming
        // sweep (sparse_visits == 1, confirming_sweeps == 1, total_visits == 65).
        let g32 = weighted_ugraph(32, &[(0, 1, 6.0), (1, 2, 5.0), (2, 3, 13.0)]);
        let lv32 = Level::from_csr(&g32.weighted_sym(&ctl).unwrap(), &ctl).unwrap();
        let mut comm32_2: Vec<u32> = (0..32u32).collect();
        let mut stats32_2 = LocalMovingStats::default();
        local_moving_inner(&lv32, &mut comm32_2, 1.0, 2, &ctl, Some(&mut stats32_2)).unwrap();
        assert_eq!(stats32_2.total_visits, 64, "{stats32_2:?}");
        assert_eq!(stats32_2.sparse_visits, 0, "{stats32_2:?}");
        assert_eq!(stats32_2.confirming_sweeps, 1, "{stats32_2:?}");
        assert_eq!(stats32_2.full_sweeps, 2, "{stats32_2:?}");

        let mut comm32_3: Vec<u32> = (0..32u32).collect();
        let mut stats32_3 = LocalMovingStats::default();
        local_moving_inner(&lv32, &mut comm32_3, 1.0, 3, &ctl, Some(&mut stats32_3)).unwrap();
        assert_eq!(stats32_3.sparse_visits, 1, "{stats32_3:?}");
        assert_eq!(stats32_3.confirming_sweeps, 1, "{stats32_3:?}");
        assert_eq!(stats32_3.total_visits, 65, "{stats32_3:?}");
        assert_eq!(stats32_3.full_sweeps, 2, "{stats32_3:?}");

        // Single-node graph
        let single = ugraph(1, &[]);
        let out = run(&single, &Params::default(), &ctl).unwrap();
        assert_eq!(out.levels, vec![vec![0]]);
    }

    #[test]
    fn active_set_memory_admission_and_cancellation() {
        use super::super::memory::probe;
        use std::cell::Cell;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        let g = disconnected_with_slow_component(60, 5, 30, 0);
        let sym = g.weighted_sym(&Control::unlimited()).unwrap();
        let lv = Level::from_csr(&sym, &Control::unlimited()).unwrap();
        let n = lv.n() as u64;

        // Budget large enough for tot (8n) + acc (8n) + stamp (8n) + cur (4n) = 28n,
        // but too small to admit next (4n) + flags (1n).
        let tight_limit = 24 * n + 5 * n;
        let tight = Control::new(Arc::new(AtomicBool::new(false)), None, tight_limit);
        let mut comm: Vec<u32> = (0..lv.n() as u32).collect();
        let err = local_moving(&lv, &mut comm, 1.0, 100, &tight);
        assert!(
            matches!(err, Err(crate::Error::BudgetExceeded(_))),
            "expected BudgetExceeded for active queue allocation, got {err:?}"
        );
        assert_eq!(
            tight.remaining(),
            tight_limit,
            "failed active-set allocation leaked memory reservation"
        );

        // Budget of exactly 32n admits tot (8n) + acc (8n) + stamp (8n) + cur (4n) +
        // next (4n), refuses flags (1n), and rolls back all preceding reservations.
        let flag_limit = 32 * n;
        let flag_ctl = Control::new(Arc::new(AtomicBool::new(false)), None, flag_limit);
        let mut comm: Vec<u32> = (0..lv.n() as u32).collect();
        let err = local_moving(&lv, &mut comm, 1.0, 100, &flag_ctl);
        assert!(
            matches!(err, Err(crate::Error::BudgetExceeded(_))),
            "expected BudgetExceeded for active flags allocation, got {err:?}"
        );
        assert_eq!(
            flag_ctl.peak(),
            flag_limit,
            "expected both active queues to be admitted before flags refusal"
        );
        assert_eq!(
            flag_ctl.remaining(),
            flag_limit,
            "failed flags allocation leaked preceding reservations"
        );

        // Expired deadline fails immediately
        let expired = Control::new(
            Arc::new(AtomicBool::new(false)),
            Some(Instant::now()),
            u64::MAX,
        );
        assert!(matches!(
            local_moving(&lv, &mut comm, 1.0, 100, &expired),
            Err(crate::Error::Timeout)
        ));

        // Build a graph that enters a sparse wave after sweep 0 with > BLOCK vertices and
        // > CHECK_EVERY local-moving work units inside that single sparse wave:
        //   - 0..6000: targets in community A, each linked to 15 heavy A-anchors (weight 10)
        //     and one high-index mover m_u = 6000 + u (weight 1) -> 16 edges each -> 96k units
        //   - 6000..12000: singleton movers m_u linked to B-anchor (weight 100) and u (weight 1);
        //     all 6000 move to B in sweep 0, enqueuing 0..6000 (< dense_threshold = 12507)
        //   - 12000..12015: A-anchor 15-clique (weight 5000)
        //   - 12015..12030: B-anchor 15-clique (weight 5000)
        //   - 12030..50030: 38_000 isolated vertices so 6000 < n / 4
        let wave_n = 6_000u32;
        let a_base = 2 * wave_n;
        let b_base = a_base + 15;
        let total_n = b_base + 15 + 38_000;
        let mut sp_edges = Vec::with_capacity((wave_n as usize) * 17 + 210);
        for i in 0..15u32 {
            for j in i + 1..15 {
                sp_edges.push((a_base + i, a_base + j, 5000.0f32));
                sp_edges.push((b_base + i, b_base + j, 5000.0f32));
            }
        }
        for u in 0..wave_n {
            for j in 0..15u32 {
                sp_edges.push((u, a_base + j, 10.0f32));
            }
            let mover = wave_n + u;
            sp_edges.push((u, mover, 1.0f32));
            sp_edges.push((mover, b_base, 100.0f32));
        }
        let sp_g = weighted_ugraph(total_n, &sp_edges);
        let sp_sym = sp_g.weighted_sym(&Control::unlimited()).unwrap();
        let sp_lv = Level::from_csr(&sp_sym, &Control::unlimited()).unwrap();
        let make_sp_init = || {
            let mut init = vec![0u32; total_n as usize];
            for u in 0..wave_n as usize {
                init[u] = a_base;
            }
            for u in wave_n as usize..(2 * wave_n as usize) {
                init[u] = u as u32;
            }
            for u in a_base as usize..(a_base as usize + 15) {
                init[u] = a_base;
            }
            for u in b_base as usize..(b_base as usize + 15) {
                init[u] = b_base;
            }
            for u in (b_base as usize + 15)..total_n as usize {
                init[u] = u as u32;
            }
            init
        };

        // 1. Trigger cancellation strictly AFTER entering a sparse wave (gated on
        //    "community-active-sort"), on the first sparse "community-local-moving" count.
        {
            let mut init = make_sp_init();
            let flag = Arc::new(AtomicBool::new(false));
            let set = flag.clone();
            let in_sparse = Rc::new(Cell::new(false));
            let cancelled = Rc::new(Cell::new(false));
            let after = Rc::new(Cell::new(0usize));
            let (sp, ca, af) = (in_sparse.clone(), cancelled.clone(), after.clone());
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Work(phase, units) = point {
                        if ca.get() {
                            af.set(af.get() + units);
                        } else if phase == "community-active-sort" {
                            sp.set(true);
                        } else if sp.get() && phase == "community-local-moving" {
                            ca.set(true);
                            set.store(true, Ordering::Relaxed);
                        }
                    }
                },
                None,
            );
            let ctl = Control::new(flag, None, u64::MAX);
            let res = local_moving(&sp_lv, &mut init, 1.0, 100, &ctl);
            drop(hook);
            assert!(in_sparse.get(), "never entered sparse wave");
            assert!(
                cancelled.get(),
                "sparse-wave local-moving cancel point not reached"
            );
            assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
            assert!(
                after.get() < super::super::CHECK_EVERY,
                "sparse-wave cancel ran {} units after trigger",
                after.get()
            );
        }

        // 2. Trigger cancellation during the LAST sort step ("community-active-sort")
        //    and assert the error is returned before any sparse vertex is evaluated:
        //    both on the multi-step merge path (`len > BLOCK`, 3rd/final sort step) and
        //    on the single-step path (`len <= BLOCK`, 1st/only sort step).
        {
            let mut init = make_sp_init();
            let flag = Arc::new(AtomicBool::new(false));
            let set = flag.clone();
            let sort_steps = Rc::new(Cell::new(0usize));
            let cancelled = Rc::new(Cell::new(false));
            let sparse_eval_after_sort = Rc::new(Cell::new(false));
            let after = Rc::new(Cell::new(0usize));
            let (ss, ca, se, af) = (
                sort_steps.clone(),
                cancelled.clone(),
                sparse_eval_after_sort.clone(),
                after.clone(),
            );
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Work(phase, units) = point {
                        if ca.get() {
                            af.set(af.get() + units);
                            if phase == "community-local-moving" {
                                se.set(true);
                            }
                        } else if phase == "community-active-sort" {
                            let step = ss.get() + 1;
                            ss.set(step);
                            // 6000 = 4096 + 1904 (2 run sorts) + 1 merge pass = 3rd step is last
                            if step == 3 {
                                ca.set(true);
                                set.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                },
                None,
            );
            let ctl = Control::new(flag, None, u64::MAX);
            let mut stats = LocalMovingStats::default();
            let res = local_moving_inner(&sp_lv, &mut init, 1.0, 100, &ctl, Some(&mut stats));
            drop(hook);
            assert!(cancelled.get(), "final merge active-sort step not reached");
            assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
            assert!(
                !sparse_eval_after_sort.get(),
                "sparse vertex evaluation ran after cancel on final sort step"
            );
            assert_eq!(
                stats.sparse_visits, 0,
                "expected 0 sparse visits after cancel on final sort step: {stats:?}"
            );
            assert_eq!(
                after.get(),
                0,
                "expected 0 work units after final sort cancel"
            );
        }
        {
            // Small sparse wave (2 <= cur.len() <= BLOCK): single sort_unstable step.
            let small_g = disconnected_with_slow_component(20, 5, 10, 0);
            let small_sym = small_g.weighted_sym(&Control::unlimited()).unwrap();
            let small_lv = Level::from_csr(&small_sym, &Control::unlimited()).unwrap();
            let mut init: Vec<u32> = (0..small_lv.n() as u32).collect();
            for c in 0..20u32 {
                let b = c * 5;
                for k in 0..5 {
                    init[(b + k) as usize] = b;
                }
            }
            let flag = Arc::new(AtomicBool::new(false));
            let set = flag.clone();
            let cancelled = Rc::new(Cell::new(false));
            let sparse_eval_after_sort = Rc::new(Cell::new(false));
            let (ca, se) = (cancelled.clone(), sparse_eval_after_sort.clone());
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Work(phase, _) = point {
                        if ca.get() {
                            if phase == "community-local-moving" {
                                se.set(true);
                            }
                        } else if phase == "community-active-sort" {
                            ca.set(true);
                            set.store(true, Ordering::Relaxed);
                        }
                    }
                },
                None,
            );
            let ctl = Control::new(flag, None, u64::MAX);
            let mut stats = LocalMovingStats::default();
            let res = local_moving_inner(&small_lv, &mut init, 1.0, 100, &ctl, Some(&mut stats));
            drop(hook);
            assert!(
                cancelled.get(),
                "single-step active-sort cancel not reached"
            );
            assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
            assert!(
                !sparse_eval_after_sort.get(),
                "sparse vertex evaluation ran after cancel on single-step sort"
            );
            assert_eq!(
                stats.sparse_visits, 0,
                "expected 0 sparse visits after cancel on single-step sort: {stats:?}"
            );
        }

        // 3. Trigger cancellation during polled dense flag clear ("community-active-clear")
        //    on a graph whose flag array spans multiple CHECK_EVERY chunks.
        //    Each disjoint 3-path (3i, 3i+1, 1.0) - (3i+1, 3i+2, 5.0) moves 3i->3i+1 then
        //    3i+1->3i+2, enqueuing 3i (1/3 of all nodes > dense_threshold = n/4) so sweep 0
        //    hits `active.clear_all` across 3 CHECK_EVERY chunks of `flags`.
        {
            let triples = super::super::CHECK_EVERY as u32;
            let dense_n = triples * 3;
            let mut dense_edges = Vec::with_capacity((triples as usize) * 2);
            for i in 0..triples {
                let b = 3 * i;
                dense_edges.push((b, b + 1, 1.0f32));
                dense_edges.push((b + 1, b + 2, 5.0f32));
            }
            let dense_g = weighted_ugraph(dense_n, &dense_edges);
            let dense_sym = dense_g.weighted_sym(&Control::unlimited()).unwrap();
            let dense_lv = Level::from_csr(&dense_sym, &Control::unlimited()).unwrap();
            let mut init: Vec<u32> = (0..dense_n).collect();
            let flag = Arc::new(AtomicBool::new(false));
            let set = flag.clone();
            let cancelled = Rc::new(Cell::new(false));
            let after = Rc::new(Cell::new(0usize));
            let (ca, af) = (cancelled.clone(), after.clone());
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Work(phase, units) = point {
                        if ca.get() {
                            af.set(af.get() + units);
                        } else if phase == "community-active-clear" {
                            ca.set(true);
                            set.store(true, Ordering::Relaxed);
                        }
                    }
                },
                None,
            );
            let ctl = Control::new(flag, None, u64::MAX);
            let res = local_moving(&dense_lv, &mut init, 1.0, 100, &ctl);
            drop(hook);
            assert!(cancelled.get(), "active-clear cancel point not reached");
            assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
            assert!(
                after.get() < super::super::CHECK_EVERY,
                "active-clear cancel ran {} units after trigger",
                after.get()
            );
        }
    }
}
