//! Per-vector 8-bit scalar quantization (SQ8) for fast SIMD HNSW traversal.
//!
//! Each graph node's vector is quantized into 1 byte per dimension (`u8`, 0..=255) plus
//! `[min, scale]` (`[f32; 2]`), stored in node order for cache-friendly random graph hops
//! without indirection through `node_rows`. For [`Metric::Cosine`], vectors are normalized
//! to unit length before quantization.
//!
//! Traversal uses SQ8 distances only to choose HNSW candidates; every returned candidate
//! is reranked with the exact `f32` [`super::score`] kernel, so final scores and ordering
//! never come from quantized values. The table lives in memory alongside the graph and is
//! counted in [`super::hnsw::Graph::bytes`], keeping the on-disk `.spkv` format unchanged.

use super::Metric;
use super::index::Segment;

/// Minimum vector dimension for building an SQ8 table. Shorter vectors already fit in one
/// cache line in `f32`, where quantization overhead does not pay off.
pub(crate) const MIN_DIM: usize = 16;

/// Resident SQ8 quantized copy of a graph's base nodes, indexed directly by node number.
pub(crate) struct Sq8Table {
    dim: usize,
    metric: Metric,
    /// `nodes * dim` quantized codes in `[0, 255]`, packed in node order.
    codes: Vec<u8>,
    /// `[min, scale, sum]` per node, where `x_hat[i] = min + scale * codes[i]` and
    /// `sum = Σ x_i` (unit-normalized for [`Metric::Cosine`]).
    params: Vec<[f32; 3]>,
}

/// Query prepared once per HNSW search against an [`Sq8Table`].
pub(crate) enum Sq8Query<'a> {
    /// Cosine or Dot: query is mean-centered (`y = y_mean + y'`), and `y'` is quantized to
    /// signed `i16` in `[-levels, levels]` so `u8 * i16` accumulates in `i32` without
    /// saturation or overflow up to `MAX_DIM`, while staying accurate on shifted vectors.
    IntDot {
        q_i16: Vec<i16>,
        y_mean: f32,
        /// `q_scale * Σ q_i16[i]`, correcting any rounding residual of `Σ y'_i = 0`.
        min_coeff: f32,
        q_scale: f32,
    },
    /// Euclidean: raw `f32` query compared directly against dequantized `f32` lanes to
    /// avoid catastrophic cancellation on vectors far from the origin.
    Euclidean { raw: &'a [f32] },
}

impl Sq8Table {
    /// Bytes an SQ8 table for `nodes` vectors of dimension `dim` occupies, or `None` on
    /// overflow.
    pub(crate) fn estimated_bytes(nodes: usize, dim: usize) -> Option<u64> {
        let codes = (nodes as u64).checked_mul(dim as u64)?;
        let params = (nodes as u64).checked_mul(size_of::<[f32; 3]>() as u64)?;
        codes.checked_add(params)
    }

    /// Bytes required to hold a prepared [`Sq8Query`] for `dim` and `metric`.
    pub(crate) fn query_bytes(dim: usize, metric: Metric) -> u64 {
        match metric {
            Metric::Cosine | Metric::Dot => (dim as u64).saturating_mul(size_of::<i16>() as u64),
            Metric::Euclidean => 0,
        }
    }

    /// Heap bytes held by this table.
    pub(crate) fn bytes(&self) -> u64 {
        (self.codes.len() as u64)
            .saturating_add((self.params.len() as u64).saturating_mul(size_of::<[f32; 3]>() as u64))
    }

