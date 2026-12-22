//! Betweenness centrality by Brandes' algorithm, exact or sampled (spec F14 §4).
//!
//! Sources run in parallel, each thread adding its dependencies to an array of its own,
//! and the arrays are added in thread order at the end. With one thread the result is
//! exactly reproducible. With several threads, floating-point sums may differ in the last
//! digits between thread counts. A sampled run picks `samples` sources with a seeded
//! shuffle and scales the scores by `n / samples` (Brandes and Pich, 2007). A graph that
//! is read both ways counts each pair twice, so its scores are halved. Weighted calls
//! require finite, strictly positive stored weights and refuse competitive distance
//! additions that cannot retain a strict increase in f64 arithmetic.

use super::Rng;
use super::graph::GraphView;
use super::memory::{Buffer, Heap, Work};
use super::traverse::OrdF64;
use super::{CHECK_EVERY, Control, Graph, Par, bad};
use crate::Result;
use std::cmp::Reverse;

#[derive(Clone, Debug, Default)]
pub struct Params {
    /// sampled sources; 0: every node
    pub samples: usize,
    pub seed: u64,
}

pub fn run(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f64>> {
    run_view(g.as_view(), p, par, ctl)
}

#[doc(hidden)]
pub fn run_view(g: GraphView<'_>, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f64>> {
    let n = g.n();
    let weighted = g.out.w.is_some();
    if let Some(w) = &g.out.w {
        for (i, &x) in w.iter().enumerate() {
            if !x.is_finite() || x <= 0.0 {
                return Err(bad(
                    "betweenness",
                    "edge weights must be finite and strictly positive",
                ));
            }
            if (i + 1).is_multiple_of(CHECK_EVERY) {
                ctl.check()?;
            }
        }
    }
    let mut sources = Buffer::collect("betweenness-sources", n, 0..n as u32, ctl)?;
    let mut work = Work::new(ctl)?;
    if p.samples > 0 && p.samples < n {
        let mut rng = Rng::new(p.seed);
        // a partial Fisher-Yates shuffle
        for i in 0..p.samples {
            work.tick("betweenness-sample")?;
            let j = i + rng.below(n - i);
            sources.swap(i, j);
        }
        sources.truncate(p.samples);
        sources.sort_unstable();
    }
    let incoming = g.inn_parallel(ctl, Some(par))?;
    let inn = &*incoming;
    let threads = par.threads();
    let local = if n >= 1024 && sources.len() >= 16 {
        component_slots(g, inn, ctl)?
    } else {
        None
    };
    let (slots, width) = local
        .as_ref()
        .map_or((&[][..], n), |(map, width)| (&map[..], *width));
    let per = sources.len().div_ceil(threads.max(1)).max(1);
    // per block of sources: the score array and the working arrays of one source, each
    // charged before it is allocated, and the Dijkstra heap as it grows
    let parts = par.blocks(sources.len(), per, |lo, hi| {
        let mut acc = Buffer::<f64>::zeroed("betweenness-scores", n, ctl)?;
        let mut w = Search::new(width, slots, ctl)?;
        let mut work = Work::new(ctl)?;
        for &s in &sources[lo..hi] {
            work.tick("betweenness-source")?;
            if weighted {
                w.dijkstra(g, s, ctl, &mut work)?;
            } else {
                w.bfs(g, s, ctl, &mut work)?;
            }
            w.accumulate(inn, s, &mut acc, &mut work)?;
        }
        Ok(acc)
    })?;
    let mut score = Buffer::<f64>::zeroed("betweenness-output", n, ctl)?;
    for part in parts {
        for (s, x) in score.chunks_mut(CHECK_EVERY).zip(part.chunks(CHECK_EVERY)) {
            ctl.check()?;
            for (s, x) in s.iter_mut().zip(x) {
                *s += x;
            }
        }
    }
    let mut scale = 1.0;
    if p.samples > 0 && p.samples < n {
        scale *= n as f64 / p.samples as f64;
    }
    if g.symmetric {
        scale *= 0.5;
    }
    if scale != 1.0 {
        for s in score.iter_mut() {
            *s *= scale;
        }
    }
    Ok(score.into_output())
}

/// Switch `sigma` to mantissa-plus-exponent representation once any shortest-path count
/// exceeds this threshold, keeping both `sigma` and `1 / sigma` well inside normal f64
/// range on the fast path while preventing `inf / inf = NaN` on deep DAGs.
const SIGMA_SCALE_LIMIT: f64 = 1e150;

/// Normalize a positive normal f64 into `[1.0, 2.0)` and fold its binary exponent into `e`.
#[inline]
fn normalize_scaled(m: f64, e: i64) -> (f64, i64) {
    debug_assert!(m.is_normal() && m > 0.0);
    let bits = m.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let mant = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
    (mant, e + exp)
}

/// Add two non-negative `(mantissa, exp2)` path counts without floating-point overflow.
#[inline]
fn add_scaled(a: (f64, i64), b: (f64, i64)) -> (f64, i64) {
    if a.0 == 0.0 {
        return if b.0 == 0.0 {
            (0.0, 0)
        } else {
            normalize_scaled(b.0, b.1)
        };
    }
    if b.0 == 0.0 {
        return normalize_scaled(a.0, a.1);
    }
    let (mut m1, mut e1) = normalize_scaled(a.0, a.1);
    let (mut m2, mut e2) = normalize_scaled(b.0, b.1);
    if e1 < e2 {
        std::mem::swap(&mut m1, &mut m2);
        std::mem::swap(&mut e1, &mut e2);
    }
    let diff = e1 - e2;
    if diff >= 55 {
        return (m1, e1);
    }
    let scale = f64::from_bits(((1023 - diff) as u64) << 52);
    normalize_scaled(m1 + m2 * scale, e1)
}

/// Multiply a finite `val` by `2^shift` with a single IEEE-754 rounding even when the
/// result lands in the subnormal range.
#[inline]
fn scale_pow2(mut val: f64, mut shift: i64) -> f64 {
    if val == 0.0 || !val.is_finite() || shift == 0 {
        return val;
    }
    if val.is_subnormal() {
        val *= f64::from_bits(((1023 + 54) as u64) << 52);
        shift -= 54;
    }
    let neg = val.is_sign_negative();
    let (m, e) = normalize_scaled(val.abs(), shift);
    let out = if e > 1023 {
        f64::INFINITY
    } else if e >= -1022 {
        m * f64::from_bits(((1023 + e) as u64) << 52)
    } else if e >= -1074 {
        // Exact subnormal power of two `2^e`: enters subnormal range with a single rounding.
        m * f64::from_bits(1u64 << (e + 1074))
    } else if e == -1075 {
        // `m * 0.5` is exact (normal in `[0.5, 1.0)`); multiplying by `2^-1074` rounds once.
        (m * 0.5) * f64::from_bits(1u64)
    } else {
        0.0
    };
    if neg { -out } else { out }
}

/// Every edge stays inside one weak component. Number vertices locally
/// but keep global IDs in queues, heaps and output to preserve tie order.
/// Stop on a giant component before the map outweighs the scratch saving.
fn component_slots(
    g: GraphView<'_>,
    inn: &super::Csr,
    ctl: &Control,
) -> Result<Option<(Buffer<u32>, usize)>> {
    let n = g.n();
    let mut slots = Buffer::splat("betweenness-slots", n, u32::MAX, ctl)?;
    let mut queue = super::memory::Growing::new("betweenness-component", ctl)?;
    let mut work = Work::new(ctl)?;
    let mut width = 0;
    for start in 0..n {
        work.tick("betweenness-components")?;
        if slots[start] != u32::MAX {
            continue;
        }
        slots[start] = 0;
        queue.clear();
        queue.push(start as u32)?;
        let mut head = 0;
        while head < queue.len() {
            let u = queue[head];
            head += 1;
            for row in [g.out.row(u), if g.symmetric { &[] } else { inn.row(u) }] {
                for chunk in row.chunks(CHECK_EVERY) {
                    work.tick_n(chunk.len(), "betweenness-components")?;
                    for &v in chunk {
                        if slots[v as usize] == u32::MAX {
                            if queue.len() >= n / 2 {
                                return Ok(None);
                            }
                            slots[v as usize] = queue.len() as u32;
                            queue.push(v)?;
                        }
                    }
                }
            }
        }
        width = width.max(queue.len());
    }
    Ok(Some((slots, width)))
}

#[inline]
fn slot(slots: &[u32], u: u32) -> usize {
    if slots.is_empty() {
        u as usize
    } else {
        slots[u as usize] as usize
    }
}

/// The arrays of one single-source search.
struct Search<'a> {
    slots: &'a [u32],
    dist: Buffer<f64>,
    sigma: Buffer<f64>,
    /// Binary exponents for `sigma`, allocated lazily only when counts exceed
    /// `SIGMA_SCALE_LIMIT`. Effective path count is `sigma[v] * 2^sigma_exp[v]`.
    sigma_exp: Option<Buffer<i64>>,
    delta: Buffer<f64>,
    /// nodes in the order they were settled; each settles once
    order: Buffer<u32>,
    done: Buffer<bool>,
    heap: Heap<Reverse<(OrdF64, u32)>>,
}

