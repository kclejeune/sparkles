//! Product Quantization (PQ) with subspace k-means++ codebooks and Lookup Table (LUT)
//! Asymmetric Distance Computation (ADC), followed by exact `f32` rescoring.
//!
//! Each `dim`-dimensional vector is split into `m` contiguous subspaces. For each subspace,
//! k-means trains `k_centroids <= 2^bits` (up to 256) centroids so each subspace vector is
//! encoded as a single `u8` index. At query time, a small `m * k_centroids` `f32` lookup
//! table is built once per search, and every node distance is a 4-way unrolled sum of `m`
//! table lookups with zero multiplications.
//!
//! Traversal uses PQ ADC distances only to select an oversampled candidate pool; every
//! returned candidate is rescored with the exact `f32` [`super::score`] kernel.

use super::Metric;
use super::index::{SEED, Segment};
use super::persist::Slice;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Maximum training vectors sampled per subspace when fitting k-means codebooks.
const MAX_TRAIN_SAMPLES: usize = 16_384;
/// Maximum Lloyd k-means iterations per subspace.
const KMEANS_ITERS: usize = 20;
/// Overhead of `Arc<PqTable>` plus struct size.
const TABLE_OVERHEAD_BYTES: u64 = (2 * size_of::<usize>() + size_of::<PqTable>()) as u64;

/// Outcome of building a [`PqTable`].
pub(crate) enum PqBuild {
    Ready(PqTable),
    /// Empty dataset, zero dimension, invalid parameters, or non-finite values.
    Ineligible,
    /// Build cancellation callback tripped.
    Cancelled,
}

/// Product Quantization table indexed directly by graph node number.
pub(crate) struct PqTable {
    dim: usize,
    nodes: usize,
    /// Number of subspaces `M`.
    m: usize,
    /// Centroids per subspace `K` (`1..=256`).
    k_centroids: usize,
    /// Configured bits per code (`1..=8`).
    bits: u8,
    metric: Metric,
    /// Subspace-major codebooks: subspace `s` with `[start..end]` width `w` occupies
    /// `[start * k_centroids .. end * k_centroids]` (`k_centroids * w` contiguous `f32`s).
    centroids: Slice<f32>,
    /// Node-major `u8` centroid indices (`nodes * m` bytes).
    codes: Slice<u8>,
}

/// Lookup table prepared once per search against a [`PqTable`].
pub(crate) struct PqQuery {
    /// `m * k_centroids` precomputed subspace distances.
    lut: Vec<f32>,
}

/// Choose a well-balanced subspace count for `dim` when `subspaces == 0` (auto).
pub(crate) fn auto_subspaces(dim: usize) -> usize {
    if dim <= 4 {
        return dim.max(1);
    }
    let target = (dim / 4).clamp(1, 64);
    for delta in 0..=target {
        let hi = target + delta;
        if hi <= 64 && hi <= dim && dim.is_multiple_of(hi) {
            return hi;
        }
        if delta > 0 && delta < target {
            let lo = target - delta;
            if lo >= 1 && dim.is_multiple_of(lo) {
                return lo;
            }
        }
    }
    target.min(dim)
}

/// Closed-form `[start, end)` coordinate range of subspace `s` when splitting `dim` into
/// `m` subspaces. Works for any `1 <= m <= dim`.
#[inline]
pub(crate) fn subspace_range(dim: usize, m: usize, s: usize) -> (usize, usize) {
    let base = dim / m;
    let rem = dim % m;
    let start = s * base + s.min(rem);
    let width = base + usize::from(s < rem);
    (start, start + width)
}

impl PqTable {
    /// Resolved subspace count for `dim` and requested `subspaces` (`0` = auto).
    pub(crate) fn resolve_subspaces(dim: usize, subspaces: usize) -> usize {
        if subspaces == 0 {
            auto_subspaces(dim)
        } else {
            subspaces.min(dim).max(1)
        }
    }

