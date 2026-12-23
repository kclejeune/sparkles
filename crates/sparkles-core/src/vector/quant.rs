//! Per-vector 8-bit scalar quantization (SQ8) for fast SIMD HNSW traversal.
//!
//! Each graph node's vector is quantized into 1 byte per dimension (`u8`, 0..=255) plus
//! `[min, scale, sum]` (`[f64; 3]`), stored in node order for cache-friendly random graph
//! hops without indirection through `node_rows`. For [`Metric::Cosine`], vectors are
//! normalized to unit length before quantization.
//!
//! Traversal uses SQ8 distances only to choose HNSW candidates; every returned candidate
//! is reranked with the exact `f32` [`super::score`] kernel, so final scores and ordering
//! never come from quantized values. Large SQ8 indexes map the table directly from the v3 hot file.

use super::Metric;
use super::bq::{BqBuild, BqQuery, BqTable};
use super::config::Quantization;
use super::index::Segment;
use super::persist::Slice;
use super::pq::{PqBuild, PqQuery, PqTable};
use std::sync::Arc;

/// `.spkv` v2 quantization payload tag for half-precision (F16) tables.
pub(crate) const QUANT_TAG_F16: u64 = 1;
/// `.spkv` v2 quantization payload tag for 1-bit Binary Quantization (BQ) tables.
pub(crate) const QUANT_TAG_BQ: u64 = 2;
/// `.spkv` v2 quantization payload tag for Product Quantization (PQ) tables.
pub(crate) const QUANT_TAG_PQ: u64 = 3;
const QUANT_TAG_SQ8: u64 = 4;

/// Minimum vector dimension for building an SQ8 table. Shorter vectors already fit in one
/// cache line in `f32`, where quantization overhead does not pay off.
pub(crate) const MIN_DIM: usize = 16;

/// Heap overhead of `Arc<Sq8Table>`: the two atomic refcounts plus the `Sq8Table` struct.
const TABLE_OVERHEAD_BYTES: u64 = (2 * size_of::<usize>() + size_of::<Sq8Table>()) as u64;

/// Outcome of building an [`Sq8Table`].
pub(crate) enum Sq8Build {
    Ready(Sq8Table),
    /// The vectors are ineligible for SQ8 (short dimension, empty, or extreme numeric range).
    Ineligible,
    /// The build cancellation callback tripped before quantization finished.
    Cancelled,
}

/// Resident SQ8 quantized copy of a graph's base nodes, indexed directly by node number.
pub(crate) struct Sq8Table {
    dim: usize,
    metric: Metric,
    /// `nodes * dim` quantized codes in `[0, 255]`, packed in node order.
    pub(super) codes: Slice<u8>,
    /// `[min, scale, sum]` per node in `f64`, where `x_hat[i] = min + scale * codes[i]`
    /// and `sum = Σ x_i` (unit-normalized for [`Metric::Cosine`]). Stored in `f64` so
    /// extreme finite `f32` sums (e.g. `[1e38; 16]`) and subnormal spans never overflow
    /// or underflow to zero.
    pub(super) params: Slice<[f64; 3]>,
    /// Maximum quantized L1 norm `Σ |min + scale * codes[i]|` across all rows in this
    /// table, used to bound reconstructed `Dot` distances against `f32` overflow.
    max_q_l1: f64,
    /// Maximum `|Σ x_i|` across all rows in this table, bounding the `sum_x * y_mean`
    /// term of reconstructed `Dot` distances.
    max_sum_abs: f64,
    /// Maximum `|x_i|` across all rows in this table, used to detect queries whose
    /// `Euclidean` squared distance would overflow `f32`.
    max_abs: f64,
}

/// Query prepared once per HNSW search against an [`Sq8Table`].
pub(crate) enum Sq8Query<'a> {
    /// Cosine or Dot: query is mean-centered in `f64` (`y = y_mean + y'`), and `y'` is
    /// quantized to signed `i16` in `[-levels, levels]` so `u8 * i16` accumulates in `i32`
    /// without saturation or overflow up to `MAX_DIM`, while staying accurate on shifted
    /// and extreme finite vectors.
    IntDot {
        q_i16: Vec<i16>,
        y_mean: f64,
        /// `q_scale * Σ q_i16[i]`, correcting any rounding residual of `Σ y'_i = 0`.
        min_coeff: f64,
        q_scale: f64,
    },
    /// Euclidean: raw `f32` query compared directly against dequantized `f32` lanes to
    /// avoid catastrophic cancellation on vectors far from the origin.
    Euclidean { raw: &'a [f32] },
}

