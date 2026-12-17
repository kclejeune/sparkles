//! 1-bit Binary Quantization (BQ) with sign-bit packing into `u64` words and hardware
//! POPCNT/Hamming distance, plus optional intermediate SQ8 rescoring before exact `f32`
//! reranking.
//!
//! Each base node vector is centered by the dataset's per-dimension mean (after unit
//! normalization for [`Metric::Cosine`]) and packed into `ceil(dim / 64)` `u64` words
//! where bit `d` is `1` iff `v[d] >= means[d]`. Unused tail bits in the last word are
//! always zero, so XOR + `count_ones()` needs no masking.
//!
//! Traversal uses Hamming distances only to select an oversampled candidate pool
//! (`rerank_k`); every returned candidate is rescored with the exact `f32`
//! [`super::score`] kernel (optionally pruned first with SQ8 when `sq8_rescore` is set).

use super::Metric;
use super::index::Segment;
use super::persist::Slice;
use super::quant::Sq8Table;
use rayon::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Overhead of `Arc<BqTable>` plus struct size.
const TABLE_OVERHEAD_BYTES: u64 = (2 * size_of::<usize>() + size_of::<BqTable>()) as u64;

/// Outcome of building a [`BqTable`].
pub(crate) enum BqBuild {
    Ready(BqTable),
    /// Empty dataset, zero dimension, or non-finite values / zero cosine norms.
    Ineligible,
    /// Build cancellation callback tripped.
    Cancelled,
}

/// 1-bit Binary Quantization table indexed directly by graph node number.
pub(crate) struct BqTable {
    dim: usize,
    words: usize,
    nodes: usize,
    metric: Metric,
    /// Per-dimension centering mean (unit-normalized space for `Metric::Cosine`).
    means: Slice<f32>,
    /// `nodes * words` packed sign-bit words in node order.
    codes: Slice<u64>,
    /// Optional SQ8 table for two-stage BQ -> SQ8 -> exact f32 rescoring.
    sq8: Option<Arc<Sq8Table>>,
}

/// Query prepared once per search against a [`BqTable`].
pub(crate) struct BqQuery {
    words: Vec<u64>,
}

impl BqTable {
    /// Bytes per vector in packed `u64` words (`ceil(dim / 64) * 8`).
    #[inline]
    pub(crate) fn words_for(dim: usize) -> usize {
        dim.div_ceil(64)
    }

    /// Estimated memory footprint for `nodes` vectors of dimension `dim` (excluding
    /// optional SQ8 rescore table), or `None` on overflow.
    pub(crate) fn estimated_bytes(nodes: usize, dim: usize) -> Option<u64> {
        let words = Self::words_for(dim);
        let codes = (nodes as u64)
            .checked_mul(words as u64)?
            .checked_mul(size_of::<u64>() as u64)?;
        let means = (dim as u64).checked_mul(size_of::<f32>() as u64)?;
        codes.checked_add(means)?.checked_add(TABLE_OVERHEAD_BYTES)
    }

    /// Estimated peak memory footprint during [`BqTable::build`], including wave-bounded
    /// deterministic `f64` mean-reduction accumulators alongside the output `means` vector,
    /// or `None` on overflow.
    pub(crate) fn build_peak_bytes(nodes: usize, dim: usize) -> Option<u64> {
        let final_table = Self::estimated_bytes(nodes, dim)?;
        let chunks = nodes.div_ceil(256);
        let acc_bytes = (dim as u64).checked_mul(size_of::<f64>() as u64)?;
        let means_bytes = (dim as u64).checked_mul(size_of::<f32>() as u64)?;
        let wave_chunks = if chunks <= 1 {
            0usize
        } else {
            rayon::current_num_threads().max(1).min(chunks)
        };
        let wave_bufs = (wave_chunks as u64)
            .checked_mul(acc_bytes.checked_add(size_of::<Vec<f64>>() as u64)?)?;
        // Pass 1 holds `sums` plus up to one wave of parallel chunk accumulators, then
        // holds `sums` + `means` while converting to f32 before dropping `sums`.
        let pass1_peak = acc_bytes
            .checked_add(wave_bufs)?
            .max(acc_bytes.checked_add(means_bytes)?);
        Some(final_table.max(pass1_peak))
    }