    /// Quantize the base nodes `node_rows` of `seg` deterministically in parallel.
    /// Returns `None` when `seg.dim < MIN_DIM`, `node_rows` is empty, or any vector has a
    /// non-finite value span.
    pub(crate) fn build(seg: &Segment, node_rows: &[u32], metric: Metric) -> Option<Sq8Table> {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dim = seg.dim;
        let n = node_rows.len();
        if dim < MIN_DIM || n == 0 {
            return None;
        }
        let total = n.checked_mul(dim)?;
        let mut codes = vec![0u8; total];
        let mut params = vec![[0f32; 3]; n];
        let bad = AtomicBool::new(false);

        codes
            .par_chunks_mut(dim)
            .zip(params.par_iter_mut())
            .zip(node_rows.par_iter())
            .for_each(|((out_codes, out_param), &r)| {
                if bad.load(Ordering::Relaxed) {
                    return;
                }
                let row = seg.row(r as usize);
                let inv_norm = if metric == Metric::Cosine {
                    let norm = seg.norms[r as usize];
                    if norm == 0.0 || !norm.is_finite() {
                        bad.store(true, Ordering::Relaxed);
                        return;
                    }
                    1.0 / norm
                } else {
                    1.0
                };
                let mut min = f32::INFINITY;
                let mut max = f32::NEG_INFINITY;
                let mut sum = 0.0f32;
                for &x in row {
                    let v = x * inv_norm;
                    if !v.is_finite() {
                        bad.store(true, Ordering::Relaxed);
                        return;
                    }
                    sum += v;
                    if v < min {
                        min = v;
                    }
                    if v > max {
                        max = v;
                    }
                }
                let span = max - min;
                if !span.is_finite() || !sum.is_finite() {
                    bad.store(true, Ordering::Relaxed);
                    return;
                }
                if span <= 0.0 {
                    *out_param = [min, 0.0, sum];
                    out_codes.fill(0);
                    return;
                }
                let scale = span / 255.0;
                let inv_span = 255.0 / span;
                *out_param = [min, scale, sum];
                for (c, &x) in out_codes.iter_mut().zip(row) {
                    let v = x * inv_norm;
                    *c = ((v - min) * inv_span).round().clamp(0.0, 255.0) as u8;
                }
            });

        if bad.load(Ordering::Relaxed) {
            return None;
        }
        Some(Sq8Table {
            dim,
            metric,
            codes,
            params,
        })
    }

    /// Prepare a query for fast SQ8 distance evaluation.
    pub(crate) fn prepare_query<'a>(&self, query: &'a [f32], qnorm: f32) -> Sq8Query<'a> {
        debug_assert_eq!(query.len(), self.dim);
        match self.metric {
            Metric::Euclidean => Sq8Query::Euclidean { raw: query },
            Metric::Cosine | Metric::Dot => {
                let inv_norm = if self.metric == Metric::Cosine && qnorm > 0.0 {
                    1.0 / qnorm
                } else {
                    1.0
                };
                let mut sum_y = 0.0f32;
                for &x in query {
                    sum_y += x * inv_norm;
                }
                let y_mean = sum_y / self.dim as f32;
                let mut absmax = 0.0f32;
                for &x in query {
                    let a = (x * inv_norm - y_mean).abs();
                    if a > absmax {
                        absmax = a;
                    }
                }
                // Guarantee `dim * 255 * levels < i32::MAX` for every valid dimension:
                // - dim <= 4096: 4096 * 255 * 1023 = 1.068e9 < 2.147e9
                // - dim <= 16384: 16384 * 255 * 255 = 1.065e9 < 2.147e9
                let levels = if self.dim <= 4096 {
                    1023.0f32
                } else {
                    255.0f32
                };
                let (q_scale, q_inv) = if absmax > 0.0 && absmax.is_finite() {
                    (absmax / levels, levels / absmax)
                } else {
                    (0.0, 0.0)
                };
                let mut q_i16 = Vec::with_capacity(self.dim);
                let mut sum_qi = 0i32;
                for &x in query {
                    let v = x * inv_norm - y_mean;
                    let q = (v * q_inv).round().clamp(-levels, levels) as i16;
                    sum_qi += q as i32;
                    q_i16.push(q);
                }
                Sq8Query::IntDot {
                    q_i16,
                    y_mean,
                    min_coeff: q_scale * sum_qi as f32,
                    q_scale,
                }
            }
        }
    }

    #[inline]
    fn row(&self, x: u32) -> &[u8] {
        let start = x as usize * self.dim;
        &self.codes[start..start + self.dim]
    }

    /// Approximate graph distance from node `x` to `q` (same scale as [`super::graph_dist`]:
    /// lower is nearer).
    #[inline]
    pub(crate) fn dist(&self, x: u32, q: &Sq8Query<'_>) -> f32 {
        let [min, scale, sum_x] = self.params[x as usize];
        let codes = self.row(x);
        let d = match (self.metric, q) {
            (
                Metric::Cosine,
                Sq8Query::IntDot {
                    q_i16,
                    y_mean,
                    min_coeff,
                    q_scale,
                },
            ) => {
                let dot_i = dot_u8_i16(codes, q_i16) as f32;
                let approx_dot = sum_x * *y_mean + min * *min_coeff + (scale * *q_scale) * dot_i;
                1.0 - approx_dot
            }
            (
                Metric::Dot,
                Sq8Query::IntDot {
                    q_i16,
                    y_mean,
                    min_coeff,
                    q_scale,
                },
            ) => {
                let dot_i = dot_u8_i16(codes, q_i16) as f32;
                let approx_dot = sum_x * *y_mean + min * *min_coeff + (scale * *q_scale) * dot_i;
                -approx_dot
            }
            (Metric::Euclidean, Sq8Query::Euclidean { raw }) => l2sq_u8_f32(codes, min, scale, raw),
            _ => unreachable!("Sq8Query metric must match Sq8Table metric"),
        };
        if d.is_nan() { f32::INFINITY } else { d }
    }

    /// Prefetch node `x`'s quantized codes and parameters into L1 cache.
    #[inline]
    pub(crate) fn prefetch(&self, x: u32) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            let idx = x as usize;
            if idx < self.params.len() {
                let p_param = self.params[idx].as_ptr().cast::<i8>();
                // SAFETY: prefetch is a non-faulting hint; address is inside `self.params`.
                unsafe { _mm_prefetch::<_MM_HINT_T0>(p_param) };
                let row = self.row(x);
                let p = row.as_ptr().cast::<i8>();
                let mut o = 0;
                while o < row.len() {
                    // SAFETY: prefetch is a non-faulting hint; address is inside `row`.
                    unsafe { _mm_prefetch::<_MM_HINT_T0>(p.add(o)) };
                    o += 64;
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = x;
    }
}