#[cfg(test)]
thread_local! {
    pub(super) static SQ8_ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Sq8Table {
    /// Resident heap bytes an `Arc<Sq8Table>` for `nodes` vectors of dimension `dim`
    /// occupies, or `None` on overflow.
    pub(crate) fn estimated_bytes(nodes: usize, dim: usize) -> Option<u64> {
        let codes = (nodes as u64).checked_mul(dim as u64)?;
        let params = (nodes as u64).checked_mul(size_of::<[f64; 3]>() as u64)?;
        codes.checked_add(params)?.checked_add(TABLE_OVERHEAD_BYTES)
    }

    /// Bytes required to hold a prepared [`Sq8Query`] for `dim` and `metric`.
    pub(crate) fn query_bytes(dim: usize, metric: Metric) -> u64 {
        match metric {
            Metric::Cosine | Metric::Dot => (dim as u64).saturating_mul(size_of::<i16>() as u64),
            Metric::Euclidean => 0,
        }
    }

    /// Resident heap bytes held by an `Arc<Sq8Table>`, including buffer capacities and
    /// `Arc` control-block overhead.
    pub(crate) fn bytes(&self) -> u64 {
        Self::estimated_bytes(self.params.len(), self.dim).unwrap_or(u64::MAX)
    }

    pub(super) fn metadata(&self) -> [u64; 6] {
        [
            QUANT_TAG_SQ8,
            self.dim as u64,
            self.params.len() as u64,
            self.max_q_l1.to_bits(),
            self.max_sum_abs.to_bits(),
            self.max_abs.to_bits(),
        ]
    }

    pub(super) fn from_mapped(
        dim: usize,
        nodes: usize,
        metric: Metric,
        meta: &[u64],
        codes: Slice<u8>,
        params: Slice<[f64; 3]>,
    ) -> Option<Self> {
        if dim < MIN_DIM
            || nodes == 0
            || meta.len() != 6
            || meta[..3] != [QUANT_TAG_SQ8, dim as u64, nodes as u64]
            || codes.len() != nodes.checked_mul(dim)?
            || params.len() != nodes
            || params
                .iter()
                .any(|p| p[1] < 0.0 || p.iter().any(|n| !n.is_finite()))
        {
            return None;
        }
        let [max_q_l1, max_sum_abs, max_abs] = [meta[3], meta[4], meta[5]].map(f64::from_bits);
        if [max_q_l1, max_sum_abs, max_abs]
            .iter()
            .any(|x| !x.is_finite() || *x < 0.0)
        {
            return None;
        }
        Some(Self {
            dim,
            metric,
            codes,
            params,
            max_q_l1,
            max_sum_abs,
            max_abs,
        })
    }

    /// Quantize the base nodes `node_rows` of `seg` deterministically in parallel,
    /// polling `cancel` so superseded or dropped builds stop promptly.
    pub(crate) fn build(
        seg: &Segment,
        node_rows: &[u32],
        metric: Metric,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Sq8Build {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        if cancel() {
            return Sq8Build::Cancelled;
        }
        let dim = seg.dim;
        let n = node_rows.len();
        if dim < MIN_DIM || n == 0 {
            return Sq8Build::Ineligible;
        }
        let Some(total) = n.checked_mul(dim) else {
            return Sq8Build::Ineligible;
        };
        #[cfg(test)]
        SQ8_ALLOCATIONS.with(|n| n.set(n.get() + 1));
        let mut codes = vec![0u8; total];
        let mut params = vec![[0f64; 3]; n];
        let cancelled = AtomicBool::new(false);
        let ineligible = AtomicBool::new(false);

        let (max_q_l1, max_sum_abs, max_abs) = codes
            .par_chunks_mut(dim)
            .zip(params.par_iter_mut())
            .zip(node_rows.par_iter())
            .enumerate()
            .map(|(idx, ((out_codes, out_param), &r))| -> (f64, f64, f64) {
                if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
                    return (0.0, 0.0, 0.0);
                }
                if idx & 63 == 0 && cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return (0.0, 0.0, 0.0);
                }
                let row = seg.row(r as usize);
                let norm_f64 = if metric == Metric::Cosine {
                    let norm = seg.norms[r as usize] as f64;
                    if norm == 0.0 || !norm.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return (0.0, 0.0, 0.0);
                    }
                    norm
                } else {
                    1.0
                };
                let mut min = f64::INFINITY;
                let mut max = f64::NEG_INFINITY;
                let mut sum = 0.0f64;
                let mut abs_max = 0.0f64;
                for &x in row {
                    let v = if metric == Metric::Cosine {
                        (x as f64) / norm_f64
                    } else {
                        x as f64
                    };
                    if !v.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return (0.0, 0.0, 0.0);
                    }
                    sum += v;
                    let av = v.abs();
                    if av > abs_max {
                        abs_max = av;
                    }
                    if v < min {
                        min = v;
                    }
                    if v > max {
                        max = v;
                    }
                }
                let span = max - min;
                if !span.is_finite() || !sum.is_finite() {
                    ineligible.store(true, Ordering::Relaxed);
                    return (0.0, 0.0, 0.0);
                }
                if span <= 0.0 {
                    *out_param = [min, 0.0, sum];
                    out_codes.fill(0);
                    let q_l1 = (dim as f64) * min.abs();
                    return (q_l1, sum.abs(), abs_max);
                }
                let scale = span / 255.0;
                // For Euclidean, `l2sq_u8_f32` widens `min` and `scale` to `f32`; reject
                // subnormal spans whose `scale` would underflow to `0.0f32`.
                if metric == Metric::Euclidean
                    && (!(min as f32).is_finite()
                        || !(scale as f32).is_finite()
                        || (scale as f32) == 0.0)
                {
                    ineligible.store(true, Ordering::Relaxed);
                    return (0.0, 0.0, 0.0);
                }
                *out_param = [min, scale, sum];
                // Divide directly by `span` in `f64` instead of multiplying by a reciprocal
                // so tiny/subnormal spans never overflow, and track the quantized row L1 norm
                // `Σ |min + scale * c_i|` to bound reconstructed Dot magnitudes accurately.
                let mut q_l1 = 0.0f64;
                for (c, &x) in out_codes.iter_mut().zip(row) {
                    let v = if metric == Metric::Cosine {
                        (x as f64) / norm_f64
                    } else {
                        x as f64
                    };
                    let code = (((v - min) * 255.0) / span).round().clamp(0.0, 255.0) as u8;
                    *c = code;
                    q_l1 += (min + scale * (code as f64)).abs();
                }
                (q_l1, sum.abs(), abs_max)
            })
            .reduce(
                || (0.0f64, 0.0f64, 0.0f64),
                |a, b| (a.0.max(b.0), a.1.max(b.1), a.2.max(b.2)),
            );

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return Sq8Build::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return Sq8Build::Ineligible;
        }
        Sq8Build::Ready(Sq8Table {
            dim,
            metric,
            codes: Slice::Owned(codes),
            params: Slice::Owned(params),
            max_q_l1,
            max_sum_abs,
            max_abs,
        })
    }

    /// Prepare a query for fast SQ8 distance evaluation. Returns `None` when the query
    /// cannot preserve finite rank-preserving SQ8 distances (triggering full-precision
    /// `f32` traversal).
    pub(crate) fn prepare_query<'a>(&self, query: &'a [f32], qnorm: f32) -> Option<Sq8Query<'a>> {
        debug_assert_eq!(query.len(), self.dim);
        match self.metric {
            Metric::Euclidean => {
                let mut q_max_abs = 0.0f64;
                for &x in query {
                    if !x.is_finite() {
                        return None;
                    }
                    q_max_abs = q_max_abs.max((x as f64).abs());
                }
                let max_diff = self.max_abs + q_max_abs;
                let max_l2sq = (self.dim as f64) * max_diff * max_diff;
                if !max_l2sq.is_finite() || max_l2sq > (f32::MAX as f64) * 0.5 {
                    return None;
                }
                Some(Sq8Query::Euclidean { raw: query })
            }
            Metric::Cosine | Metric::Dot => {
                let norm_f64 = if self.metric == Metric::Cosine {
                    let n = qnorm as f64;
                    if n == 0.0 || !n.is_finite() {
                        return None;
                    }
                    n
                } else {
                    1.0
                };
                let mut sum_y = 0.0f64;
                for &x in query {
                    let v = if self.metric == Metric::Cosine {
                        (x as f64) / norm_f64
                    } else {
                        x as f64
                    };
                    if !v.is_finite() {
                        return None;
                    }
                    sum_y += v;
                }
                let y_mean = sum_y / self.dim as f64;
                let mut absmax = 0.0f64;
                for &x in query {
                    let v = if self.metric == Metric::Cosine {
                        (x as f64) / norm_f64
                    } else {
                        x as f64
                    };
                    absmax = absmax.max((v - y_mean).abs());
                }
                if !y_mean.is_finite() || !absmax.is_finite() {
                    return None;
                }
                if self.metric == Metric::Dot {
                    // Reject Dot queries whose reconstructed quantized dot product
                    // `sum_x * y_mean + Σ (min + scale * c_i) * (q_scale * q_i16[i])`
                    // could overflow `f32` and collapse distinct ranks onto `-inf`/`+inf`.
                    let bound = self.max_sum_abs * y_mean.abs() + self.max_q_l1 * absmax;
                    if !bound.is_finite() || bound > (f32::MAX as f64) * 0.5 {
                        return None;
                    }
                }
                // Guarantee `dim * 255 * levels < i32::MAX` for every valid dimension:
                // - dim <= 4096: 4096 * 255 * 1023 = 1.068e9 < 2.147e9
                // - dim <= 16384: 16384 * 255 * 255 = 1.065e9 < 2.147e9
                let levels = if self.dim <= 4096 {
                    1023.0f64
                } else {
                    255.0f64
                };
                let q_scale = if absmax > 0.0 { absmax / levels } else { 0.0 };
                let mut q_i16 = Vec::with_capacity(self.dim);
                let mut sum_qi = 0i32;
                for &x in query {
                    let v = if self.metric == Metric::Cosine {
                        (x as f64) / norm_f64
                    } else {
                        x as f64
                    };
                    let q = if absmax > 0.0 {
                        (((v - y_mean) * levels) / absmax)
                            .round()
                            .clamp(-levels, levels) as i16
                    } else {
                        0
                    };
                    sum_qi += q as i32;
                    q_i16.push(q);
                }
                let min_coeff = q_scale * sum_qi as f64;
                if !min_coeff.is_finite() {
                    return None;
                }
                Some(Sq8Query::IntDot {
                    q_i16,
                    y_mean,
                    min_coeff,
                    q_scale,
                })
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
                let dot_i = dot_u8_i16(codes, q_i16) as f64;
                let approx_dot = sum_x * *y_mean + min * *min_coeff + (scale * *q_scale) * dot_i;
                (1.0 - approx_dot) as f32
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
                let dot_i = dot_u8_i16(codes, q_i16) as f64;
                let approx_dot = sum_x * *y_mean + min * *min_coeff + (scale * *q_scale) * dot_i;
                (-approx_dot) as f32
            }
            (Metric::Euclidean, Sq8Query::Euclidean { raw }) => {
                l2sq_u8_f32(codes, min as f32, scale as f32, raw)
            }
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
                // SAFETY: `o + 16 <= n`, inside `codes`.
                let vc = _mm256_cvtepu8_epi16(unsafe { _mm_loadu_si128(pc.add(o).cast()) });
                // SAFETY: `o + 16 <= n`, inside `q`.
                let vq = unsafe { _mm256_loadu_si256(pq.add(o).cast()) };
                let prod = _mm256_madd_epi16(vc, vq);
                *c = _mm256_add_epi32(*c, prod);
            }
            i += 64;
        }
        while i + 16 <= n {
            // SAFETY: `i + 16 <= n`, inside `codes`.
            let vc = _mm256_cvtepu8_epi16(unsafe { _mm_loadu_si128(pc.add(i).cast()) });
            // SAFETY: `i + 16 <= n`, inside `q`.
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
                // SAFETY: `o + 8 <= n`, inside `codes`.
                let raw8 = unsafe { _mm_loadl_epi64(pc.add(o).cast()) };
                let vf = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(raw8));
                let vx = _mm256_fmadd_ps(vf, vscale, vmin);
                // SAFETY: `o + 8 <= n`, inside `q`.
                let vq = unsafe { _mm256_loadu_ps(pq.add(o)) };
                let diff = _mm256_sub_ps(vx, vq);
                *c = _mm256_fmadd_ps(diff, diff, *c);
            }
            i += 32;
        }
        while i + 8 <= n {
            // SAFETY: `i + 8 <= n`, inside `codes`.
            let raw8 = unsafe { _mm_loadl_epi64(pc.add(i).cast()) };
            let vf = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(raw8));
            let vx = _mm256_fmadd_ps(vf, vscale, vmin);
            // SAFETY: `i + 8 <= n`, inside `q`.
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