    /// Estimated memory footprint for `nodes` vectors of dimension `dim`, or `None` on
    /// overflow.
    pub(crate) fn estimated_bytes(
        nodes: usize,
        dim: usize,
        subspaces: usize,
        bits: u8,
    ) -> Option<u64> {
        if dim == 0 || !(1..=8).contains(&bits) {
            return None;
        }
        let m = Self::resolve_subspaces(dim, subspaces);
        let k = (1usize << bits).min(nodes.max(1));
        let centroids = (k as u64)
            .checked_mul(dim as u64)?
            .checked_mul(size_of::<f32>() as u64)?;
        let codes = (nodes as u64).checked_mul(m as u64)?;
        centroids
            .checked_add(codes)?
            .checked_add(TABLE_OVERHEAD_BYTES)
    }

    /// Bytes required to hold a prepared [`PqQuery`] lookup table.
    pub(crate) fn query_bytes(&self) -> u64 {
        (self.m as u64)
            .saturating_mul(self.k_centroids as u64)
            .saturating_mul(size_of::<f32>() as u64)
    }

    /// Resident / mapped memory bytes counted against the vector budget.
    pub(crate) fn bytes(&self) -> u64 {
        let centroids = (self.centroids.len() as u64).saturating_mul(size_of::<f32>() as u64);
        let codes = self.codes.len() as u64;
        centroids
            .saturating_add(codes)
            .saturating_add(TABLE_OVERHEAD_BYTES)
    }

    pub(crate) fn dim(&self) -> usize {
        self.dim
    }

    pub(crate) fn nodes(&self) -> usize {
        self.nodes
    }

    pub(crate) fn subspaces(&self) -> usize {
        self.m
    }

    pub(crate) fn k_centroids(&self) -> usize {
        self.k_centroids
    }

    pub(crate) fn bits(&self) -> u8 {
        self.bits
    }

    pub(crate) fn centroids_slice(&self) -> &[f32] {
        &self.centroids
    }

    pub(crate) fn codes_slice(&self) -> &[u8] {
        &self.codes
    }