    /// Bytes required to hold a prepared [`BqQuery`] for `dim`.
    pub(crate) fn query_bytes(dim: usize) -> u64 {
        (Self::words_for(dim) as u64).saturating_mul(size_of::<u64>() as u64)
    }

    /// Resident / mapped memory bytes counted against the vector budget.
    pub(crate) fn bytes(&self) -> u64 {
        let means = (self.means.len() as u64).saturating_mul(size_of::<f32>() as u64);
        let codes = (self.codes.len() as u64).saturating_mul(size_of::<u64>() as u64);
        let sq8 = self.sq8.as_ref().map_or(0, |s| s.bytes());
        means
            .saturating_add(codes)
            .saturating_add(sq8)
            .saturating_add(TABLE_OVERHEAD_BYTES)
    }

    pub(crate) fn is_mapped(&self) -> bool {
        self.codes.is_mapped()
    }

    /// Separate heap bytes held outside a mapped `.spkv` file.
    pub(crate) fn heap_bytes(&self) -> u64 {
        if self.is_mapped() {
            self.sq8.as_ref().map_or(0, |s| s.bytes())
        } else {
            self.bytes()
        }
    }

    pub(crate) fn dim(&self) -> usize {
        self.dim
    }

    pub(crate) fn words(&self) -> usize {
        self.words
    }

    pub(crate) fn nodes(&self) -> usize {
        self.nodes
    }

    pub(crate) fn means_slice(&self) -> &[f32] {
        &self.means
    }

    pub(crate) fn codes_slice(&self) -> &[u64] {
        &self.codes
    }

    pub(crate) fn sq8(&self) -> Option<&Sq8Table> {
        self.sq8.as_deref()
    }

    pub(crate) fn sq8_arc(&self) -> Option<Arc<Sq8Table>> {
        self.sq8.clone()
    }

    pub(crate) fn set_sq8(&mut self, sq8: Option<Arc<Sq8Table>>) {
        self.sq8 = sq8;
    }

    /// Construct a [`BqTable`] from validated mapped slices read from a `.spkv` v2 file.
    pub(crate) fn from_mapped(
        dim: usize,
        nodes: usize,
        words: usize,
        metric: Metric,
        means: Slice<f32>,
        codes: Slice<u64>,
    ) -> Option<BqTable> {
        if dim == 0 || words != Self::words_for(dim) || means.len() != dim {
            return None;
        }
        let expected_codes = nodes.checked_mul(words)?;
        if codes.len() != expected_codes {
            return None;
        }
        if means.iter().any(|x| !x.is_finite()) {
            return None;
        }
        // Canonical unused tail bits in the final `u64` word of every row must be zero so
        // XOR + POPCNT never depends on corrupted padding bits.
        let rem = dim % 64;
        if rem != 0 {
            let pad_mask = !((1u64 << rem) - 1);
            for row in codes.chunks_exact(words) {
                if (row[words - 1] & pad_mask) != 0 {
                    return None;
                }
            }
        }
        Some(BqTable {
            dim,
            words,
            nodes,
            metric,
            means,
            codes,
            sq8: None,
        })
    }

    /// Build a [`BqTable`] deterministically in parallel over `node_rows` of `seg`.
    /// Partial sums are computed per fixed-size chunk and combined in fixed chunk order so
    /// the resulting means and sign bits are bit-identical across Rayon thread counts.
    pub(crate) fn build(
        seg: &Segment,
        node_rows: &[u32],
        metric: Metric,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> BqBuild {
        if cancel() {
            return BqBuild::Cancelled;
        }
        let dim = seg.dim;
        let n = node_rows.len();
        if dim == 0 || n == 0 {
            return BqBuild::Ineligible;
        }
        let words = Self::words_for(dim);
        let Some(total_words) = n.checked_mul(words) else {
            return BqBuild::Ineligible;
        };

        let cancelled = AtomicBool::new(false);
        let ineligible = AtomicBool::new(false);

        // Pass 1: accumulate per-chunk sums in bounded waves of at most `threads` chunks
        // and fold each wave in fixed chunk order so floating-point rounding is bit-identical
        // across Rayon thread counts while peak scratch stays O(threads * dim).
        let accumulate_chunk = |chunk: &[u32], acc: &mut [f64]| {
            if cancelled.load(Ordering::Relaxed) || ineligible.load(Ordering::Relaxed) {
                return;
            }
            if cancel() {
                cancelled.store(true, Ordering::Relaxed);
                return;
            }
            for (ci, &r) in chunk.iter().enumerate() {
                if ci & 63 == 63 && cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return;
                }
                let row = seg.row(r as usize);
                let inv_norm = if metric == Metric::Cosine {
                    let nm = seg.norms[r as usize] as f64;
                    if nm == 0.0 || !nm.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return;
                    }
                    1.0 / nm
                } else {
                    1.0
                };
                for (a, &x) in acc.iter_mut().zip(row) {
                    let v = (x as f64) * inv_norm;
                    if !v.is_finite() {
                        ineligible.store(true, Ordering::Relaxed);
                        return;
                    }
                    *a += v;
                }
            }
        };