/// Overhead of `Arc<F16Table>` plus struct size.
const F16_OVERHEAD_BYTES: u64 = (2 * size_of::<usize>() + size_of::<F16Table>()) as u64;

/// Outcome of building an [`F16Table`].
pub(crate) enum F16Build {
    Ready(F16Table),
    Ineligible,
    Cancelled,
}

/// Half-precision IEEE 754 binary16 traversal table, indexed by graph node number.
pub(crate) struct F16Table {
    dim: usize,
    nodes: usize,
    metric: Metric,
    codes: Slice<u16>,
}

/// Query prepared once per search against an [`F16Table`].
pub(crate) struct F16Query {
    q_f16: Vec<u16>,
}

impl F16Table {
    pub(crate) fn estimated_bytes(nodes: usize, dim: usize) -> Option<u64> {
        let codes = (nodes as u64)
            .checked_mul(dim as u64)?
            .checked_mul(size_of::<u16>() as u64)?;
        codes.checked_add(F16_OVERHEAD_BYTES)
    }

    pub(crate) fn query_bytes(dim: usize) -> u64 {
        (dim as u64).saturating_mul(size_of::<u16>() as u64)
    }

    pub(crate) fn bytes(&self) -> u64 {
        (self.codes.len() as u64)
            .saturating_mul(size_of::<u16>() as u64)
            .saturating_add(F16_OVERHEAD_BYTES)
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

    pub(crate) fn codes_slice(&self) -> &[u16] {
        &self.codes
    }

    pub(crate) fn from_mapped(
        dim: usize,
        nodes: usize,
        metric: Metric,
        codes: Slice<u16>,
    ) -> Option<F16Table> {
        if dim == 0 || codes.len() != nodes.checked_mul(dim)? {
            return None;
        }
        // Reject non-finite IEEE-754 binary16 encodings (exponent all 1s: Inf or NaN),
        // which `F16Table::build` never emits.
        if codes.iter().any(|&c| (c & 0x7c00) == 0x7c00) {
            return None;
        }
        Some(F16Table {
            dim,
            nodes,
            metric,
            codes,
        })
    }

    pub(crate) fn build(
        seg: &Segment,
        node_rows: &[u32],
        metric: Metric,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> F16Build {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicBool, Ordering};

        if cancel() {
            return F16Build::Cancelled;
        }
        let dim = seg.dim;
        let n = node_rows.len();
        if dim == 0 || n == 0 {
            return F16Build::Ineligible;
        }
        // Protect explicit F16 traversal against severe common-offset precision loss on
        // Euclidean and dot-product data (same guard as HalfSpace HNSW construction).
        if metric != Metric::Cosine && super::index::HalfSpace::has_severe_offset(seg, node_rows) {
            return F16Build::Ineligible;
        }
        let Some(total) = n.checked_mul(dim) else {
            return F16Build::Ineligible;
        };
        let cancelled = AtomicBool::new(false);
        let ineligible = AtomicBool::new(false);
        let mut codes = vec![0u16; total];
        codes
            .par_chunks_mut(dim)
            .zip(node_rows.par_iter())
            .enumerate()
            .for_each_init(
                || vec![0.0f32; dim],
                |buf, (idx, (out, &r))| {
                    if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
                        return;
                    }
                    if idx & 63 == 0 && cancel() {
                        cancelled.store(true, Ordering::Relaxed);
                        return;
                    }
                    let row = seg.row(r as usize);
                    if metric == Metric::Cosine {
                        let nm = seg.norms[r as usize];
                        if nm == 0.0 || !nm.is_finite() {
                            ineligible.store(true, Ordering::Relaxed);
                            return;
                        }
                        for (b, &x) in buf.iter_mut().zip(row) {
                            let v = x / nm;
                            if !v.is_finite() {
                                ineligible.store(true, Ordering::Relaxed);
                                return;
                            }
                            *b = v;
                        }
                        super::fast::to_f16(buf, out);
                    } else {
                        if row.iter().any(|x| !x.is_finite() || x.abs() > 65_000.0) {
                            ineligible.store(true, Ordering::Relaxed);
                            return;
                        }
                        super::fast::to_f16(row, out);
                    }
                },
            );
        if cancelled.load(Ordering::Relaxed) || cancel() {
            return F16Build::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return F16Build::Ineligible;
        }
        F16Build::Ready(F16Table {
            dim,
            nodes: n,
            metric,
            codes: Slice::Owned(codes),
        })
    }