    /// Construct a [`PqTable`] from validated mapped slices read from a `.spkv` v2 file.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_mapped(
        dim: usize,
        nodes: usize,
        m: usize,
        k_centroids: usize,
        bits: u8,
        metric: Metric,
        centroids: Slice<f32>,
        codes: Slice<u8>,
    ) -> Option<PqTable> {
        if dim == 0
            || m == 0
            || m > dim
            || !(1..=8).contains(&bits)
            || k_centroids == 0
            || k_centroids > (1usize << bits)
        {
            return None;
        }
        let expected_centroids = k_centroids.checked_mul(dim)?;
        let expected_codes = nodes.checked_mul(m)?;
        if centroids.len() != expected_centroids || codes.len() != expected_codes {
            return None;
        }
        if centroids.iter().any(|x| !x.is_finite()) {
            return None;
        }
        if codes.iter().any(|&c| (c as usize) >= k_centroids) {
            return None;
        }
        Some(PqTable {
            dim,
            nodes,
            m,
            k_centroids,
            bits,
            metric,
            centroids,
            codes,
        })
    }

    /// Train subspace k-means codebooks and encode `node_rows` of `seg` deterministically
    /// in parallel.
    pub(crate) fn build(
        seg: &Segment,
        node_rows: &[u32],
        metric: Metric,
        subspaces: usize,
        bits: u8,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> PqBuild {
        if cancel() {
            return PqBuild::Cancelled;
        }
        let dim = seg.dim;
        let n = node_rows.len();
        if dim == 0 || n == 0 || !(1..=8).contains(&bits) || subspaces > dim {
            return PqBuild::Ineligible;
        }
        let m = Self::resolve_subspaces(dim, subspaces);
        let train_n = n.min(MAX_TRAIN_SAMPLES);
        let k_centroids = (1usize << bits).min(train_n).max(1);
        let Some(total_centroids) = k_centroids.checked_mul(dim) else {
            return PqBuild::Ineligible;
        };
        let Some(total_codes) = n.checked_mul(m) else {
            return PqBuild::Ineligible;
        };

        let cancelled = AtomicBool::new(false);
        let ineligible = AtomicBool::new(false);

        // Build deterministic evenly strided training sample (unit-normalized for Cosine).
        let mut train = vec![0.0f32; train_n * dim];
        train
            .par_chunks_mut(dim)
            .enumerate()
            .for_each(|(ti, out)| {
                if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
                    return;
                }
                if ti & 63 == 0 && cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return;
                }
                let node_idx = (ti as u64 * n as u64 / train_n as u64) as usize;
                let r = node_rows[node_idx] as usize;
                let row = seg.row(r);
                let inv_norm = if metric == Metric::Cosine {
                    let nm = seg.norms[r] as f64;
                    if nm == 0.0 || !nm.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return;
                    }
                    1.0 / nm
                } else {
                    1.0
                };
                for (dst, &x) in out.iter_mut().zip(row) {
                    let v = ((x as f64) * inv_norm) as f32;
                    if !v.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return;
                    }
                    *dst = v;
                }
            });

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return PqBuild::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return PqBuild::Ineligible;
        }

        // Train each subspace codebook in parallel with deterministic k-means++ + Lloyd.
        let sub_codebooks: Vec<Vec<f32>> = (0..m)
            .into_par_iter()
            .map(|s| {
                let (start, end) = subspace_range(dim, m, s);
                let w = end - start;
                train_subspace_kmeans(
                    &train,
                    train_n,
                    dim,
                    start,
                    w,
                    k_centroids,
                    s,
                    &cancelled,
                    cancel,
                )
            })
            .collect();
        drop(train);

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return PqBuild::Cancelled;
        }

        let mut centroids = Vec::with_capacity(total_centroids);
        for cb in sub_codebooks {
            if cb.iter().any(|x| !x.is_finite()) {
                return PqBuild::Ineligible;
            }
            centroids.extend_from_slice(&cb);
        }
        debug_assert_eq!(centroids.len(), total_centroids);

        // Encode every node vector into `m` centroid indices in parallel.
        let mut codes = vec![0u8; total_codes];
        codes
            .par_chunks_mut(m)
            .zip(node_rows.par_iter())
            .enumerate()
            .for_each_init(
                || vec![0.0f32; dim],
                |buf, (idx, (out_codes, &r))| {
                    if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
                        return;
                    }
                    if idx & 63 == 0 && cancel() {
                        cancelled.store(true, Ordering::Relaxed);
                        return;
                    }
                    let row = seg.row(r as usize);
                    let src: &[f32] = if metric == Metric::Cosine {
                        let nm = seg.norms[r as usize] as f64;
                        if nm == 0.0 || !nm.is_finite() {
                            ineligible.store(true, Ordering::Relaxed);
                            return;
                        }
                        let inv = 1.0 / nm;
                        for (b, &x) in buf.iter_mut().zip(row) {
                            let v = ((x as f64) * inv) as f32;
                            if !v.is_finite() {
                                ineligible.store(true, Ordering::Relaxed);
                                return;
                            }
                            *b = v;
                        }
                        buf.as_slice()
                    } else {
                        if row.iter().any(|x| !x.is_finite()) {
                            ineligible.store(true, Ordering::Relaxed);
                            return;
                        }
                        row
                    };
                    for (s, out_code) in out_codes.iter_mut().enumerate() {
                        let (start, end) = subspace_range(dim, m, s);
                        let w = end - start;
                        let sub = &src[start..end];
                        let cb_base = start * k_centroids;
                        let cb = &centroids[cb_base..cb_base + k_centroids * w];
                        *out_code = nearest_centroid(sub, cb, k_centroids, w) as u8;
                    }
                },
            );

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return PqBuild::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return PqBuild::Ineligible;
        }

        PqBuild::Ready(PqTable {
            dim,
            nodes: n,
            m,
            k_centroids,
            bits,
            metric,
            centroids: Slice::Owned(centroids),
            codes: Slice::Owned(codes),
        })
    }

    /// Precompute the `m * k_centroids` Asymmetric Distance Computation lookup table for
    /// `query`. Returns `None` if `query` cannot produce finite LUT entries.
    pub(crate) fn prepare_query(&self, query: &[f32], qnorm: f32) -> Option<PqQuery> {
        if query.len() != self.dim || query.iter().any(|x| !x.is_finite()) {
            return None;
        }
        let inv_norm = if self.metric == Metric::Cosine {
            let nm = qnorm as f64;
            if nm == 0.0 || !nm.is_finite() {
                return None;
            }
            1.0 / nm
        } else {
            1.0
        };
        let mut q_buf = Vec::new();
        let q_vec: &[f32] = if self.metric == Metric::Cosine {
            q_buf.reserve(self.dim);
            for &x in query {
                let v = ((x as f64) * inv_norm) as f32;
                if !v.is_finite() {
                    return None;
                }
                q_buf.push(v);
            }
            &q_buf
        } else {
            query
        };

        let mut lut = vec![0.0f32; self.m * self.k_centroids];
        for s in 0..self.m {
            let (start, end) = subspace_range(self.dim, self.m, s);
            let w = end - start;
            let q_sub = &q_vec[start..end];
            let cb_base = start * self.k_centroids;
            let lut_sub = &mut lut[s * self.k_centroids..(s + 1) * self.k_centroids];
            for (c, slot) in lut_sub.iter_mut().enumerate() {
                let cent = &self.centroids[cb_base + c * w..cb_base + (c + 1) * w];
                let val = match self.metric {
                    Metric::Euclidean => sub_l2sq(q_sub, cent),
                    Metric::Cosine | Metric::Dot => -sub_dot(q_sub, cent),
                };
                if !val.is_finite() {
                    return None;
                }
                *slot = val;
            }
        }
        Some(PqQuery { lut })
    }

    #[inline]
    fn row(&self, x: u32) -> &[u8] {
        let start = x as usize * self.m;
        &self.codes[start..start + self.m]
    }

    /// Approximate Asymmetric Distance from node `x` to `q` (same scale as
    /// [`super::graph_dist`]: lower is nearer).
    #[inline]
    pub(crate) fn dist(&self, x: u32, q: &PqQuery) -> f32 {
        let row = self.row(x);
        let lut = &q.lut;
        let k = self.k_centroids;
        let m = self.m;
        let mut acc0 = 0.0f32;
        let mut acc1 = 0.0f32;
        let mut acc2 = 0.0f32;
        let mut acc3 = 0.0f32;
        let mut s = 0usize;
        let mut base = 0usize;
        while s + 4 <= m {
            acc0 += lut[base + row[s] as usize];
            acc1 += lut[base + k + row[s + 1] as usize];
            acc2 += lut[base + 2 * k + row[s + 2] as usize];
            acc3 += lut[base + 3 * k + row[s + 3] as usize];
            s += 4;
            base += 4 * k;
        }
        let mut sum = (acc0 + acc1) + (acc2 + acc3);
        while s < m {
            sum += lut[base + row[s] as usize];
            s += 1;
            base += k;
        }
        let d = match self.metric {
            Metric::Cosine => 1.0 + sum,
            Metric::Dot | Metric::Euclidean => sum,
        };
        if d.is_nan() { f32::INFINITY } else { d }
    }

    /// Prefetch node `x`'s `m` PQ code bytes into L1 cache.
    #[inline]
    pub(crate) fn prefetch(&self, x: u32) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            if (x as usize) < self.nodes {
                let row = self.row(x);
                let p = row.as_ptr().cast::<i8>();
                let mut o = 0;
                while o < row.len() {
                    // SAFETY: prefetch is a non-faulting hint inside `row`.
                    unsafe { _mm_prefetch::<_MM_HINT_T0>(p.add(o)) };
                    o += 64;
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = x;
    }

    /// Flat ADC top-`rerank_k` candidate selection (useful for direct recall evaluation).
    #[cfg(test)]
    pub(crate) fn flat_candidates(&self, q: &PqQuery, rerank_k: usize) -> Vec<(f32, u32)> {
        let mut cands: Vec<(f32, u32)> = (0..self.nodes as u32)
            .map(|x| (self.dist(x, q), x))
            .collect();
        let cmp = |a: &(f32, u32), b: &(f32, u32)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
        if rerank_k < cands.len() {
            cands.select_nth_unstable_by(rerank_k, cmp);
            cands.truncate(rerank_k);
        }
        cands.sort_unstable_by(cmp);
        cands
    }
}