        let mut sums = vec![0.0f64; dim];
        let total_chunks = n.div_ceil(256);
        if total_chunks <= 1 {
            accumulate_chunk(node_rows, &mut sums);
        } else {
            let wave_chunks = rayon::current_num_threads().max(1).min(total_chunks);
            let wave_rows = wave_chunks.saturating_mul(256);
            for wave in node_rows.chunks(wave_rows) {
                if cancelled.load(Ordering::Relaxed) || cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    break;
                }
                if ineligible.load(Ordering::Relaxed) {
                    break;
                }
                let wave_sums: Vec<Vec<f64>> = wave
                    .par_chunks(256)
                    .map(|chunk| {
                        let mut acc = vec![0.0f64; dim];
                        accumulate_chunk(chunk, &mut acc);
                        acc
                    })
                    .collect();
                for part in wave_sums {
                    for (dst, src) in sums.iter_mut().zip(part) {
                        *dst += src;
                    }
                }
            }
        }

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return BqBuild::Cancelled;
        }
        if ineligible.load(Ordering::Relaxed) {
            return BqBuild::Ineligible;
        }

        let inv_n = 1.0 / (n as f64);
        let mut means = Vec::with_capacity(dim);
        for s in sums {
            let m = (s * inv_n) as f32;
            if !m.is_finite() {
                return BqBuild::Ineligible;
            }
            means.push(m);
        }

        // Pass 2: pack centered sign bits into `u64` words.
        let mut codes = vec![0u64; total_words];
        codes
            .par_chunks_mut(words)
            .zip(node_rows.par_iter())
            .enumerate()
            .for_each(|(idx, (out, &r))| {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if idx & 63 == 0 && cancel() {
                    cancelled.store(true, Ordering::Relaxed);
                    return;
                }
                let row = seg.row(r as usize);
                if metric == Metric::Cosine {
                    let inv_norm = 1.0 / (seg.norms[r as usize] as f64);
                    pack_sign_bits_scaled(row, inv_norm, &means, out);
                } else {
                    pack_sign_bits(row, &means, out);
                }
            });

        if cancelled.load(Ordering::Relaxed) || cancel() {
            return BqBuild::Cancelled;
        }

        BqBuild::Ready(BqTable {
            dim,
            words,
            nodes: n,
            metric,
            means: Slice::Owned(means),
            codes: Slice::Owned(codes),
            sq8: None,
        })
    }

    /// Pack a query vector into `u64` sign-bit words using this table's centering means.
    pub(crate) fn prepare_query(&self, query: &[f32], qnorm: f32) -> Option<BqQuery> {
        if query.len() != self.dim || query.iter().any(|x| !x.is_finite()) {
            return None;
        }
        let mut words = vec![0u64; self.words];
        if self.metric == Metric::Cosine {
            let nm = qnorm as f64;
            if nm == 0.0 || !nm.is_finite() {
                return None;
            }
            pack_sign_bits_scaled(query, 1.0 / nm, &self.means, &mut words);
        } else {
            pack_sign_bits(query, &self.means, &mut words);
        }
        Some(BqQuery { words })
    }

    #[inline]
    fn row(&self, x: u32) -> &[u64] {
        let start = x as usize * self.words;
        &self.codes[start..start + self.words]
    }

    /// Hamming distance between node `x` and prepared query `q` (lower is nearer).
    #[inline]
    pub(crate) fn dist(&self, x: u32, q: &BqQuery) -> f32 {
        hamming_u64(self.row(x), &q.words) as f32
    }

    /// Streaming zero-allocation Hamming distance between an unquantized `f32` live-layer
    /// vector `v` and prepared query `q`, using this table's centering `means` so frozen
    /// and live nodes compete on the exact same `[0..=dim]` Hamming scale during HNSW
    /// traversal.
    #[inline]
    pub(crate) fn dist_f32(&self, v: &[f32], v_norm: f32, q: &BqQuery) -> f32 {
        if v.len() != self.dim {
            return f32::INFINITY;
        }
        let inv_norm = if self.metric == Metric::Cosine {
            let nm = v_norm as f64;
            if nm == 0.0 || !nm.is_finite() {
                return f32::INFINITY;
            }
            1.0 / nm
        } else {
            1.0
        };
        let mut sum = 0u32;
        if self.metric == Metric::Cosine {
            for (w_idx, (vc, mc)) in v.chunks(64).zip(self.means.chunks(64)).enumerate() {
                let mut word = 0u64;
                for (bit, (&x, &m)) in vc.iter().zip(mc).enumerate() {
                    if !x.is_finite() {
                        return f32::INFINITY;
                    }
                    if ((x as f64) * inv_norm) >= (m as f64) {
                        word |= 1u64 << bit;
                    }
                }
                sum += (word ^ q.words[w_idx]).count_ones();
            }
        } else {
            for (w_idx, (vc, mc)) in v.chunks(64).zip(self.means.chunks(64)).enumerate() {
                let mut word = 0u64;
                for (bit, (&x, &m)) in vc.iter().zip(mc).enumerate() {
                    if !x.is_finite() {
                        return f32::INFINITY;
                    }
                    if x >= m {
                        word |= 1u64 << bit;
                    }
                }
                sum += (word ^ q.words[w_idx]).count_ones();
            }
        }
        sum as f32
    }

    /// Prefetch node `x`'s packed bit words into L1 cache.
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

    /// Flat Hamming top-`rerank_k` candidate selection (useful for direct recall evaluation).
    #[cfg(test)]
    pub(crate) fn flat_candidates(&self, q: &BqQuery, rerank_k: usize) -> Vec<(u32, u32)> {
        let mut cands: Vec<(u32, u32)> = (0..self.nodes as u32)
            .map(|x| (hamming_u64(self.row(x), &q.words), x))
            .collect();
        if rerank_k < cands.len() {
            cands.select_nth_unstable(rerank_k);
            cands.truncate(rerank_k);
        }
        cands.sort_unstable();
        cands
    }
}