    pub(crate) fn prepare_query(&self, query: &[f32], qnorm: f32) -> Option<F16Query> {
        if query.len() != self.dim {
            return None;
        }
        let mut q_f16 = vec![0u16; self.dim];
        if self.metric == Metric::Cosine {
            if qnorm == 0.0 || !qnorm.is_finite() {
                return None;
            }
            // Stream normalization through a fixed stack chunk so no extra heap scratch is
            // allocated beyond `q_f16` (matching `F16Table::query_bytes`).
            let mut buf = [0.0f32; 64];
            for (src, dst) in query.chunks(64).zip(q_f16.chunks_mut(64)) {
                for (b, &x) in buf.iter_mut().zip(src) {
                    let v = x / qnorm;
                    if !v.is_finite() {
                        return None;
                    }
                    *b = v;
                }
                super::fast::to_f16(&buf[..src.len()], dst);
            }
        } else {
            if query.iter().any(|x| !x.is_finite() || x.abs() > 65_000.0) {
                return None;
            }
            super::fast::to_f16(query, &mut q_f16);
        }
        Some(F16Query { q_f16 })
    }

    #[inline]
    fn row(&self, x: u32) -> &[u16] {
        let start = x as usize * self.dim;
        &self.codes[start..start + self.dim]
    }