impl<'a> Search<'a> {
    fn new(n: usize, slots: &'a [u32], ctl: &Control) -> Result<Self> {
        Ok(Search {
            slots,
            dist: Buffer::splat("betweenness-distance", n, f64::INFINITY, ctl)?,
            sigma: Buffer::zeroed("betweenness-paths", n, ctl)?,
            sigma_exp: None,
            delta: Buffer::zeroed("betweenness-dependency", n, ctl)?,
            order: Buffer::new("betweenness-order", n, ctl)?,
            done: Buffer::splat("betweenness-settled", n, false, ctl)?,
            heap: Heap::new(ctl)?,
        })
    }

    fn reset(&mut self, work: &mut Work<'_>) -> Result<()> {
        work.tick_n(self.order.len() + 1, "betweenness-reset")?;
        if let Some(exp) = &mut self.sigma_exp {
            for &v in self.order.iter() {
                let vi = slot(self.slots, v);
                self.dist[vi] = f64::INFINITY;
                self.sigma[vi] = 0.0;
                exp[vi] = 0;
                self.delta[vi] = 0.0;
                self.done[vi] = false;
            }
        } else {
            for &v in self.order.iter() {
                let vi = slot(self.slots, v);
                self.dist[vi] = f64::INFINITY;
                self.sigma[vi] = 0.0;
                self.delta[vi] = 0.0;
                self.done[vi] = false;
            }
        }
        self.order.clear();
        self.heap.clear();
        Ok(())
    }