/// Exact integer dot product `Σ (codes[i] as i32) * (q[i] as i32)`.
#[inline]
pub(crate) fn dot_u8_i16(codes: &[u8], q: &[i16]) -> i32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was verified at run time.
        return unsafe { x86::dot_u8_i16(codes, q) };
    }
    dot_u8_i16_portable(codes, q)
}

#[inline]
fn dot_u8_i16_portable(codes: &[u8], q: &[i16]) -> i32 {
    let n = codes.len().min(q.len());
    let (codes, q) = (&codes[..n], &q[..n]);
    let mut acc = [0i32; 16];
    let (cc, rc) = codes.as_chunks::<16>();
    let (cq, rq) = q.as_chunks::<16>();
    for (xc, xq) in cc.iter().zip(cq) {
        for l in 0..16 {
            acc[l] += (xc[l] as i32) * (xq[l] as i32);
        }
    }
    let mut sum: i32 = acc.iter().sum();
    for (&c, &y) in rc.iter().zip(rq) {
        sum += (c as i32) * (y as i32);
    }
    sum
}

/// Squared Euclidean distance `Σ ((min + scale * codes[i]) - q[i])²`.
#[inline]
pub(crate) fn l2sq_u8_f32(codes: &[u8], min: f32, scale: f32, q: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: AVX2 and FMA were verified at run time.
        return unsafe { x86::l2sq_u8_f32(codes, min, scale, q) };
    }
    l2sq_u8_f32_portable(codes, min, scale, q)
}