    #[inline]
    pub(crate) fn dist(&self, x: u32, q: &F16Query) -> f32 {
        let r = self.row(x);
        let d = match self.metric {
            Metric::Cosine => 1.0 - super::fast::dot_f16(r, &q.q_f16),
            Metric::Dot => -super::fast::dot_f16(r, &q.q_f16),
            Metric::Euclidean => super::fast::l2sq_f16(r, &q.q_f16),
        };
        if d.is_nan() { f32::INFINITY } else { d }
    }

    #[inline]
    pub(crate) fn prefetch(&self, x: u32) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            if (x as usize) < self.nodes {
                let row = self.row(x);
                let p = row.as_ptr().cast::<i8>();
                let bytes = std::mem::size_of_val(row);
                let mut o = 0;
                while o < bytes {
                    // SAFETY: prefetch is a non-faulting hint inside `row`.
                    unsafe { _mm_prefetch::<_MM_HINT_T0>(p.add(o)) };
                    o += 64;
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = x;
    }
}

/// Outcome of building any [`QuantTable`] variant.
pub(crate) enum QuantBuild {
    Ready(QuantTable),
    OverBudget(crate::Error),
    None,
    Cancelled,
}

/// Unified quantization table attached to a [`super::hnsw::Graph`].
pub(crate) enum QuantTable {
    Sq8(Sq8Table),
    F16(F16Table),
    Bq(BqTable),
    Pq(PqTable),
}

/// Query prepared once per HNSW search against a [`QuantTable`].
pub(crate) enum QuantQuery<'a> {
    Sq8(Sq8Query<'a>),
    F16(F16Query),
    Bq(BqQuery),
    Pq(PqQuery),
}

impl QuantTable {
    /// Resident / mapped memory bytes counted against the vector budget.
    pub(crate) fn bytes(&self) -> u64 {
        match self {
            QuantTable::Sq8(t) => t.bytes(),
            QuantTable::F16(t) => t.bytes(),
            QuantTable::Bq(t) => t.bytes(),
            QuantTable::Pq(t) => t.bytes(),
        }
    }

    /// Separate heap bytes held outside a mapped `.spkv` file.
    pub(crate) fn heap_bytes(&self) -> u64 {
        match self {
            QuantTable::Sq8(t) => {
                if t.codes.is_mapped() {
                    0
                } else {
                    t.bytes()
                }
            }
            QuantTable::F16(t) => t.heap_bytes(),
            QuantTable::Bq(t) => t.heap_bytes(),
            QuantTable::Pq(t) => t.heap_bytes(),
        }
    }