    #[inline]
    fn add_sigma(&mut self, v: usize, u: usize, ctl: &Control) -> Result<()> {
        if self.sigma_exp.is_none() {
            let sum = self.sigma[v] + self.sigma[u];
            if sum <= SIGMA_SCALE_LIMIT {
                self.sigma[v] = sum;
                return Ok(());
            }
            self.sigma_exp = Some(Buffer::<i64>::zeroed(
                "betweenness-paths-exp",
                self.sigma.len(),
                ctl,
            )?);
        }
        let exp = self.sigma_exp.as_mut().unwrap();
        let (m, e) = add_scaled((self.sigma[v], exp[v]), (self.sigma[u], exp[u]));
        self.sigma[v] = m;
        exp[v] = e;
        Ok(())
    }

    fn bfs(&mut self, g: GraphView<'_>, s: u32, ctl: &Control, work: &mut Work<'_>) -> Result<()> {
        self.reset(work)?;
        self.dist[slot(self.slots, s)] = 0.0;
        self.sigma[slot(self.slots, s)] = 1.0;
        if let Some(exp) = &mut self.sigma_exp {
            exp[slot(self.slots, s)] = 0;
        }
        self.order.push(s)?;
        let mut head = 0;
        while head < self.order.len() {
            let u = self.order[head];
            head += 1;
            let du = self.dist[slot(self.slots, u)];
            let row = g.out.row(u);
            work.tick_n(row.len() + 1, "betweenness-bfs")?;
            for &v in row {
                if self.dist[slot(self.slots, v)].is_infinite() {
                    self.dist[slot(self.slots, v)] = du + 1.0;
                    self.order.push_within(v);
                }
                if self.dist[slot(self.slots, v)] == du + 1.0 {
                    self.add_sigma(slot(self.slots, v), slot(self.slots, u), ctl)?;
                }
            }
        }
        Ok(())
    }