#[inline]
fn l2sq_u8_f32_portable(codes: &[u8], min: f32, scale: f32, q: &[f32]) -> f32 {
    let n = codes.len().min(q.len());
    let (codes, q) = (&codes[..n], &q[..n]);
    let mut acc = [0f32; 8];
    let (cc, rc) = codes.as_chunks::<8>();
    let (cq, rq) = q.as_chunks::<8>();
    for (xc, xq) in cc.iter().zip(cq) {
        for l in 0..8 {
            let d = (min + scale * xc[l] as f32) - xq[l];
            acc[l] += d * d;
        }
    }
    let mut sum: f32 = acc.iter().sum();
    for (&c, &y) in rc.iter().zip(rq) {
        let d = (min + scale * c as f32) - y;
        sum += d * d;
    }
    sum
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    fn hsum_i32(v: __m256i) -> i32 {
        let hi = _mm256_extracti128_si256::<1>(v);
        let lo = _mm256_castsi256_si128(v);
        let s = _mm_add_epi32(lo, hi);
        let s = _mm_add_epi32(s, _mm_srli_si128::<8>(s));
        let s = _mm_add_epi32(s, _mm_srli_si128::<4>(s));
        _mm_cvtsi128_si32(s)
    }

    #[target_feature(enable = "avx2,fma")]
    fn hsum_f32(v: __m256) -> f32 {
        let s = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
        let s = _mm_add_ps(s, _mm_movehl_ps(s, s));
        let s = _mm_add_ss(s, _mm_shuffle_ps(s, s, 1));
        _mm_cvtss_f32(s)
    }

    /// 64-wide unrolled `u8 × i16 -> i32` dot product using `vpmovzxbw` + `vpmaddwd`.
    #[target_feature(enable = "avx2")]
    pub fn dot_u8_i16(codes: &[u8], q: &[i16]) -> i32 {
        let n = codes.len().min(q.len());
        let pc = codes.as_ptr();
        let pq = q.as_ptr();
        let mut acc = [_mm256_setzero_si256(); 4];
        let mut i = 0;
        while i + 64 <= n {
            for (k, c) in acc.iter_mut().enumerate() {
                let o = i + 16 * k;
                // SAFETY: `o + 16 <= n`, inside both slices.
                let vc = _mm256_cvtepu8_epi16(unsafe { _mm_loadu_si128(pc.add(o).cast()) });
                let vq = unsafe { _mm256_loadu_si256(pq.add(o).cast()) };
                let prod = _mm256_madd_epi16(vc, vq);
                *c = _mm256_add_epi32(*c, prod);
            }
            i += 64;
        }
        while i + 16 <= n {
            // SAFETY: `i + 16 <= n`, inside both slices.
            let vc = _mm256_cvtepu8_epi16(unsafe { _mm_loadu_si128(pc.add(i).cast()) });
            let vq = unsafe { _mm256_loadu_si256(pq.add(i).cast()) };
            acc[0] = _mm256_add_epi32(acc[0], _mm256_madd_epi16(vc, vq));
            i += 16;
        }
        let v = _mm256_add_epi32(
            _mm256_add_epi32(acc[0], acc[1]),
            _mm256_add_epi32(acc[2], acc[3]),
        );
        let mut sum = hsum_i32(v);
        while i < n {
            sum += (codes[i] as i32) * (q[i] as i32);
            i += 1;
        }
        sum
    }

    /// 32-wide unrolled dequantized squared L2 distance over `u8` codes.
    #[target_feature(enable = "avx2,fma")]
    pub fn l2sq_u8_f32(codes: &[u8], min: f32, scale: f32, q: &[f32]) -> f32 {
        let n = codes.len().min(q.len());
        let pc = codes.as_ptr();
        let pq = q.as_ptr();
        let vmin = _mm256_set1_ps(min);
        let vscale = _mm256_set1_ps(scale);
        let mut acc = [_mm256_setzero_ps(); 4];
        let mut i = 0;
        while i + 32 <= n {
            for (k, c) in acc.iter_mut().enumerate() {
                let o = i + 8 * k;
                // SAFETY: `o + 8 <= n`, inside both slices.
                let raw8 = unsafe { _mm_loadl_epi64(pc.add(o).cast()) };
                let vf = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(raw8));
                let vx = _mm256_fmadd_ps(vf, vscale, vmin);
                let vq = unsafe { _mm256_loadu_ps(pq.add(o)) };
                let diff = _mm256_sub_ps(vx, vq);
                *c = _mm256_fmadd_ps(diff, diff, *c);
            }
            i += 32;
        }
        while i + 8 <= n {
            // SAFETY: `i + 8 <= n`, inside both slices.
            let raw8 = unsafe { _mm_loadl_epi64(pc.add(i).cast()) };
            let vf = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(raw8));
            let vx = _mm256_fmadd_ps(vf, vscale, vmin);
            let vq = unsafe { _mm256_loadu_ps(pq.add(i)) };
            let diff = _mm256_sub_ps(vx, vq);
            acc[0] = _mm256_fmadd_ps(diff, diff, acc[0]);
            i += 8;
        }
        let v = _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
        let mut sum = hsum_f32(v);
        while i < n {
            let d = (min + scale * codes[i] as f32) - q[i];
            sum += d * d;
            i += 1;
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::persist::Slice;
    use crate::vector::{graph_dist, norm};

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
        }
    }

    #[test]
    fn simd_kernels_match_portable_across_lengths() {
        for n in [
            0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 384, 385, 1024,
        ] {
            let codes: Vec<u8> = (0..n).map(|i| ((i * 37 + 13) % 256) as u8).collect();
            let q_i16: Vec<i16> = (0..n).map(|i| (((i * 73) % 2047) - 1023) as i16).collect();
            assert_eq!(
                dot_u8_i16(&codes, &q_i16),
                dot_u8_i16_portable(&codes, &q_i16),
                "dot_u8_i16 len={n}"
            );

            let q_f32: Vec<f32> = (0..n).map(|i| (i as f32 * 0.19).sin() * 10.0).collect();
            let got = l2sq_u8_f32(&codes, -3.5, 0.04, &q_f32);
            let want = l2sq_u8_f32_portable(&codes, -3.5, 0.04, &q_f32);
            assert!(
                (got - want).abs() <= 1e-3 * (1.0 + want.abs()),
                "l2sq_u8_f32 len={n}: got={got}, want={want}"
            );
        }
    }

    #[test]
    fn sq8_distances_track_exact_graph_dist_for_all_metrics() {
        let dim = 128;
        let vecs: Vec<Vec<f32>> = (0..32)
            .map(|r| {
                (0..dim)
                    .map(|c| {
                        let base = if r % 2 == 0 { 100.0 } else { 0.0 };
                        base + ((r * 31 + c * 17) as f32 * 0.13).sin()
                    })
                    .collect()
            })
            .collect();
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..vecs.len() as u32).collect();
        let query: Vec<f32> = (0..dim).map(|c| 100.0 + (c as f32 * 0.29).cos()).collect();
        let qnorm = norm(&query);

        for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
            let table = Sq8Table::build(&seg, &nodes, metric).expect("build sq8");
            let prepared = table.prepare_query(&query, qnorm);
            for (i, v) in vecs.iter().enumerate() {
                let exact = graph_dist(metric, &query, qnorm, v, seg.norms[i]);
                let approx = table.dist(i as u32, &prepared);
                let tol = match metric {
                    Metric::Cosine => 0.015,
                    Metric::Dot => 0.015 * (1.0 + exact.abs()),
                    Metric::Euclidean => 0.015 * (1.0 + exact.abs()),
                };
                assert!(
                    (approx - exact).abs() <= tol,
                    "metric={metric:?} row={i}: approx={approx}, exact={exact}"
                );
            }
        }
    }

    #[test]
    fn sq8_handles_short_dim_constant_and_overflow_cleanly() {
        let short = make_segment(&[vec![1.0, 2.0, 3.0]]);
        assert!(Sq8Table::build(&short, &[0], Metric::Cosine).is_none());

        let constant = make_segment(&[vec![5.0; 32]]);
        let table = Sq8Table::build(&constant, &[0], Metric::Euclidean).expect("constant");
        let q = vec![5.0; 32];
        let pq = table.prepare_query(&q, norm(&q));
        assert!(table.dist(0, &pq).abs() < 1e-6);

        let mut extreme = vec![0.0f32; 32];
        extreme[0] = -f32::MAX;
        extreme[1] = f32::MAX;
        let seg = make_segment(&[extreme]);
        assert!(Sq8Table::build(&seg, &[0], Metric::Euclidean).is_none());
    }
}