    /// Build the requested quantization table within `budget` (taking `used_bytes` into
    /// account).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        mode: Quantization,
        seg: &Segment,
        node_rows: &[u32],
        metric: Metric,
        used_bytes: u64,
        budget: u64,
        cancel: &(dyn Fn() -> bool + Sync),
        admit: &dyn Fn(u64) -> crate::Result<()>,
    ) -> QuantBuild {
        if cancel() {
            return QuantBuild::Cancelled;
        }
        match mode {
            Quantization::F32 => QuantBuild::None,
            Quantization::Sq8 => {
                if seg.dim < MIN_DIM || node_rows.is_empty() {
                    return QuantBuild::None;
                }
                let Some(est) = Sq8Table::estimated_bytes(node_rows.len(), seg.dim) else {
                    return QuantBuild::None;
                };
                if used_bytes.saturating_add(est) > budget {
                    return QuantBuild::None;
                }
                if let Err(e) = admit(est) {
                    return QuantBuild::OverBudget(e);
                }
                match Sq8Table::build(seg, node_rows, metric, cancel) {
                    Sq8Build::Ready(t) => QuantBuild::Ready(QuantTable::Sq8(t)),
                    Sq8Build::Ineligible => QuantBuild::None,
                    Sq8Build::Cancelled => QuantBuild::Cancelled,
                }
            }
            Quantization::F16 => {
                let Some(est) = F16Table::estimated_bytes(node_rows.len(), seg.dim) else {
                    return QuantBuild::None;
                };
                if used_bytes.saturating_add(est) > budget {
                    return QuantBuild::None;
                }
                if let Err(e) = admit(est) {
                    return QuantBuild::OverBudget(e);
                }
                match F16Table::build(seg, node_rows, metric, cancel) {
                    F16Build::Ready(t) => QuantBuild::Ready(QuantTable::F16(t)),
                    F16Build::Ineligible => QuantBuild::None,
                    F16Build::Cancelled => QuantBuild::Cancelled,
                }
            }
            Quantization::Bq { sq8_rescore, .. } => {
                // Budget peak build memory (wave-bounded f64 mean accumulators + final
                // table), not just the final resident table.
                let Some(bq_peak) = BqTable::build_peak_bytes(node_rows.len(), seg.dim) else {
                    return QuantBuild::None;
                };
                if used_bytes.checked_add(bq_peak).is_none_or(|t| t > budget) {
                    return QuantBuild::None;
                }
                if let Err(e) = admit(bq_peak) {
                    return QuantBuild::OverBudget(e);
                }
                let mut table = match BqTable::build(seg, node_rows, metric, cancel) {
                    BqBuild::Ready(t) => t,
                    BqBuild::Ineligible => return QuantBuild::None,
                    BqBuild::Cancelled => return QuantBuild::Cancelled,
                };
                if sq8_rescore
                    && seg.dim >= MIN_DIM
                    && !node_rows.is_empty()
                    && let Some(sq8_est) = Sq8Table::estimated_bytes(node_rows.len(), seg.dim)
                    && used_bytes
                        .saturating_add(table.bytes())
                        .saturating_add(sq8_est)
                        <= budget
                {
                    if let Err(e) = admit(table.bytes().saturating_add(sq8_est)) {
                        return QuantBuild::OverBudget(e);
                    }
                    match Sq8Table::build(seg, node_rows, metric, cancel) {
                        Sq8Build::Ready(sq8) => table.set_sq8(Some(Arc::new(sq8))),
                        Sq8Build::Ineligible => {}
                        Sq8Build::Cancelled => return QuantBuild::Cancelled,
                    }
                }
                QuantBuild::Ready(QuantTable::Bq(table))
            }
            Quantization::Pq {
                subspaces, bits, ..
            } => {
                // Budget the peak training + encoding scratch, not just the final table.
                let Some(peak) =
                    PqTable::training_peak_bytes(node_rows.len(), seg.dim, subspaces, bits)
                else {
                    return QuantBuild::None;
                };
                if used_bytes.checked_add(peak).is_none_or(|t| t > budget) {
                    return QuantBuild::None;
                }
                if let Err(e) = admit(peak) {
                    return QuantBuild::OverBudget(e);
                }
                match PqTable::build(seg, node_rows, metric, subspaces, bits, cancel) {
                    PqBuild::Ready(t) => QuantBuild::Ready(QuantTable::Pq(t)),
                    PqBuild::Ineligible => QuantBuild::None,
                    PqBuild::Cancelled => QuantBuild::Cancelled,
                }
            }
        }
    }

    /// Bytes required to hold a prepared [`QuantQuery`].
    pub(crate) fn query_bytes(&self, dim: usize, metric: Metric) -> u64 {
        match self {
            QuantTable::Sq8(_) => Sq8Table::query_bytes(dim, metric),
            QuantTable::F16(_) => F16Table::query_bytes(dim),
            QuantTable::Bq(bq) => {
                let mut b = BqTable::query_bytes(dim);
                if bq.sq8().is_some() {
                    b = b.saturating_add(Sq8Table::query_bytes(dim, metric));
                }
                b
            }
            QuantTable::Pq(pq) => pq.query_bytes(),
        }
    }