    fn dijkstra(
        &mut self,
        g: GraphView<'_>,
        s: u32,
        ctl: &Control,
        work: &mut Work<'_>,
    ) -> Result<()> {
        self.reset(work)?;
        self.dist[slot(self.slots, s)] = 0.0;
        self.sigma[slot(self.slots, s)] = 1.0;
        if let Some(exp) = &mut self.sigma_exp {
            exp[slot(self.slots, s)] = 0;
        }
        self.heap.push(Reverse((OrdF64(0.0), s)))?;
        // nodes settle in order of distance and are collected in `order` as they do
        while let Some(Reverse((OrdF64(d), u))) = self.heap.pop() {
            // a stale entry, or a node reached by two paths of equal length that already
            // settled
            if d > self.dist[slot(self.slots, u)] || self.done[slot(self.slots, u)] {
                work.tick("betweenness-stale")?;
                continue;
            }
            self.done[slot(self.slots, u)] = true;
            self.order.push_within(u);
            let (row, ws) = (g.out.row(u), g.out.wrow(u).unwrap_or_default());
            work.tick_n(row.len() + 1, "betweenness-dijkstra")?;
            for (i, &v) in row.iter().enumerate() {
                let nd = d + ws[i] as f64;
                let dv = self.dist[slot(self.slots, v)];
                if !nd.is_finite() {
                    return Err(bad("betweenness", "shortest-path distance is not finite"));
                }
                // Brandes needs a strictly increasing shortest-path dependency order.
                // An absorbed edge matters only if it can improve or tie the target.
                if nd <= dv && nd <= d {
                    return Err(bad(
                        "betweenness",
                        "shortest-path distance cannot increase at floating-point precision",
                    ));
                }
                if nd < dv {
                    self.dist[slot(self.slots, v)] = nd;
                    self.sigma[slot(self.slots, v)] = self.sigma[slot(self.slots, u)];
                    if let Some(exp) = &mut self.sigma_exp {
                        exp[slot(self.slots, v)] = exp[slot(self.slots, u)];
                    }
                    self.heap.push(Reverse((OrdF64(nd), v)))?;
                } else if nd == dv {
                    self.add_sigma(slot(self.slots, v), slot(self.slots, u), ctl)?;
                }
            }
        }
        Ok(())
    }