#[inline]
fn sub_l2sq(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (&x, &y) in a.iter().zip(b) {
        let d = x - y;
        sum += d * d;
    }
    sum
}

#[inline]
fn sub_dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (&x, &y) in a.iter().zip(b) {
        sum += x * y;
    }
    sum
}

#[inline]
fn nearest_centroid(sub: &[f32], centroids: &[f32], k: usize, w: usize) -> usize {
    let mut best_c = 0usize;
    let mut best_d = f32::INFINITY;
    for c in 0..k {
        let d = sub_l2sq(sub, &centroids[c * w..(c + 1) * w]);
        if d < best_d {
            best_d = d;
            best_c = c;
        }
    }
    best_c
}

fn splitmix_next(z: &mut u64) -> u64 {
    *z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *z;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn splitmix_unit_f64(z: &mut u64) -> f64 {
    ((splitmix_next(z) >> 11) as f64) / ((1u64 << 53) as f64)
}

/// Train one subspace's `k` centroids of width `w` with deterministic k-means++ seeding
/// and Lloyd updates (empty clusters re-seeded to the highest-error sample).
#[allow(clippy::too_many_arguments)]
fn train_subspace_kmeans(
    train: &[f32],
    train_n: usize,
    dim: usize,
    start: usize,
    w: usize,
    k: usize,
    subspace_idx: usize,
    cancelled: &AtomicBool,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Vec<f32> {
    let mut centroids = vec![0.0f32; k * w];
    if cancelled.load(Ordering::Relaxed) {
        return centroids;
    }
    // Extract contiguous subspace matrix for cache-friendly inner loops.
    let mut pts = Vec::with_capacity(train_n * w);
    for i in 0..train_n {
        pts.extend_from_slice(&train[i * dim + start..i * dim + start + w]);
    }
    if k >= train_n {
        centroids[..train_n * w].copy_from_slice(&pts);
        return centroids;
    }

    let mut rng = SEED ^ (subspace_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // k-means++ initialization
    let first = (splitmix_next(&mut rng) as usize) % train_n;
    centroids[0..w].copy_from_slice(&pts[first * w..(first + 1) * w]);
    let mut min_d = vec![f64::INFINITY; train_n];
    for c in 1..k {
        if c & 15 == 0 && (cancelled.load(Ordering::Relaxed) || cancel()) {
            cancelled.store(true, Ordering::Relaxed);
            return centroids;
        }
        let prev = &centroids[(c - 1) * w..c * w];
        let mut total = 0.0f64;
        for (i, d_slot) in min_d.iter_mut().enumerate() {
            let d = sub_l2sq(&pts[i * w..(i + 1) * w], prev) as f64;
            if d < *d_slot {
                *d_slot = d;
            }
            if d_slot.is_finite() {
                total += *d_slot;
            }
        }
        let chosen = if total > 0.0 && total.is_finite() {
            let mut target = splitmix_unit_f64(&mut rng) * total;
            let mut pick = train_n - 1;
            for (i, &d) in min_d.iter().enumerate() {
                target -= d;
                if target <= 0.0 {
                    pick = i;
                    break;
                }
            }
            pick
        } else {
            (first + c) % train_n
        };
        centroids[c * w..(c + 1) * w].copy_from_slice(&pts[chosen * w..(chosen + 1) * w]);
    }

    // Lloyd iterations
    let mut assign = vec![usize::MAX; train_n];
    let mut errors = vec![0.0f32; train_n];
    let mut sums = vec![0.0f64; k * w];
    let mut counts = vec![0usize; k];

    for _iter in 0..KMEANS_ITERS {
        if cancelled.load(Ordering::Relaxed) || cancel() {
            cancelled.store(true, Ordering::Relaxed);
            return centroids;
        }
        sums.fill(0.0);
        counts.fill(0);
        let mut changed = 0usize;
        for i in 0..train_n {
            let pt = &pts[i * w..(i + 1) * w];
            let mut best_c = 0usize;
            let mut best_d = f32::INFINITY;
            for c in 0..k {
                let d = sub_l2sq(pt, &centroids[c * w..(c + 1) * w]);
                if d < best_d {
                    best_d = d;
                    best_c = c;
                }
            }
            if assign[i] != best_c {
                assign[i] = best_c;
                changed += 1;
            }
            errors[i] = best_d;
            counts[best_c] += 1;
            let sum_slice = &mut sums[best_c * w..(best_c + 1) * w];
            for (s_val, &x) in sum_slice.iter_mut().zip(pt) {
                *s_val += x as f64;
            }
        }
        let mut max_shift = 0.0f32;
        for c in 0..k {
            if counts[c] > 0 {
                let inv = 1.0 / counts[c] as f64;
                let cent = &mut centroids[c * w..(c + 1) * w];
                let sum_slice = &sums[c * w..(c + 1) * w];
                let mut shift = 0.0f32;
                for (cv, &sv) in cent.iter_mut().zip(sum_slice) {
                    let next = (sv * inv) as f32;
                    let diff = next - *cv;
                    shift += diff * diff;
                    *cv = next;
                }
                max_shift = max_shift.max(shift);
            } else {
                // Re-seed empty cluster to the point with highest current squared error.
                let mut worst_i = 0usize;
                let mut worst_e = -1.0f32;
                for (i, &e) in errors.iter().enumerate() {
                    if e > worst_e {
                        worst_e = e;
                        worst_i = i;
                    }
                }
                errors[worst_i] = 0.0;
                centroids[c * w..(c + 1) * w]
                    .copy_from_slice(&pts[worst_i * w..(worst_i + 1) * w]);
                max_shift = f32::INFINITY;
            }
        }
        if changed == 0 || max_shift < 1e-6 {
            break;
        }
    }
    centroids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::{graph_dist, norm, score};

    fn splitmix_f32(z: &mut u64) -> f32 {
        *z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = *z;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (((x ^ (x >> 31)) >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn make_segment(vecs: &[Vec<f32>]) -> Segment {
        let dim = vecs[0].len();
        let mut ids = Vec::with_capacity(vecs.len());
        let mut norms = Vec::with_capacity(vecs.len());
        let mut data = Vec::with_capacity(vecs.len() * dim);
        for (i, v) in vecs.iter().enumerate() {
            ids.push([i as u64 + 1, i as u64 + 100, 0]);
            norms.push(norm(v));
            data.extend_from_slice(v);
        }
        Segment {
            dim,
            ids: Slice::Owned(ids),
            norms: Slice::Owned(norms),
            data: Slice::Owned(data),
            graphs: vec![0],
        }
    }

    #[test]
    fn subspace_partitioning_covers_arbitrary_dimensions() {
        for (dim, req) in [(16, 0), (32, 8), (37, 9), (100, 0), (384, 0), (768, 32)] {
            let m = PqTable::resolve_subspaces(dim, req);
            assert!((1..=dim).contains(&m));
            let mut cursor = 0;
            for s in 0..m {
                let (a, b) = subspace_range(dim, m, s);
                assert_eq!(a, cursor);
                assert!(b > a);
                cursor = b;
            }
            assert_eq!(cursor, dim);
        }
    }

    #[test]
    fn pq_adc_recall_and_distance_accuracy_for_all_metrics() {
        let dim = 64;
        let n = 1_500;
        let n_queries = 30;
        let clusters = 20;
        let mut z = 2_026_002u64;
        let centres: Vec<Vec<f32>> = (0..clusters)
            .map(|_| (0..dim).map(|_| splitmix_f32(&mut z) * 2.0 - 1.0).collect())
            .collect();
        let mut vecs = Vec::with_capacity(n + n_queries);
        for _ in 0..(n + n_queries) {
            let c = (splitmix_f32(&mut z) * clusters as f32) as usize % clusters;
            let v: Vec<f32> = centres[c]
                .iter()
                .map(|x| x + (splitmix_f32(&mut z) - 0.5) * 0.45)
                .collect();
            vecs.push(v);
        }
        let (data, queries) = vecs.split_at(n);
        let seg = make_segment(data);
        let nodes: Vec<u32> = (0..n as u32).collect();

        for metric in [Metric::Cosine, Metric::Euclidean, Metric::Dot] {
            let pq = match PqTable::build(&seg, &nodes, metric, 16, 8, &|| false) {
                PqBuild::Ready(t) => t,
                _ => panic!("expected PqBuild::Ready for {metric:?}"),
            };
            assert_eq!(pq.subspaces(), 16);
            assert_eq!(pq.k_centroids(), 256);
            assert_eq!(
                pq.bytes(),
                PqTable::estimated_bytes(n, dim, 16, 8).unwrap()
            );

            let k = 10;
            let rerank_k = 64;
            let mut recall_sum = 0.0;
            for q in queries {
                let qn = norm(q);
                let mut exact: Vec<(f32, u32)> = (0..n as u32)
                    .map(|i| {
                        let d = graph_dist(metric, q, qn, seg.row(i as usize), seg.norms[i as usize]);
                        (d, i)
                    })
                    .collect();
                exact.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                exact.truncate(k);

                let pq_q = pq.prepare_query(q, qn).unwrap();
                let cands = pq.flat_candidates(&pq_q, rerank_k);
                let mut rescored: Vec<(f32, u32)> = cands
                    .iter()
                    .map(|&(_, idx)| {
                        let s = score(
                            metric,
                            q,
                            qn,
                            seg.row(idx as usize),
                            seg.norms[idx as usize],
                        )
                        .unwrap();
                        (if metric.higher_is_better() { -s } else { s }, idx)
                    })
                    .collect();
                rescored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                rescored.truncate(k);

                let hits = rescored
                    .iter()
                    .filter(|g| exact.iter().any(|e| e.1 == g.1))
                    .count();
                recall_sum += hits as f64 / k as f64;
            }
            let recall = recall_sum / n_queries as f64;
            eprintln!(
                "[pq 1.5k x {dim}D m=16 b=8 metric={metric:?} rerank_k={rerank_k}] recall@10={recall:.4}"
            );
            assert!(
                recall >= 0.92,
                "PQ recall@10 too low for {metric:?}: {recall:.4}"
            );
        }
    }

    #[test]
    fn pq_cancellation_and_mapped_validation() {
        let vecs: Vec<Vec<f32>> = (0..300)
            .map(|i| (0..32).map(|d| ((i * 7 + d) as f32 * 0.1).sin()).collect())
            .collect();
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..300).collect();
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let res = PqTable::build(&seg, &nodes, Metric::Euclidean, 8, 6, &|| {
            polls.fetch_add(1, Ordering::Relaxed) >= 2
        });
        assert!(matches!(res, PqBuild::Cancelled));

        // Out-of-range centroid code is rejected on mapped load.
        assert!(
            PqTable::from_mapped(
                8,
                1,
                2,
                4,
                2,
                Metric::Euclidean,
                Slice::Owned(vec![0.0; 4 * 8]),
                Slice::Owned(vec![0, 4]), // code 4 >= k_centroids (4)
            )
            .is_none()
        );
    }
}