    /// Prepare a query for traversal against this table.
    pub(crate) fn prepare_query<'a>(&self, query: &'a [f32], qnorm: f32) -> Option<QuantQuery<'a>> {
        match self {
            QuantTable::Sq8(t) => t.prepare_query(query, qnorm).map(QuantQuery::Sq8),
            QuantTable::F16(t) => t.prepare_query(query, qnorm).map(QuantQuery::F16),
            QuantTable::Bq(t) => t.prepare_query(query, qnorm).map(QuantQuery::Bq),
            QuantTable::Pq(t) => t.prepare_query(query, qnorm).map(QuantQuery::Pq),
        }
    }

    /// Approximate graph distance from frozen node `x` to `q` (lower is nearer).
    #[inline]
    pub(crate) fn dist(&self, x: u32, q: &QuantQuery<'_>) -> f32 {
        match (self, q) {
            (QuantTable::Sq8(t), QuantQuery::Sq8(qq)) => t.dist(x, qq),
            (QuantTable::F16(t), QuantQuery::F16(qq)) => t.dist(x, qq),
            (QuantTable::Bq(t), QuantQuery::Bq(qq)) => t.dist(x, qq),
            (QuantTable::Pq(t), QuantQuery::Pq(qq)) => t.dist(x, qq),
            _ => unreachable!("QuantQuery variant must match QuantTable variant"),
        }
    }

    /// Approximate graph distance from an unquantized live-layer vector `v` to `q`, on the
    /// exact same distance scale as [`Self::dist`] (streaming Hamming for BQ; `graph_dist`
    /// for SQ8, F16, and PQ).
    #[inline]
    pub(crate) fn dist_live(
        &self,
        metric: Metric,
        query: &[f32],
        qnorm: f32,
        v: &[f32],
        v_norm: f32,
        q: &QuantQuery<'_>,
    ) -> f32 {
        match (self, q) {
            (QuantTable::Bq(t), QuantQuery::Bq(qq)) => t.dist_f32(v, v_norm, qq),
            _ => super::graph_dist(metric, query, qnorm, v, v_norm),
        }
    }

    /// Prefetch node `x`'s quantized representation into L1 cache.
    #[inline]
    pub(crate) fn prefetch(&self, x: u32) {
        match self {
            QuantTable::Sq8(t) => t.prefetch(x),
            QuantTable::F16(t) => t.prefetch(x),
            QuantTable::Bq(t) => t.prefetch(x),
            QuantTable::Pq(t) => t.prefetch(x),
        }
    }

    /// Compute the widened traversal `ef` (oversampled candidate pool) before exact `f32`
    /// rescoring.
    pub(crate) fn search_ef(
        &self,
        ef: usize,
        k: usize,
        max_ef: usize,
        rerank_k_override: Option<usize>,
    ) -> usize {
        let base = match self {
            QuantTable::Sq8(_) => ef.saturating_add((ef / 4).min(16)),
            QuantTable::F16(_) => ef.saturating_add((ef / 8).min(16)),
            QuantTable::Bq(_) => rerank_k_override
                .unwrap_or_else(|| ef.saturating_mul(4).max(k.saturating_mul(8)))
                .max(ef),
            QuantTable::Pq(_) => rerank_k_override
                .unwrap_or_else(|| ef.saturating_mul(2).max(k.saturating_mul(4)))
                .max(ef),
        };
        base.min(max_ef)
    }

    /// Optional SQ8 table attached to a BQ table for two-stage BQ -> SQ8 -> f32 rescoring.
    pub(crate) fn bq_sq8_rescore(&self) -> Option<&Sq8Table> {
        match self {
            QuantTable::Bq(bq) => bq.sq8(),
            _ => None,
        }
    }

    /// Whether this table persists its payload into `.spkv` v2 files.
    pub(crate) fn persists_in_spkv(&self) -> bool {
        matches!(
            self,
            QuantTable::F16(_) | QuantTable::Bq(_) | QuantTable::Pq(_)
        )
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
            graphs: vec![0],
        }
    }

    fn build_ok(seg: &Segment, nodes: &[u32], metric: Metric) -> Sq8Table {
        match Sq8Table::build(seg, nodes, metric, &|| false) {
            Sq8Build::Ready(t) => t,
            Sq8Build::Ineligible => panic!("expected Ready, got Ineligible"),
            Sq8Build::Cancelled => panic!("expected Ready, got Cancelled"),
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
            let table = build_ok(&seg, &nodes, metric);
            let prepared = table.prepare_query(&query, qnorm).expect("prepare");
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
    fn sq8_preserves_rank_for_extreme_finite_and_subnormal_vectors() {
        // Extreme finite Dot query whose naive f32 sum overflows: [1e38; 16] against
        // [0.005; 16] (dot=8e36) and [0.01; 16] (dot=1.6e37).
        let seg = make_segment(&[vec![0.005f32; 16], vec![0.01f32; 16]]);
        let table = build_ok(&seg, &[0, 1], Metric::Dot);
        let q_huge = vec![1e38f32; 16];
        let pq = table
            .prepare_query(&q_huge, norm(&q_huge))
            .expect("finite Dot distances stay representable");
        let d0 = table.dist(0, &pq);
        let d1 = table.dist(1, &pq);
        assert!(d0.is_finite() && d1.is_finite(), "d0={d0}, d1={d1}");
        assert!(
            d1 < d0,
            "larger dot product must be strictly nearer: d1={d1} vs d0={d0}"
        );

        // When Dot reconstruction could overflow f32, prepare_query falls back to None.
        let big_seg = make_segment(&[vec![10.0f32; 16], vec![20.0f32; 16]]);
        let big_table = build_ok(&big_seg, &[0, 1], Metric::Dot);
        assert!(big_table.prepare_query(&q_huge, norm(&q_huge)).is_none());

        // High-dimensional nonconstant outliers: two outlier lanes set row scale while
        // 16,382 small alternating components straddle quantization boundaries, inflating
        // the quantized row's L1 norm far above the original row's L1 norm. The exact f32
        // dot distances (~-1.638e34 vs ~-3.277e34) are finite and distinct, while naive
        // SQ8 reconstruction would collapse both to -inf. `prepare_query` must reject this
        // query (`None`) so search falls back to exact f32 traversal.
        let dim = 16_384;
        let mut r0 = vec![0.0f32; dim];
        let mut r1 = vec![0.0f32; dim];
        let mut q_alt = vec![0.0f32; dim];
        r0[0] = 0.5;
        r0[1] = -0.5;
        r1[0] = 0.25;
        r1[1] = -0.25;
        for i in 2..dim {
            let sign = if i % 2 == 0 { 1.0f32 } else { -1.0f32 };
            r0[i] = sign * 1e-8;
            r1[i] = sign * 2e-8;
            q_alt[i] = sign * 1e38;
        }
        let exact_d0 = graph_dist(Metric::Dot, &q_alt, norm(&q_alt), &r0, norm(&r0));
        let exact_d1 = graph_dist(Metric::Dot, &q_alt, norm(&q_alt), &r1, norm(&r1));
        assert!(
            exact_d0.is_finite() && exact_d1.is_finite() && exact_d1 < exact_d0,
            "exact f32 dot distances must stay finite and distinct: d0={exact_d0}, d1={exact_d1}"
        );
        let alt_seg = make_segment(&[r0, r1]);
        let alt_table = build_ok(&alt_seg, &[0, 1], Metric::Dot);
        assert!(
            alt_table.prepare_query(&q_alt, norm(&q_alt)).is_none(),
            "quantized L1 bound must reject Dot query whose SQ8 reconstruction would overflow"
        );

        // Subnormal spans (~1.5e-41, where naive f32 `255.0 / span` overflows to +inf):
        // f64 division preserves distinct codes and exact ordering against a normal query.
        let mut sub_a = vec![1e-42f32; 16];
        let mut sub_b = vec![1e-42f32; 16];
        let mut q_ramp = vec![0.0f32; 16];
        for i in 0..16 {
            sub_a[i] = (i as f32 + 1.0) * 1e-42;
            sub_b[i] = (16.0 - i as f32) * 1e-42;
            q_ramp[i] = (i as f32 + 1.0) * 1e3;
        }
        let sub_seg = make_segment(&[sub_a.clone(), sub_b]);
        let sub_table = build_ok(&sub_seg, &[0, 1], Metric::Dot);
        // Verify non-saturated distinct quantization codes despite subnormal span.
        assert!(sub_table.codes[..16].iter().any(|&c| c > 0 && c < 255));
        let pq = sub_table
            .prepare_query(&q_ramp, norm(&q_ramp))
            .expect("normal query against subnormal Dot vectors");
        let da = sub_table.dist(0, &pq);
        let db = sub_table.dist(1, &pq);
        assert!(
            da.is_finite() && db.is_finite() && da < db,
            "da={da}, db={db}"
        );

        // Ultra-tiny subnormal Euclidean span (~2e-44) whose `scale = span / 255.0`
        // underflows `f32` to `0.0` falls back cleanly as Ineligible.
        let tiny_euc: Vec<f32> = (1..=16u32).map(f32::from_bits).collect();
        let tiny_seg = make_segment(&[tiny_euc]);
        assert!(matches!(
            Sq8Table::build(&tiny_seg, &[0], Metric::Euclidean, &|| false),
            Sq8Build::Ineligible
        ));
    }

    #[test]
    fn sq8_accounting_cancellation_and_edge_cases() {
        let short = make_segment(&[vec![1.0, 2.0, 3.0]]);
        assert!(matches!(
            Sq8Table::build(&short, &[0], Metric::Cosine, &|| false),
            Sq8Build::Ineligible
        ));

        let constant = make_segment(&[vec![5.0; 32]]);
        let table = build_ok(&constant, &[0], Metric::Euclidean);
        let q = vec![5.0; 32];
        let pq = table.prepare_query(&q, norm(&q)).expect("constant");
        assert!(table.dist(0, &pq).abs() < 1e-6);

        // Resident accounting includes Arc header, struct size, and buffer capacities.
        let est = Sq8Table::estimated_bytes(1, 32).unwrap();
        assert_eq!(table.bytes(), est);
        assert!(
            table.bytes()
                >= (32 + size_of::<[f64; 3]>() + size_of::<Sq8Table>() + 2 * size_of::<usize>())
                    as u64
        );

        // Cancellation stops quantization and is distinguished from ineligibility.
        let many: Vec<Vec<f32>> = (0..256).map(|i| vec![i as f32 + 1.0; 32]).collect();
        let seg = make_segment(&many);
        let nodes: Vec<u32> = (0..256).collect();
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let cancelled = Sq8Table::build(&seg, &nodes, Metric::Cosine, &|| {
            polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2
        });
        assert!(matches!(cancelled, Sq8Build::Cancelled));
    }
}