    /// Add the dependencies of source `s` to `acc`, walking the settled nodes backwards.
    fn accumulate(
        &mut self,
        inn: &super::Csr,
        s: u32,
        acc: &mut [f64],
        work: &mut Work<'_>,
    ) -> Result<()> {
        for i in (0..self.order.len()).rev() {
            let w = self.order[i];
            // the predecessors of w: nodes u with an edge u -> w on a shortest path. Walk
            // the in-edges.
            let (row, ws) = (inn.row(w), inn.wrow(w));
            work.tick_n(row.len() + 1, "betweenness-accumulate")?;
            let dw = self.dist[slot(self.slots, w)];
            if let Some(exp) = &self.sigma_exp {
                let (mw, ew) =
                    normalize_scaled(self.sigma[slot(self.slots, w)], exp[slot(self.slots, w)]);
                let weight = 1.0 + self.delta[slot(self.slots, w)];
                for (k, &u) in row.iter().enumerate() {
                    let du = self.dist[slot(self.slots, u)];
                    if du.is_infinite() {
                        continue;
                    }
                    let len = ws.map_or(1.0, |ws| ws[k] as f64);
                    if du + len == dw {
                        let (mu, eu) = normalize_scaled(
                            self.sigma[slot(self.slots, u)],
                            exp[slot(self.slots, u)],
                        );
                        self.delta[slot(self.slots, u)] += scale_pow2((mu / mw) * weight, eu - ew);
                    }
                }
            } else {
                let coeff =
                    (1.0 + self.delta[slot(self.slots, w)]) / self.sigma[slot(self.slots, w)];
                for (k, &u) in row.iter().enumerate() {
                    let du = self.dist[slot(self.slots, u)];
                    if du.is_infinite() {
                        continue;
                    }
                    let len = ws.map_or(1.0, |ws| ws[k] as f64);
                    if du + len == dw {
                        self.delta[slot(self.slots, u)] += self.sigma[slot(self.slots, u)] * coeff;
                    }
                }
            }
            if w != s {
                acc[w as usize] += self.delta[slot(self.slots, w)];
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn scratch_slots_are_reused_across_directed_components() {
        let edges: Vec<_> = (0..400)
            .flat_map(|i| [(3 * i + 2, 3 * i + 1), (3 * i + 1, 3 * i)])
            .collect();
        let g = digraph(1200, &edges);
        let ctl = Control::unlimited();
        let inn = g.inn(&ctl).unwrap();
        assert_eq!(
            component_slots(g.as_view(), &inn, &ctl).unwrap().unwrap().1,
            3
        );
        let scores = run(&g, &Params::default(), &Par::with_threads(3), &ctl).unwrap();
        assert!(
            scores
                .as_chunks::<3>()
                .0
                .iter()
                .all(|&c| c == [0.0, 1.0, 0.0])
        );
    }

    #[test]
    fn path_graph() {
        // 0 - 1 - 2 - 3 - 4: the middle node is on 4 pairs' shortest paths
        let g = ugraph(5, &[(0, 1), (1, 2), (2, 3), (3, 4)]);
        let s = run(
            &g,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert_eq!(s, vec![0.0, 3.0, 4.0, 3.0, 0.0]);
    }

    #[test]
    fn directed_star_counts_pairs_once() {
        let g = digraph(4, &[(0, 1), (1, 2), (1, 3)]);
        let s = run(
            &g,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        // node 1 is between 0 and each of 2 and 3
        assert_eq!(s, vec![0.0, 2.0, 0.0, 0.0]);
    }

    #[test]
    fn matches_counting_shortest_paths() {
        let mut x = 11u64;
        let mut rnd = |m: u32| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u32 % m
        };
        for _ in 0..15 {
            let n = 12u32;
            let e: Vec<(u32, u32)> = (0..24)
                .map(|_| (rnd(n), rnd(n)))
                .filter(|e| e.0 != e.1)
                .collect();
            let mut e = e;
            e.sort_unstable();
            e.dedup();
            let g = digraph(n, &e);
            let got = run(
                &g,
                &Params::default(),
                &Par::single(),
                &Control::unlimited(),
            )
            .unwrap();
            let got4 = run(
                &g,
                &Params::default(),
                &Par::with_threads(3),
                &Control::unlimited(),
            )
            .unwrap();
            // reference: count shortest paths between every pair by BFS layers
            let nn = n as usize;
            let inf = usize::MAX;
            let mut d = vec![vec![inf; nn]; nn];
            let mut c = vec![vec![0f64; nn]; nn];
            for s in 0..nn {
                d[s][s] = 0;
                c[s][s] = 1.0;
                let mut q = std::collections::VecDeque::from([s]);
                while let Some(u) = q.pop_front() {
                    for &(a, b) in &e {
                        if a as usize == u {
                            let v = b as usize;
                            if d[s][v] == inf {
                                d[s][v] = d[s][u] + 1;
                                q.push_back(v);
                            }
                            if d[s][v] == d[s][u] + 1 {
                                c[s][v] += c[s][u];
                            }
                        }
                    }
                }
            }
            for v in 0..nn {
                let mut b = 0.0;
                for s in 0..nn {
                    for t in 0..nn {
                        if s != v
                            && t != v
                            && s != t
                            && d[s][t] != inf
                            && d[s][v] != inf
                            && d[v][t] != inf
                            && d[s][v] + d[v][t] == d[s][t]
                        {
                            b += c[s][v] * c[v][t] / c[s][t];
                        }
                    }
                }
                assert!((got[v] - b).abs() < 1e-9, "node {v}: {} vs {b}", got[v]);
                assert!((got4[v] - b).abs() < 1e-9);
            }
        }
    }

    /// A directed graph with a weight on each edge.
    fn weighted(n: u32, edges: &[(u32, u32, f32)]) -> Graph {
        let raw = super::super::RawEdges {
            nodes: (0..n as u64).collect(),
            src: edges.iter().map(|e| e.0 as u64).collect(),
            dst: edges.iter().map(|e| e.1 as u64).collect(),
            w: Some(edges.iter().map(|e| e.2).collect()),
            symmetric: false,
        };
        Graph::build(
            raw,
            super::super::Aggregate::None,
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap()
    }

    /// Betweenness from the distances and path counts of every pair, found by relaxing
    /// every edge until nothing changes (Bellman and Ford).
    fn reference(n: usize, edges: &[(u32, u32, f32)]) -> Vec<f64> {
        let inf = f64::INFINITY;
        let mut d = vec![vec![inf; n]; n];
        for (s, row) in d.iter_mut().enumerate() {
            row[s] = 0.0;
            loop {
                let mut changed = false;
                for &(a, b, w) in edges {
                    let via = row[a as usize] + w as f64;
                    if via < row[b as usize] {
                        row[b as usize] = via;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        // the shortest paths from s to t, counted over the nodes in order of distance
        let mut c = vec![vec![0f64; n]; n];
        for s in 0..n {
            let mut by_distance: Vec<usize> = (0..n).filter(|&t| d[s][t] < inf).collect();
            by_distance.sort_by(|&x, &y| d[s][x].total_cmp(&d[s][y]));
            c[s][s] = 1.0;
            for &u in &by_distance {
                for &(a, b, w) in edges {
                    if a as usize == u && d[s][u] + w as f64 == d[s][b as usize] {
                        c[s][b as usize] += c[s][u];
                    }
                }
            }
        }
        (0..n)
            .map(|v| {
                let mut b = 0.0;
                for s in 0..n {
                    for t in 0..n {
                        if s != v
                            && t != v
                            && s != t
                            && d[s][t] < inf
                            && d[s][v] + d[v][t] == d[s][t]
                        {
                            b += c[s][v] * c[v][t] / c[s][t];
                        }
                    }
                }
                b
            })
            .collect()
    }

    fn random_weighted(seed: u64, n: u32, m: usize) -> Vec<(u32, u32, f32)> {
        let mut rng = Rng::new(seed);
        let mut e: Vec<(u32, u32, f32)> = Vec::new();
        while e.len() < m {
            let (a, b) = (rng.below(n as usize) as u32, rng.below(n as usize) as u32);
            if a == b || e.iter().any(|x| (x.0, x.1) == (a, b)) {
                continue;
            }
            // small dyadic weights: every path length is exact, and equal lengths
            // are common, so the path counts are tested
            e.push((a, b, [0.5f32, 1.0, 1.5, 2.0, 0.25][rng.below(5)]));
        }
        e
    }

    /// Weighted Brandes against the definition. Weights that are sums of powers of two
    /// make every path length exact in f64, so the equality of two path lengths that
    /// `accumulate` relies on holds exactly on both sides.
    #[test]
    fn weighted_betweenness_matches_a_reference() {
        for seed in 1..=20u64 {
            let n = 10 + (seed % 5) as u32;
            let e = random_weighted(seed, n, 3 * n as usize);
            let g = weighted(n, &e);
            let want = reference(n as usize, &e);
            for par in [Par::single(), Par::with_threads(3)] {
                let got = run(&g, &Params::default(), &par, &Control::unlimited()).unwrap();
                for v in 0..n as usize {
                    assert!(
                        (got[v] - want[v]).abs() < 1e-9,
                        "seed {seed}, node {v}: {} against {}",
                        got[v],
                        want[v]
                    );
                }
            }
        }
    }

    /// A sampled run scales the dependencies of its sources by `n / samples`, so its
    /// average over many seeds approaches the exact score.
    #[test]
    fn sampled_betweenness_estimates_the_exact_score() {
        let n = 12u32;
        let e = random_weighted(7, n, 40);
        let g = weighted(n, &e);
        let exact = run(
            &g,
            &Params::default(),
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        let runs = 600;
        let mut mean = vec![0.0; n as usize];
        for seed in 0..runs {
            let p = Params {
                samples: n as usize - 1,
                seed,
            };
            let s = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
            for (m, x) in mean.iter_mut().zip(&s) {
                *m += x / runs as f64;
            }
        }
        let top = exact.iter().copied().fold(0.0, f64::max);
        assert!(top > 0.0);
        for v in 0..n as usize {
            assert!(
                (mean[v] - exact[v]).abs() <= 0.03 * top,
                "node {v}: mean {} against {}",
                mean[v],
                exact[v]
            );
        }
        // a single sampled run is not the exact score, or the test proves nothing
        let one = run(
            &g,
            &Params {
                samples: n as usize - 1,
                seed: 1,
            },
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert_ne!(one, exact);
    }

    #[test]
    fn sampling_with_all_sources_is_exact() {
        let g = ugraph(5, &[(0, 1), (1, 2), (2, 3), (3, 4)]);
        let p = Params {
            samples: 5,
            seed: 1,
        };
        let s = run(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(s, vec![0.0, 3.0, 4.0, 3.0, 0.0]);
    }

    #[test]
    fn unweighted_diamond_chain_overflowing_f64_stays_finite_and_exact() {
        // Source 0 followed by 1,026 layers of 2 vertices, fully connected between
        // adjacent layers: layer 1,025 has 2^1024 shortest paths from 0, overflowing f64.
        let layers = 1026u32;
        let n = 1 + 2 * layers;
        let mut edges = Vec::with_capacity(2 + 4 * (layers as usize - 1));
        edges.push((0, 1));
        edges.push((0, 2));
        for j in 0..layers - 1 {
            let a0 = 1 + 2 * j;
            let b0 = 1 + 2 * (j + 1);
            edges.push((a0, b0));
            edges.push((a0, b0 + 1));
            edges.push((a0 + 1, b0));
            edges.push((a0 + 1, b0 + 1));
        }
        let g = digraph(n, &edges);
        let s = run(
            &g,
            &Params::default(),
            &Par::with_threads(2),
            &Control::unlimited(),
        )
        .unwrap();
        assert!(s.iter().all(|v| v.is_finite()), "found non-finite score");
        assert_eq!(s[0], 0.0);
        for j in 1..=layers as usize {
            // (2j - 1) sources before layer j, 2(layers - j) targets after, split equally
            // across the 2 vertices in layer j.
            let want = ((2 * j - 1) * (layers as usize - j)) as f64;
            for offset in 0..2 {
                let v = 1 + 2 * (j - 1) + offset;
                assert!(
                    (s[v] - want).abs() <= 1e-6 * want.max(1.0),
                    "layer {j} node {v}: got {} want {want}",
                    s[v]
                );
            }
        }
    }

    #[test]
    fn non_power_of_two_and_weighted_overflow_chains_match_exact() {
        // 700 layers of 3 vertices: 3^699 > 2^1108 > f64::MAX, exercising non-power-of-two
        // mantissa addition and ratio scaling in both BFS and Dijkstra.
        let layers = 700u32;
        let n = 1 + 3 * layers;
        let mut edges = Vec::with_capacity(3 + 9 * (layers as usize - 1));
        let mut wedges = Vec::with_capacity(3 + 9 * (layers as usize - 1));
        for k in 0..3 {
            edges.push((0, 1 + k));
            wedges.push((0, 1 + k, 1.0f32));
        }
        for j in 0..layers - 1 {
            let a0 = 1 + 3 * j;
            let b0 = 1 + 3 * (j + 1);
            let w = if j % 2 == 0 { 0.5f32 } else { 1.0f32 };
            for p in 0..3 {
                for q in 0..3 {
                    edges.push((a0 + p, b0 + q));
                    wedges.push((a0 + p, b0 + q, w));
                }
            }
        }
        let ug = digraph(n, &edges);
        let wg = weighted(n, &wedges);
        for (label, g) in [("unweighted", &ug), ("weighted", &wg)] {
            let s = run(g, &Params::default(), &Par::single(), &Control::unlimited()).unwrap();
            assert!(
                s.iter().all(|v| v.is_finite()),
                "{label}: found non-finite score"
            );
            assert_eq!(s[0], 0.0);
            for j in 1..=layers as usize {
                let want = ((3 * j - 2) * (layers as usize - j)) as f64;
                for offset in 0..3 {
                    let v = 1 + 3 * (j - 1) + offset;
                    assert!(
                        (s[v] - want).abs() <= 1e-6 * want.max(1.0),
                        "{label} layer {j} node {v}: got {} want {want}",
                        s[v]
                    );
                }
            }
        }
    }

    #[test]
    fn scale_pow2_single_rounds_subnormal_boundary() {
        // `val = 1 / (2 - 2^-51)` is strictly above 0.5, so `val * 2^-1074` is strictly
        // above `0.5 * 2^-1074` and rounds to the smallest positive subnormal (`bits == 1`).
        let val = 1.0 / (2.0 - 2.0_f64.powi(-51));
        assert_eq!(scale_pow2(val, -1074).to_bits(), 1);
        // Exact midpoint `0.5 * 2^-1074` rounds to even (`0`).
        assert_eq!(scale_pow2(0.5, -1074).to_bits(), 0);
        // Normal result with negative shift.
        assert_eq!(scale_pow2(1.5, -1022), 1.5 * f64::MIN_POSITIVE);
    }
}
