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
    // Four byte planes per 16-entry LUT preserve the ADC score bits.
    planes: Vec<[u8; 64]>,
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

    /// Estimated peak memory footprint (in bytes) during PQ codebook training and encoding,
    /// including training index buffer, concurrent per-subspace clustering buffers, and
    /// final codebook + codes. Returns `None` on overflow or invalid parameters.
    pub(crate) fn training_peak_bytes(
        nodes: usize,
        dim: usize,
        subspaces: usize,
        bits: u8,
    ) -> Option<u64> {
        let final_table = Self::estimated_bytes(nodes, dim, subspaces, bits)?;
        let m = Self::resolve_subspaces(dim, subspaces);
        let train_n = nodes.min(MAX_TRAIN_SAMPLES);
        let k = (1usize << bits).min(train_n.max(1));
        let max_w = dim.div_ceil(m);
        let centroids = (k as u64)
            .checked_mul(dim as u64)?
            .checked_mul(size_of::<f32>() as u64)?;

        // Phase 1 (k-means training): training node indices + `sub_codebooks` Vec
        // descriptors + accumulated subspace codebooks + active worker clustering scratch.
        // Flattening drops `train_rows` and worker scratch, then briefly holds
        // `sub_codebooks` (descriptors + centroid data) alongside flat `centroids`.
        let sub_desc = (m as u64).checked_mul(size_of::<Vec<f32>>() as u64)?;
        let active = rayon::current_num_threads().min(m).max(1) as u64;
        let train_indices = (train_n as u64).checked_mul(size_of::<u32>() as u64)?;
        let per_sub_pts = (train_n as u64)
            .checked_mul(max_w as u64)?
            .checked_mul(size_of::<f32>() as u64)?;
        let per_sub_work = (train_n as u64)
            .checked_mul((size_of::<f64>() * 2 + size_of::<usize>()) as u64)?
            .checked_add(
                (k as u64)
                    .checked_mul(max_w as u64)?
                    .checked_mul((size_of::<f64>() + size_of::<f32>()) as u64)?,
            )?
            .checked_add((k as u64).checked_mul(size_of::<usize>() as u64)?)?;
        let active_scratch = active.checked_mul(per_sub_pts.checked_add(per_sub_work)?)?;
        let train_phase = train_indices
            .checked_add(sub_desc)?
            .checked_add(centroids)?
            .checked_add(active_scratch)?;
        let flatten_phase = sub_desc.checked_add(centroids)?.checked_add(centroids)?;
        let train_peak = train_phase.max(flatten_phase);

        // Phase 2 (encoding): `centroids` + `codes` + per-worker `dim` f32 normalization buf.
        let encode_scratch = (rayon::current_num_threads().max(1) as u64)
            .checked_mul(dim as u64)?
            .checked_mul(size_of::<f32>() as u64)?;
        let encode_peak = final_table.checked_add(encode_scratch)?;

        Some(train_peak.max(encode_peak))
    }

    /// Bytes required to hold a prepared [`PqQuery`] lookup table (no extra heap scratch).
    pub(crate) fn query_bytes(&self) -> u64 {
        (self.m as u64)
            .saturating_mul(self.k_centroids as u64)
            .saturating_mul(size_of::<f32>() as u64)
            .saturating_mul(if self.fast_scan() { 2 } else { 1 })
    }

    fn fast_scan(&self) -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            self.bits == 4 && self.k_centroids == 16 && std::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    }

    /// Resident / mapped memory bytes counted against the vector budget.
    pub(crate) fn bytes(&self) -> u64 {
        let centroids = (self.centroids.len() as u64).saturating_mul(size_of::<f32>() as u64);
        let codes = self.codes.len() as u64;
        centroids
            .saturating_add(codes)
            .saturating_add(TABLE_OVERHEAD_BYTES)
    }

    pub(crate) fn is_mapped(&self) -> bool {
        self.codes.is_mapped()
    }

    /// Separate heap bytes held outside a mapped `.spkv` file.
    pub(crate) fn heap_bytes(&self) -> u64 {
        if self.is_mapped() { 0 } else { self.bytes() }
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

        // Deterministic evenly strided training sample indices (avoids materializing a
        // duplicate full `train_n * dim` f32 matrix alongside per-subspace buffers).
        let mut train_rows = Vec::with_capacity(train_n);
        for ti in 0..train_n {
            if ti & 255 == 255 && cancel() {
                return PqBuild::Cancelled;
            }
            let node_idx = (ti as u64 * n as u64 / train_n as u64) as usize;
            let r = node_rows[node_idx];
            if metric == Metric::Cosine {
                let nm = seg.norms[r as usize] as f64;
                if nm == 0.0 || !nm.is_finite() {
                    return PqBuild::Ineligible;
                }
            }
            train_rows.push(r);
        }

        // Train each subspace codebook in parallel with deterministic f64 k-means++ + Lloyd.
        let sub_codebooks: Vec<Vec<f32>> = (0..m)
            .into_par_iter()
            .map(|s| {
                let (start, end) = subspace_range(dim, m, s);
                let w = end - start;
                train_subspace_kmeans(
                    seg,
                    &train_rows,
                    metric,
                    start,
                    w,
                    k_centroids,
                    s,
                    &cancelled,
                    &ineligible,
                    cancel,
                )
            })
            .collect();
        drop(train_rows);

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return PqBuild::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return PqBuild::Ineligible;
        }

        let mut centroids = Vec::with_capacity(total_centroids);
        for cb in sub_codebooks {
            if cb.iter().any(|x| !x.is_finite()) {
                return PqBuild::Ineligible;
            }
            centroids.extend_from_slice(&cb);
        }
        debug_assert_eq!(centroids.len(), total_centroids);

        // Encode every node vector into `m` centroid indices in parallel using f64
        // distances (preserving distinct subnormal & extreme finite vectors) with
        // fine-grained cancellation polling.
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
                    if idx & 15 == 0 && cancel() {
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
                    let mut ops = 0usize;
                    for (s, out_code) in out_codes.iter_mut().enumerate() {
                        let (start, end) = subspace_range(dim, m, s);
                        let w = end - start;
                        ops += k_centroids.saturating_mul(w);
                        if ops >= 16_384 {
                            ops = 0;
                            if cancelled.load(Ordering::Relaxed) || cancel() {
                                cancelled.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                        let sub = &src[start..end];
                        let cb_base = start * k_centroids;
                        let cb = &centroids[cb_base..cb_base + k_centroids * w];
                        *out_code = nearest_centroid_f64(sub, cb, k_centroids, w) as u8;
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
    /// `query` with zero extra heap scratch beyond `lut`. Returns `None` if `query`
    /// cannot produce finite, rank-preserving LUT entries (triggering exact `f32`
    /// traversal).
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

        let mut lut = vec![0.0f32; self.m * self.k_centroids];
        let mut worst_sum = 0.0f64;
        for s in 0..self.m {
            let (start, end) = subspace_range(self.dim, self.m, s);
            let w = end - start;
            let q_sub = &query[start..end];
            let cb_base = start * self.k_centroids;
            let lut_sub = &mut lut[s * self.k_centroids..(s + 1) * self.k_centroids];
            let mut sub_max_abs = 0.0f64;
            for (c, slot) in lut_sub.iter_mut().enumerate() {
                let cent = &self.centroids[cb_base + c * w..cb_base + (c + 1) * w];
                let val_f64 = match self.metric {
                    Metric::Euclidean => sub_l2sq_f64(q_sub, cent),
                    Metric::Cosine => -(sub_dot_f64(q_sub, cent) * inv_norm),
                    Metric::Dot => -sub_dot_f64(q_sub, cent),
                };
                if !val_f64.is_finite() {
                    return None;
                }
                let val = val_f64 as f32;
                if !val.is_finite() {
                    return None;
                }
                // Reject severe underflow that collapses distinct non-zero distances to 0.
                if val_f64 != 0.0 && val == 0.0 && self.metric != Metric::Cosine {
                    return None;
                }
                sub_max_abs = sub_max_abs.max(val_f64.abs());
                *slot = val;
            }
            worst_sum += sub_max_abs;
        }
        if !worst_sum.is_finite() || worst_sum > (f32::MAX as f64) * 0.5 {
            return None;
        }
        let mut planes = Vec::new();
        if self.fast_scan() {
            planes.reserve_exact(self.m);
            for sub in lut.as_chunks::<16>().0 {
                let mut plane = [0u8; 64];
                for (i, value) in sub.iter().enumerate() {
                    for (j, byte) in value.to_le_bytes().into_iter().enumerate() {
                        plane[16 * j + i] = byte;
                    }
                }
                planes.push(plane);
            }
        }
        Some(PqQuery { lut, planes })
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

    /// Eight independent frozen graph candidates. HNSW supplies only
    /// newly visited nodes, so gather their codes in traversal order.
    pub(super) fn batch(&self, q: &PqQuery, ids: &[u32]) -> Option<[f32; 8]> {
        if q.planes.is_empty() || ids.len() != 8 || ids.iter().any(|&x| x as usize >= self.nodes) {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        if self.fast_scan() {
            // SAFETY: runtime AVX2 dispatch, with exactly eight valid rows.
            return Some(unsafe { self.lookup8(q, ids) });
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn lookup8(&self, q: &PqQuery, ids: &[u32]) -> [f32; 8] {
        use std::arch::x86_64::*;
        let rows: [&[u8]; 8] = std::array::from_fn(|i| self.row(ids[i]));
        let mut acc = [_mm256_setzero_ps(); 4];
        let mut sum = _mm256_setzero_ps();
        let full = self.m / 4 * 4;
        for (s, plane) in q.planes.iter().enumerate() {
            let codes = u64::from_le_bytes(std::array::from_fn(|i| rows[i][s]));
            let key = _mm256_set1_epi64x(codes as i64);
            // Each shuffle selects one byte per node from each 128-bit
            // lane. Reassemble the floats before summing in scalar ADC order.
            // SAFETY: the two unaligned loads span exactly the 64-byte plane.
            let (lo, hi) = unsafe {
                (
                    _mm256_loadu_si256(plane.as_ptr().cast()),
                    _mm256_loadu_si256(plane.as_ptr().add(32).cast()),
                )
            };
            let a = _mm256_shuffle_epi8(lo, key);
            let b = _mm256_shuffle_epi8(hi, key);
            let pair =
                |x| _mm_unpacklo_epi8(_mm256_castsi256_si128(x), _mm256_extracti128_si256::<1>(x));
            let (a, b) = (pair(a), pair(b));
            let values = _mm256_castsi256_ps(_mm256_set_m128i(
                _mm_unpackhi_epi16(a, b),
                _mm_unpacklo_epi16(a, b),
            ));
            if s < full {
                acc[s % 4] = _mm256_add_ps(acc[s % 4], values);
                if s + 1 == full {
                    sum =
                        _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
                }
            } else {
                sum = _mm256_add_ps(sum, values);
            }
        }
        if self.metric == Metric::Cosine {
            sum = _mm256_add_ps(_mm256_set1_ps(1.0), sum);
        }
        let mut out = [0.0; 8];
        // SAFETY: out has eight f32 slots.
        unsafe { _mm256_storeu_ps(out.as_mut_ptr(), sum) };
        out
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

/// Squared L2 distance in `f64` so subnormal differences never underflow to 0 and
/// extreme finite `f32` separations never overflow to `+inf`.
#[inline]
fn sub_l2sq_f64(a: &[f32], b: &[f32]) -> f64 {
    let mut sum = 0.0f64;
    for (&x, &y) in a.iter().zip(b) {
        let d = (x as f64) - (y as f64);
        sum += d * d;
    }
    sum
}

#[inline]
fn sub_dot_f64(a: &[f32], b: &[f32]) -> f64 {
    let mut sum = 0.0f64;
    for (&x, &y) in a.iter().zip(b) {
        sum += (x as f64) * (y as f64);
    }
    sum
}

#[inline]
fn nearest_centroid_f64(sub: &[f32], centroids: &[f32], k: usize, w: usize) -> usize {
    let mut best_c = 0usize;
    let mut best_d = f64::INFINITY;
    for c in 0..k {
        let d = sub_l2sq_f64(sub, &centroids[c * w..(c + 1) * w]);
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

/// Train one subspace's `k` centroids of width `w` directly from `seg` with deterministic
/// `f64` k-means++ seeding, Lloyd updates (re-seeding empty clusters followed by another
/// assignment pass), and fine-grained cancellation polling.
#[allow(clippy::too_many_arguments)]
fn train_subspace_kmeans(
    seg: &Segment,
    train_rows: &[u32],
    metric: Metric,
    start: usize,
    w: usize,
    k: usize,
    subspace_idx: usize,
    cancelled: &AtomicBool,
    ineligible: &AtomicBool,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Vec<f32> {
    let mut centroids = vec![0.0f32; k * w];
    if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
        return centroids;
    }
    let train_n = train_rows.len();
    // Extract contiguous subspace matrix directly from `seg` (unit-normalized for Cosine).
    let mut pts = Vec::with_capacity(train_n * w);
    for (ti, &r) in train_rows.iter().enumerate() {
        if ti & 255 == 255 && (cancelled.load(Ordering::Relaxed) || cancel()) {
            cancelled.store(true, Ordering::Relaxed);
            return centroids;
        }
        let row = seg.row(r as usize);
        let sub = &row[start..start + w];
        if metric == Metric::Cosine {
            let inv = 1.0 / (seg.norms[r as usize] as f64);
            for &x in sub {
                let v = ((x as f64) * inv) as f32;
                if !v.is_finite() {
                    ineligible.store(true, Ordering::Relaxed);
                    return centroids;
                }
                pts.push(v);
            }
        } else {
            for &x in sub {
                if !x.is_finite() {
                    ineligible.store(true, Ordering::Relaxed);
                    return centroids;
                }
                pts.push(x);
            }
        }
    }
    if k >= train_n {
        centroids[..train_n * w].copy_from_slice(&pts);
        return centroids;
    }

    let mut rng = SEED ^ (subspace_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    // k-means++ initialization using f64 squared distances.
    let first = (splitmix_next(&mut rng) as usize) % train_n;
    centroids[0..w].copy_from_slice(&pts[first * w..(first + 1) * w]);
    let mut min_d = vec![f64::INFINITY; train_n];
    let mut ops = 0usize;
    for c in 1..k {
        let prev = &centroids[(c - 1) * w..c * w];
        let mut total = 0.0f64;
        for (i, d_slot) in min_d.iter_mut().enumerate() {
            ops += w;
            if ops >= 16_384 {
                ops = 0;
                if cancelled.load(Ordering::Relaxed) || cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return centroids;
                }
            }
            let d = sub_l2sq_f64(&pts[i * w..(i + 1) * w], prev);
            if d < *d_slot {
                *d_slot = d;
            }
            if d_slot.is_finite() && *d_slot > 0.0 {
                total += *d_slot;
            }
        }
        let chosen = if total > 0.0 && total.is_finite() {
            let mut target = splitmix_unit_f64(&mut rng) * total;
            let mut pick = (first + c) % train_n;
            for (i, &d) in min_d.iter().enumerate() {
                if !d.is_finite() || d <= 0.0 {
                    continue;
                }
                pick = i;
                target -= d;
                if target <= 0.0 {
                    break;
                }
            }
            pick
        } else {
            (first + c) % train_n
        };
        centroids[c * w..(c + 1) * w].copy_from_slice(&pts[chosen * w..(chosen + 1) * w]);
    }

    // Lloyd iterations with f64 distances, fine-grained cancellation polling, and a
    // guaranteed reassignment pass after any empty-cluster re-seeding.
    let mut assign = vec![usize::MAX; train_n];
    let mut errors = vec![0.0f64; train_n];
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
        let mut ops = 0usize;
        for i in 0..train_n {
            ops += k.saturating_mul(w);
            if ops >= 16_384 {
                ops = 0;
                if cancelled.load(Ordering::Relaxed) || cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return centroids;
                }
            }
            let pt = &pts[i * w..(i + 1) * w];
            let mut best_c = 0usize;
            let mut best_d = f64::INFINITY;
            for c in 0..k {
                let d = sub_l2sq_f64(pt, &centroids[c * w..(c + 1) * w]);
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
        let mut max_shift = 0.0f64;
        let mut reseeded = false;
        for c in 0..k {
            if counts[c] > 0 {
                let inv = 1.0 / counts[c] as f64;
                let cent = &mut centroids[c * w..(c + 1) * w];
                let sum_slice = &sums[c * w..(c + 1) * w];
                let mut shift = 0.0f64;
                for (cv, &sv) in cent.iter_mut().zip(sum_slice) {
                    let next = (sv * inv) as f32;
                    let diff = (next as f64) - (*cv as f64);
                    shift += diff * diff;
                    *cv = next;
                }
                max_shift = max_shift.max(shift);
            } else {
                // Re-seed empty cluster to the point with highest current squared error.
                reseeded = true;
                let mut worst_i = 0usize;
                let mut worst_e = -1.0f64;
                for (i, &e) in errors.iter().enumerate() {
                    if i & 1023 == 1023 && (cancelled.load(Ordering::Relaxed) || cancel()) {
                        cancelled.store(true, Ordering::Relaxed);
                        return centroids;
                    }
                    if e > worst_e {
                        worst_e = e;
                        worst_i = i;
                    }
                }
                errors[worst_i] = 0.0;
                centroids[c * w..(c + 1) * w].copy_from_slice(&pts[worst_i * w..(worst_i + 1) * w]);
            }
        }
        if !reseeded && (changed == 0 || max_shift < 1e-12) {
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
    fn pq4_shuffles_preserve_adc_order_and_tails() {
        for m in [1, 4, 7, 16, 31] {
            let nodes = 19;
            for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
                let table = PqTable::from_mapped(
                    m,
                    nodes,
                    m,
                    16,
                    4,
                    metric,
                    Slice::Owned((0..m * 16).map(|i| i as f32 * 0.003 - 0.5).collect()),
                    Slice::Owned((0..nodes * m).map(|i| (i % 16) as u8).collect()),
                )
                .unwrap();
                let q = table.prepare_query(&vec![0.27; m], 1.0).unwrap();
                let ids = [0, 17, 5, 3, 4, 11, 8, 15];
                if table.fast_scan() {
                    assert_eq!(
                        table.batch(&q, &ids).unwrap().map(f32::to_bits),
                        ids.map(|id| table.dist(id, &q).to_bits())
                    );
                }
                assert!(table.batch(&q, &ids[..7]).is_none());
                assert!(table.batch(&q, &[19; 8]).is_none());
            }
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
            assert_eq!(pq.bytes(), PqTable::estimated_bytes(n, dim, 16, 8).unwrap());

            let k = 10;
            let rerank_k = 64;
            let mut recall_sum = 0.0;
            for q in queries {
                let qn = norm(q);
                let mut exact: Vec<(f32, u32)> = (0..n as u32)
                    .map(|i| {
                        let d =
                            graph_dist(metric, q, qn, seg.row(i as usize), seg.norms[i as usize]);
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

    #[test]
    fn pq_preserves_subnormals_extremes_small_n_duplicates_and_wide_subspace_cancel() {
        // 1) Distinct 1D subnormals must get distinct codes (f64 distances avoid f32 underflow).
        let sub_seg = make_segment(&[vec![1e-42f32], vec![2e-42f32]]);
        let pq_sub = match PqTable::build(&sub_seg, &[0, 1], Metric::Dot, 1, 8, &|| false) {
            PqBuild::Ready(t) => t,
            _ => panic!("expected Ready for subnormals"),
        };
        assert_ne!(
            pq_sub.codes_slice()[0],
            pq_sub.codes_slice()[1],
            "distinct subnormals must map to distinct PQ codes"
        );
        let q_big = [1e38f32];
        let pq_q = pq_sub.prepare_query(&q_big, norm(&q_big)).unwrap();
        let d0 = pq_sub.dist(0, &pq_q);
        let d1 = pq_sub.dist(1, &pq_q);
        assert!(
            d0.is_finite() && d1.is_finite() && d1 < d0,
            "d0={d0}, d1={d1}"
        );

        // 2) Extreme finite vectors (±1e30) stay distinct without +inf collapse.
        let ext_seg = make_segment(&[vec![-1e30f32, 1e30], vec![1e30f32, -1e30]]);
        let pq_ext = match PqTable::build(&ext_seg, &[0, 1], Metric::Dot, 1, 8, &|| false) {
            PqBuild::Ready(t) => t,
            _ => panic!("expected Ready for extreme finite values"),
        };
        assert_ne!(pq_ext.codes_slice()[0], pq_ext.codes_slice()[1]);

        // 3) Small N (N=1) and all-duplicate samples build cleanly.
        let one_seg = make_segment(&[vec![1.0, 2.0, 3.0, 4.0]]);
        assert!(matches!(
            PqTable::build(&one_seg, &[0], Metric::Euclidean, 2, 4, &|| false),
            PqBuild::Ready(_)
        ));
        let dup_seg = make_segment(&vec![vec![3.0, -1.0, 2.0, 0.5]; 64]);
        let dup_nodes: Vec<u32> = (0..64).collect();
        assert!(matches!(
            PqTable::build(&dup_seg, &dup_nodes, Metric::Euclidean, 2, 4, &|| false),
            PqBuild::Ready(_)
        ));

        // 4) Single wide subspace (m=1, dim=256, n=600): first measure total polls across
        // an uncancelled run, then trip cancel mid-way (well past extraction polls, inside
        // k-means++ / Lloyd iterations) and verify prompt cancellation.
        let wide_vecs: Vec<Vec<f32>> = (0..600)
            .map(|i| {
                (0..256)
                    .map(|d| ((i * 19 + d * 7) as f32 * 0.05).sin())
                    .collect()
            })
            .collect();
        let wide_seg = make_segment(&wide_vecs);
        let wide_nodes: Vec<u32> = (0..600).collect();
        let total_polls = std::sync::atomic::AtomicUsize::new(0);
        assert!(matches!(
            PqTable::build(&wide_seg, &wide_nodes, Metric::Euclidean, 1, 8, &|| {
                total_polls.fetch_add(1, Ordering::Relaxed);
                false
            }),
            PqBuild::Ready(_)
        ));
        let full_polls = total_polls.load(Ordering::Relaxed);
        assert!(
            full_polls > 20,
            "expected fine-grained k-means++/Lloyd cancel polls, got {full_polls}"
        );
        let mid_trip = full_polls / 2;
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let res = PqTable::build(&wide_seg, &wide_nodes, Metric::Euclidean, 1, 8, &|| {
            polls.fetch_add(1, Ordering::Relaxed) >= mid_trip
        });
        assert!(matches!(res, PqBuild::Cancelled));
        let seen_polls = polls.load(Ordering::Relaxed);
        assert!(seen_polls >= mid_trip && seen_polls < full_polls);

        // 5) Training peak estimate covers `sub_codebooks` descriptor array plus both
        // centroid copies during flattening (257 nodes, 16,384D, 1,024 subspaces, 8-bit).
        let pool8 = rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .build()
            .unwrap();
        pool8.install(|| {
            let peak_edge = PqTable::training_peak_bytes(257, 16_384, 1_024, 8).unwrap();
            let centroids = 256u64 * 16_384 * size_of::<f32>() as u64;
            let flatten_min = 1_024u64 * size_of::<Vec<f32>>() as u64 + 2 * centroids;
            assert!(
                peak_edge >= flatten_min,
                "PQ training peak ({peak_edge}) must cover flatten descriptors + two centroid copies ({flatten_min})"
            );
        });
    }
}