/// Pack `v[d] >= means[d]` into bit `(d & 63)` of `out[d >> 6]`.
#[inline]
fn pack_sign_bits(v: &[f32], means: &[f32], out: &mut [u64]) {
    for (w_idx, (vc, mc)) in v.chunks(64).zip(means.chunks(64)).enumerate() {
        let mut word = 0u64;
        for (bit, (&x, &m)) in vc.iter().zip(mc).enumerate() {
            if x >= m {
                word |= 1u64 << bit;
            }
        }
        out[w_idx] = word;
    }
}

/// Pack `(v[d] * inv_norm) >= means[d]` into bit `(d & 63)` of `out[d >> 6]`.
#[inline]
fn pack_sign_bits_scaled(v: &[f32], inv_norm: f64, means: &[f32], out: &mut [u64]) {
    for (w_idx, (vc, mc)) in v.chunks(64).zip(means.chunks(64)).enumerate() {
        let mut word = 0u64;
        for (bit, (&x, &m)) in vc.iter().zip(mc).enumerate() {
            if ((x as f64) * inv_norm) >= (m as f64) {
                word |= 1u64 << bit;
            }
        }
        out[w_idx] = word;
    }
}

/// Exact Hamming distance over `u64` words using 4-way unrolled POPCNT (`count_ones`).
#[inline]
pub(crate) fn hamming_u64(a: &[u64], b: &[u64]) -> u32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut acc0 = 0u32;
    let mut acc1 = 0u32;
    let mut acc2 = 0u32;
    let mut acc3 = 0u32;
    let mut i = 0;
    while i + 4 <= n {
        acc0 += (a[i] ^ b[i]).count_ones();
        acc1 += (a[i + 1] ^ b[i + 1]).count_ones();
        acc2 += (a[i + 2] ^ b[i + 2]).count_ones();
        acc3 += (a[i + 3] ^ b[i + 3]).count_ones();
        i += 4;
    }
    let mut sum = (acc0 + acc1) + (acc2 + acc3);
    while i < n {
        sum += (a[i] ^ b[i]).count_ones();
        i += 1;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::{norm, score};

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
    fn hamming_popcnt_exact_across_word_counts() {
        for len in [0, 1, 2, 3, 4, 5, 7, 8, 9, 16, 33] {
            let a: Vec<u64> = (0..len)
                .map(|i| (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                .collect();
            let b: Vec<u64> = (0..len)
                .map(|i| (i as u64 + 7).wrapping_mul(0xbf58_476d_1ce4_e5b9))
                .collect();
            let expected: u32 = a.iter().zip(&b).map(|(x, y)| (x ^ y).count_ones()).sum();
            assert_eq!(hamming_u64(&a, &b), expected, "len={len}");
        }
    }

    #[test]
    fn bq_recall_with_f32_and_sq8_rescoring_on_clustered_data() {
        let dim = 256;
        let n = 2_000;
        let n_queries = 40;
        let mut z = 2_026_001u64;
        let clusters = 25;
        let centres: Vec<Vec<f32>> = (0..clusters)
            .map(|_| (0..dim).map(|_| splitmix_f32(&mut z) * 2.0 - 1.0).collect())
            .collect();
        let mut vecs = Vec::with_capacity(n + n_queries);
        for _ in 0..(n + n_queries) {
            let c = (splitmix_f32(&mut z) * clusters as f32) as usize % clusters;
            let v: Vec<f32> = centres[c]
                .iter()
                .map(|x| x + (splitmix_f32(&mut z) - 0.5) * 0.6)
                .collect();
            vecs.push(v);
        }
        let (data, queries) = vecs.split_at(n);
        let seg = make_segment(data);
        let nodes: Vec<u32> = (0..n as u32).collect();

        let mut bq = match BqTable::build(&seg, &nodes, Metric::Cosine, &|| false) {
            BqBuild::Ready(t) => t,
            _ => panic!("expected BqBuild::Ready"),
        };
        assert_eq!(bq.words(), 4);
        assert_eq!(bq.bytes(), BqTable::estimated_bytes(n, dim).unwrap());

        let sq8 = match Sq8Table::build(&seg, &nodes, Metric::Cosine, &|| false) {
            super::super::quant::Sq8Build::Ready(t) => Arc::new(t),
            _ => panic!("expected Sq8Build::Ready"),
        };
        bq.set_sq8(Some(sq8));

        let k = 10;
        let rerank_k = 128;
        let mut recall_f32_sum = 0.0;
        let mut recall_sq8_sum = 0.0;
        for q in queries {
            let qn = norm(q);
            let mut exact: Vec<(f32, u32)> = (0..n as u32)
                .map(|i| {
                    let s = score(
                        Metric::Cosine,
                        q,
                        qn,
                        seg.row(i as usize),
                        seg.norms[i as usize],
                    )
                    .unwrap();
                    (s, i)
                })
                .collect();
            exact.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            exact.truncate(k);

            let bq_q = bq.prepare_query(q, qn).unwrap();
            let cands = bq.flat_candidates(&bq_q, rerank_k);

            // Direct BQ -> f32 rescore
            let mut rescored_f32: Vec<(f32, u32)> = cands
                .iter()
                .map(|&(_, idx)| {
                    let s = score(
                        Metric::Cosine,
                        q,
                        qn,
                        seg.row(idx as usize),
                        seg.norms[idx as usize],
                    )
                    .unwrap();
                    (s, idx)
                })
                .collect();
            rescored_f32.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            rescored_f32.truncate(k);
            let hits_f32 = rescored_f32
                .iter()
                .filter(|g| exact.iter().any(|e| e.1 == g.1))
                .count();
            recall_f32_sum += hits_f32 as f64 / k as f64;

            // Two-stage BQ -> SQ8 -> f32 rescore
            let sq8_tbl = bq.sq8().unwrap();
            let sq8_q = sq8_tbl.prepare_query(q, qn).unwrap();
            let mut sq8_stage: Vec<(f32, u32)> = cands
                .iter()
                .map(|&(_, idx)| (sq8_tbl.dist(idx, &sq8_q), idx))
                .collect();
            sq8_stage.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            sq8_stage.truncate(k * 2);
            let mut rescored_sq8: Vec<(f32, u32)> = sq8_stage
                .iter()
                .map(|&(_, idx)| {
                    let s = score(
                        Metric::Cosine,
                        q,
                        qn,
                        seg.row(idx as usize),
                        seg.norms[idx as usize],
                    )
                    .unwrap();
                    (s, idx)
                })
                .collect();
            rescored_sq8.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            rescored_sq8.truncate(k);
            let hits_sq8 = rescored_sq8
                .iter()
                .filter(|g| exact.iter().any(|e| e.1 == g.1))
                .count();
            recall_sq8_sum += hits_sq8 as f64 / k as f64;
        }
        let recall_f32 = recall_f32_sum / n_queries as f64;
        let recall_sq8 = recall_sq8_sum / n_queries as f64;
        eprintln!(
            "[bq 2k x {dim}D rerank_k={rerank_k}] recall@10 f32_rescore={recall_f32:.4} sq8_rescore={recall_sq8:.4}"
        );
        assert!(recall_f32 >= 0.90, "BQ+f32 recall@10={recall_f32:.4}");
        assert!(recall_sq8 >= 0.90, "BQ+SQ8+f32 recall@10={recall_sq8:.4}");
    }

    #[test]
    fn bq_cancellation_and_mapped_validation() {
        let vecs: Vec<Vec<f32>> = (0..512)
            .map(|i| (0..64).map(|d| ((i + d) as f32).sin()).collect())
            .collect();
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..512).collect();
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let res = BqTable::build(&seg, &nodes, Metric::Cosine, &|| {
            polls.fetch_add(1, Ordering::Relaxed) >= 1
        });
        assert!(matches!(res, BqBuild::Cancelled));

        // Invalid mapped inputs are cleanly rejected.
        assert!(
            BqTable::from_mapped(
                64,
                1,
                2, // wrong words (expected 1)
                Metric::Cosine,
                Slice::Owned(vec![0.0; 64]),
                Slice::Owned(vec![0u64; 2]),
            )
            .is_none()
        );
        assert!(
            BqTable::from_mapped(
                64,
                1,
                1,
                Metric::Cosine,
                Slice::Owned(vec![f32::NAN; 64]),
                Slice::Owned(vec![0u64; 1]),
            )
            .is_none()
        );
        // Non-zero padding bits beyond `dim % 64` are rejected.
        assert!(
            BqTable::from_mapped(
                65,
                1,
                2,
                Metric::Cosine,
                Slice::Owned(vec![0.0; 65]),
                Slice::Owned(vec![0u64, 1u64 << 1]), // bit 1 is padding for dim=65
            )
            .is_none()
        );
        assert!(
            BqTable::from_mapped(
                65,
                1,
                2,
                Metric::Cosine,
                Slice::Owned(vec![0.0; 65]),
                Slice::Owned(vec![u64::MAX, 1u64]), // only bit 0 is valid for dim=65
            )
            .is_some()
        );
    }

    #[test]
    fn bq_dist_f32_matches_packed_and_mean_reduction_is_thread_deterministic() {
        let dim = 130;
        let n = 1_024usize;
        // Mix large opposite magnitudes with small boundary residuals so regrouped
        // floating-point reductions would drift across thread counts.
        let mut vecs = Vec::with_capacity(n);
        for i in 0..n {
            let mut v = vec![0.0f32; dim];
            for (d, slot) in v.iter_mut().enumerate() {
                let big = match (i + d) % 3 {
                    0 => 1.0e7f32,
                    1 => -1.0e7f32,
                    _ => 0.0f32,
                };
                let tiny = (((i * 17 + d * 31) % 7) as f32 - 3.0) * 1.0e-3;
                *slot = big + tiny;
            }
            vecs.push(v);
        }
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..n as u32).collect();

        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let pool4 = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        for metric in [Metric::Cosine, Metric::Euclidean, Metric::Dot] {
            let bq1 = pool1.install(|| match BqTable::build(&seg, &nodes, metric, &|| false) {
                BqBuild::Ready(t) => t,
                _ => panic!("expected Ready"),
            });
            let bq4 = pool4.install(|| match BqTable::build(&seg, &nodes, metric, &|| false) {
                BqBuild::Ready(t) => t,
                _ => panic!("expected Ready"),
            });
            let m1: Vec<u32> = bq1.means_slice().iter().map(|x| x.to_bits()).collect();
            let m4: Vec<u32> = bq4.means_slice().iter().map(|x| x.to_bits()).collect();
            assert_eq!(
                m1, m4,
                "means must be bit-identical across thread counts ({metric:?})"
            );
            assert_eq!(
                bq1.codes_slice(),
                bq4.codes_slice(),
                "codes must be bit-identical across thread counts ({metric:?})"
            );

            let q = &vecs[7];
            let qn = norm(q);
            let bq_q = bq1.prepare_query(q, qn).unwrap();
            for i in [0u32, 1, 17, 511, 1023] {
                let packed = bq1.dist(i, &bq_q);
                let live = bq1.dist_f32(seg.row(i as usize), seg.norms[i as usize], &bq_q);
                assert_eq!(
                    packed, live,
                    "live streaming Hamming must match packed ({metric:?})"
                );
            }
        }
    }

    #[test]
    fn bq_build_peak_accounts_for_mean_reduction_scratch_on_high_dim_small_n() {
        let dim = 16_384usize;
        let n = 16usize;
        let final_est = BqTable::estimated_bytes(n, dim).unwrap();
        let peak_est = BqTable::build_peak_bytes(n, dim).unwrap();
        let sums_plus_means = (dim as u64) * (size_of::<f64>() + size_of::<f32>()) as u64;
        assert!(
            peak_est >= sums_plus_means && peak_est > final_est,
            "BQ peak ({peak_est}) must cover f64 sums + f32 means ({sums_plus_means}) > final ({final_est})"
        );

        let vecs: Vec<Vec<f32>> = (0..n)
            .map(|i| {
                (0..dim)
                    .map(|d| if (i + d) % 2 == 0 { 1.0 } else { -1.0 })
                    .collect()
            })
            .collect();
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..n as u32).collect();
        // Budget between final_est and peak_est must decline cleanly in QuantTable::build.
        let mid_budget = final_est + (peak_est - final_est) / 2;
        assert!(matches!(
            super::super::quant::QuantTable::build(
                super::super::config::Quantization::bq(Some(32), false),
                &seg,
                &nodes,
                Metric::Cosine,
                0,
                mid_budget,
                &|| false,
                &|_| Ok(()),
            ),
            super::super::quant::QuantBuild::None
        ));
        assert!(matches!(
            super::super::quant::QuantTable::build(
                super::super::config::Quantization::bq(Some(32), false),
                &seg,
                &nodes,
                Metric::Cosine,
                0,
                peak_est,
                &|| false,
                &|_| Ok(()),
            ),
            super::super::quant::QuantBuild::Ready(_)
        ));
    }

    #[test]
    fn bq_multi_wave_ineligible_returns_ineligible_not_cancelled() {
        // 513 rows = 3 chunks of 256, forcing multiple waves on both 1-thread and 2-thread pools.
        // Row 0 has finite components whose f32 norm overflows to +inf under Cosine.
        let n = 513usize;
        let mut vecs: Vec<Vec<f32>> = (0..n)
            .map(|i| vec![1.0, (i as f32) * 0.01, 0.2, 0.3])
            .collect();
        vecs[0] = vec![1e20, 1e20, 1e20, 1e20];
        let seg = make_segment(&vecs);
        let nodes: Vec<u32> = (0..n as u32).collect();

        for threads in [1usize, 2] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let res = pool.install(|| BqTable::build(&seg, &nodes, Metric::Cosine, &|| false));
            assert!(
                matches!(res, BqBuild::Ineligible),
                "expected BqBuild::Ineligible across multiple waves with {threads} thread(s)"
            );
        }
    }
}
