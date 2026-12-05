//! node2vec embeddings (spec F14 §4; Grover and Leskovec, KDD 2016).
//!
//! Biased second-order random walks feed a skip-gram model with negative sampling. A walk
//! at node `v` that came from `t` picks a neighbour `x` with probability proportional to
//! the edge weight times `1/p` when `x` is `t`, `1` when `x` is a neighbour of `t`, and
//! `1/q` otherwise.
//!
//! Walk transitions use $O(1)$ acceptance-rejection sampling (unweighted uniform proposals
//! or a precomputed per-node Vose alias table for weighted graphs) with a bounded fallback
//! to an exact single-pass weighted reservoir scan for extreme bias factors. Negative
//! sampling uses a Vose alias table ($O(1)$ per sample), and skip-gram updates use a
//! precomputed interpolated sigmoid table with SIMD dot/AXPY kernels.
//!
//! [`run`] and [`run_view`] execute sequentially in a fixed order, so a given graph,
//! parameters and seed produce bit-for-bit identical embeddings. [`run_parallel`] and
//! [`run_view_parallel`] share the exact sequential path when `par.threads() <= 1`, and
//! run parallel skip-gram SGD guarded by cache-line-padded row stripe locks across `par`
//! threads when `par.threads() > 1`: each walk and negative-sample stream stays
//! deterministic per `(seed, walk)`, while concurrent updates to shared nodes can
//! interleave across threads and vary slightly between multi-threaded runs.

use super::{CHECK_EVERY, Control, Graph, Par, Rng, bad};
use crate::Result;
use std::cell::UnsafeCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
mod probe {
    use std::{cell::RefCell, rc::Rc};

    #[derive(Clone, Copy, Debug)]
    pub(super) enum Point {
        Work(&'static str),
        Allocation(&'static str, usize),
        Reserved(&'static str, usize),
    }
    type Callback = Rc<dyn Fn(Point)>;
    thread_local! {
        static HOOK: RefCell<Option<Callback>> = const { RefCell::new(None) };
        static FAIL: RefCell<Option<&'static str>> = const { RefCell::new(None) };
    }
    pub(super) struct Failure(Option<&'static str>);
    pub(super) fn fail(name: &'static str) -> Failure {
        Failure(FAIL.with(|f| f.replace(Some(name))))
    }
    impl Drop for Failure {
        fn drop(&mut self) {
            FAIL.with(|f| *f.borrow_mut() = self.0.take());
        }
    }
    pub(super) fn allocation_fails(name: &'static str) -> bool {
        FAIL.with(|f| *f.borrow() == Some(name))
    }
    pub(super) struct Scope(Option<Callback>);
    pub(super) fn install(f: impl Fn(Point) + 'static) -> Scope {
        Scope(HOOK.with(|h| h.replace(Some(Rc::new(f)))))
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            HOOK.with(|h| *h.borrow_mut() = self.0.take());
        }
    }
    pub(super) fn at(point: Point) {
        let hook = HOOK.with(|h| h.borrow().clone());
        if let Some(hook) = hook {
            hook(point);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub dimension: usize,
    pub walk_length: usize,
    pub walks_per_node: usize,
    pub window: usize,
    /// p: the weight of returning to the previous node is `1 / return_factor`
    pub return_factor: f64,
    /// q: the weight of moving away is `1 / in_out_factor`
    pub in_out_factor: f64,
    pub negative_samples: usize,
    pub epochs: usize,
    pub learning_rate: f64,
    pub seed: u64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            dimension: 128,
            walk_length: 80,
            walks_per_node: 10,
            window: 10,
            return_factor: 1.0,
            in_out_factor: 1.0,
            negative_samples: 5,
            epochs: 1,
            learning_rate: 0.025,
            seed: 0,
        }
    }
}

const SIGMOID_MAX: f32 = 8.0;
const SIGMOID_TABLE_SIZE: usize = 1024;
const SIGMOID_SCALE: f32 = SIGMOID_TABLE_SIZE as f32 / (2.0 * SIGMOID_MAX);

static SIGMOID_TABLE: LazyLock<[f32; SIGMOID_TABLE_SIZE + 1]> = LazyLock::new(|| {
    let mut table = [0.0f32; SIGMOID_TABLE_SIZE + 1];
    for (i, slot) in table.iter_mut().enumerate() {
        let x = -SIGMOID_MAX as f64
            + (i as f64) * (2.0 * SIGMOID_MAX as f64) / SIGMOID_TABLE_SIZE as f64;
        *slot = (1.0 / (1.0 + (-x).exp())) as f32;
    }
    table
});

#[inline]
fn fast_sigmoid(x: f32) -> f32 {
    if x <= -SIGMOID_MAX {
        return 0.0;
    }
    if x >= SIGMOID_MAX {
        return 1.0;
    }
    if x.is_nan() {
        return 0.5;
    }
    let scaled = (x + SIGMOID_MAX) * SIGMOID_SCALE;
    let idx = (scaled as usize).min(SIGMOID_TABLE_SIZE - 1);
    let frac = (scaled - idx as f32).clamp(0.0, 1.0);
    let table = &*SIGMOID_TABLE;
    let a = table[idx];
    a + frac * (table[idx + 1] - a)
}

#[inline]
fn has_avx2_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        static DETECTED: LazyLock<bool> = LazyLock::new(|| {
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
        });
        *DETECTED
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[inline]
fn dot_f32_scalar(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let (ca, ra) = a.as_chunks::<4>();
    let (cb, rb) = b.as_chunks::<4>();
    for (xa, xb) in ca.iter().zip(cb.iter()) {
        s0 += xa[0] * xb[0];
        s1 += xa[1] * xb[1];
        s2 += xa[2] * xb[2];
        s3 += xa[3] * xb[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&x, &y) in ra.iter().zip(rb.iter()) {
        sum += x * y;
    }
    sum
}

#[inline]
fn axpy_pair_f32_scalar(neu1e: &mut [f32], output: &mut [f32], input: &[f32], gr: f32) {
    for ((e, o), &i) in neu1e.iter_mut().zip(output.iter_mut()).zip(input.iter()) {
        *e += gr * *o;
        *o += gr * i;
    }
}

#[inline]
fn add_assign_f32_scalar(dst: &mut [f32], src: &[f32]) {
    for (x, &e) in dst.iter_mut().zip(src.iter()) {
        *x += e;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::*;
    let len = a.len().min(b.len());
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    let mut acc0 = _mm256_setzero_ps();
    let mut acc1 = _mm256_setzero_ps();
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len <= a.len().min(b.len())`, so both 8-float unaligned loads
        // at offsets `i` and `i + 8` stay within `a` and `b`.
        unsafe {
            let va0 = _mm256_loadu_ps(pa.add(i));
            let vb0 = _mm256_loadu_ps(pb.add(i));
            let va1 = _mm256_loadu_ps(pa.add(i + 8));
            let vb1 = _mm256_loadu_ps(pb.add(i + 8));
            acc0 = _mm256_fmadd_ps(va0, vb0, acc0);
            acc1 = _mm256_fmadd_ps(va1, vb1, acc1);
        }
        i += 16;
    }
    acc0 = _mm256_add_ps(acc0, acc1);
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len <= a.len().min(b.len())`, so both 8-float unaligned loads
        // at offset `i` stay within `a` and `b`.
        unsafe {
            let va = _mm256_loadu_ps(pa.add(i));
            let vb = _mm256_loadu_ps(pb.add(i));
            acc0 = _mm256_fmadd_ps(va, vb, acc0);
        }
        i += 8;
    }
    let hi = _mm256_extractf128_ps(acc0, 1);
    let lo = _mm256_castps256_ps128(acc0);
    let s128 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(s128);
    let sums = _mm_add_ps(s128, shuf);
    let shuf2 = _mm_movehl_ps(sums, sums);
    let mut sum = _mm_cvtss_f32(_mm_add_ss(sums, shuf2));
    while i < len {
        sum += a[i] * b[i];
        i += 1;
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn axpy_pair_f32_avx2(neu1e: &mut [f32], output: &mut [f32], input: &[f32], gr: f32) {
    use std::arch::x86_64::*;
    let len = neu1e.len().min(output.len()).min(input.len());
    let pe = neu1e.as_mut_ptr();
    let po = output.as_mut_ptr();
    let pi = input.as_ptr();
    let vgr = _mm256_set1_ps(gr);
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len`, so unaligned 8-float loads and stores at offsets `i` and
        // `i + 8` stay within `neu1e`, `output`, and `input`, which are disjoint borrows.
        unsafe {
            let ve0 = _mm256_loadu_ps(pe.add(i));
            let vo0 = _mm256_loadu_ps(po.add(i));
            let vi0 = _mm256_loadu_ps(pi.add(i));
            let ve1 = _mm256_loadu_ps(pe.add(i + 8));
            let vo1 = _mm256_loadu_ps(po.add(i + 8));
            let vi1 = _mm256_loadu_ps(pi.add(i + 8));
            let ne0 = _mm256_fmadd_ps(vgr, vo0, ve0);
            let no0 = _mm256_fmadd_ps(vgr, vi0, vo0);
            let ne1 = _mm256_fmadd_ps(vgr, vo1, ve1);
            let no1 = _mm256_fmadd_ps(vgr, vi1, vo1);
            _mm256_storeu_ps(pe.add(i), ne0);
            _mm256_storeu_ps(po.add(i), no0);
            _mm256_storeu_ps(pe.add(i + 8), ne1);
            _mm256_storeu_ps(po.add(i + 8), no1);
        }
        i += 16;
    }
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len`, so unaligned 8-float loads and stores at offset `i` stay
        // within `neu1e`, `output`, and `input`, which are disjoint borrows.
        unsafe {
            let ve = _mm256_loadu_ps(pe.add(i));
            let vo = _mm256_loadu_ps(po.add(i));
            let vi = _mm256_loadu_ps(pi.add(i));
            let ne = _mm256_fmadd_ps(vgr, vo, ve);
            let no = _mm256_fmadd_ps(vgr, vi, vo);
            _mm256_storeu_ps(pe.add(i), ne);
            _mm256_storeu_ps(po.add(i), no);
        }
        i += 8;
    }
    while i < len {
        let o = output[i];
        neu1e[i] += gr * o;
        output[i] = o + gr * input[i];
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn add_assign_f32_avx2(dst: &mut [f32], src: &[f32]) {
    use std::arch::x86_64::*;
    let len = dst.len().min(src.len());
    let pd = dst.as_mut_ptr();
    let ps = src.as_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len <= dst.len().min(src.len())`, so unaligned 8-float loads and
        // stores at offsets `i` and `i + 8` stay within `dst` and `src`.
        unsafe {
            let vd0 = _mm256_loadu_ps(pd.add(i));
            let vs0 = _mm256_loadu_ps(ps.add(i));
            let vd1 = _mm256_loadu_ps(pd.add(i + 8));
            let vs1 = _mm256_loadu_ps(ps.add(i + 8));
            _mm256_storeu_ps(pd.add(i), _mm256_add_ps(vd0, vs0));
            _mm256_storeu_ps(pd.add(i + 8), _mm256_add_ps(vd1, vs1));
        }
        i += 16;
    }
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len <= dst.len().min(src.len())`, so unaligned 8-float loads and
        // stores at offset `i` stay within `dst` and `src`.
        unsafe {
            let vd = _mm256_loadu_ps(pd.add(i));
            let vs = _mm256_loadu_ps(ps.add(i));
            _mm256_storeu_ps(pd.add(i), _mm256_add_ps(vd, vs));
        }
        i += 8;
    }
    while i < len {
        dst[i] += src[i];
        i += 1;
    }
}

#[inline]
fn dot_f32(a: &[f32], b: &[f32], avx2: bool) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if avx2 && a.len() >= 8 {
        // SAFETY: `avx2` is set only when `is_x86_feature_detected!("avx2")` and `"fma"` hold.
        return unsafe { dot_f32_avx2(a, b) };
    }
    let _ = avx2;
    dot_f32_scalar(a, b)
}

#[inline]
fn axpy_pair_f32(neu1e: &mut [f32], output: &mut [f32], input: &[f32], gr: f32, avx2: bool) {
    #[cfg(target_arch = "x86_64")]
    if avx2 && neu1e.len() >= 8 {
        // SAFETY: `avx2` is set only when `is_x86_feature_detected!("avx2")` and `"fma"` hold.
        unsafe { axpy_pair_f32_avx2(neu1e, output, input, gr) };
        return;
    }
    let _ = avx2;
    axpy_pair_f32_scalar(neu1e, output, input, gr);
}

#[inline]
fn add_assign_f32(dst: &mut [f32], src: &[f32], avx2: bool) {
    #[cfg(target_arch = "x86_64")]
    if avx2 && dst.len() >= 8 {
        // SAFETY: `avx2` is set only when `is_x86_feature_detected!("avx2")` and `"fma"` hold.
        unsafe { add_assign_f32_avx2(dst, src) };
        return;
    }
    let _ = avx2;
    add_assign_f32_scalar(dst, src);
}

// One shared countdown bounds work across all loops, including initialization and
// branches that skip training. Binary searches are bounded by usize::BITS comparisons
// and count as one operation. Checks do not draw random numbers or reorder arithmetic.
struct Work<'a> {
    ctl: &'a Control,
    stop: Option<&'a AtomicBool>,
    stopped: bool,
    left: usize,
}

impl<'a> Work<'a> {
    fn new(ctl: &'a Control) -> Result<Self> {
        ctl.check()?;
        Ok(Self {
            ctl,
            stop: None,
            stopped: false,
            left: CHECK_EVERY,
        })
    }

    fn with_stop(ctl: &'a Control, stop: &'a AtomicBool) -> Result<Self> {
        ctl.check()?;
        Ok(Self {
            ctl,
            stop: Some(stop),
            stopped: false,
            left: CHECK_EVERY,
        })
    }

    #[inline]
    fn check(&mut self) -> Result<()> {
        self.ctl.check()?;
        if let Some(stop) = self.stop
            && stop.load(Ordering::Acquire)
        {
            self.stopped = true;
            return Err(crate::Error::Cancelled);
        }
        self.left = CHECK_EVERY;
        Ok(())
    }

    #[inline]
    fn tick(&mut self, _phase: &'static str) -> Result<()> {
        #[cfg(test)]
        probe::at(probe::Point::Work(_phase));
        self.left -= 1;
        if self.left == 0 {
            self.check()?;
        }
        Ok(())
    }

    /// Count `units` operations of one vector loop at once, so the loop itself has no
    /// check in it.
    #[inline]
    fn tick_n(&mut self, units: usize, _phase: &'static str) -> Result<()> {
        #[cfg(test)]
        probe::at(probe::Point::Work(_phase));
        if units >= self.left {
            self.check()?;
        } else {
            self.left -= units;
        }
        Ok(())
    }
}

fn bytes<T>(capacity: usize) -> Result<u64> {
    capacity
        .checked_mul(std::mem::size_of::<T>())
        .filter(|&n| n <= isize::MAX as usize)
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| bad("node2vec", "buffer capacity overflows"))
}

struct Charge<'a> {
    ctl: &'a Control,
    bytes: u64,
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.ctl.release(self.bytes);
    }
}

// These buffers start empty and never grow after try_reserve_exact. With the pinned
// Rust Global allocator, reserve_exact retains precisely the requested capacity. The
// charge precedes allocation; this accounts for Vec capacity, not allocator overhead.
// Field order frees the Vec before releasing its reservation on every exit.
struct Buffer<'a, T> {
    values: Vec<T>,
    charge: Charge<'a>,
}

impl<'a, T> Buffer<'a, T> {
    fn new(_name: &'static str, capacity: usize, ctl: &'a Control) -> Result<Self> {
        ctl.check()?;
        let bytes = bytes::<T>(capacity)?;
        ctl.charge(bytes)?;
        let charge = Charge { ctl, bytes };
        #[cfg(test)]
        probe::at(probe::Point::Allocation(_name, capacity));
        // Test-only allocation-error adapter; it never attempts a large allocation.
        #[cfg(test)]
        if probe::allocation_fails(_name) {
            return Err(bad("node2vec", "injected allocation failure"));
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(capacity)
            .map_err(|e| bad("node2vec", format!("buffer allocation failed: {e}")))?;
        if std::mem::size_of::<T>() != 0 && values.capacity() != capacity {
            return Err(bad(
                "node2vec",
                "allocator returned an unsupported capacity",
            ));
        }
        #[cfg(test)]
        probe::at(probe::Point::Reserved(_name, values.capacity()));
        Ok(Self { values, charge })
    }

    fn push(&mut self, value: T) -> Result<()> {
        if self.values.len() == self.values.capacity() {
            return Err(bad("node2vec", "fixed buffer capacity exceeded"));
        }
        self.values.push(value);
        Ok(())
    }

    fn clear(&mut self) {
        self.values.clear();
    }

    fn filled(mut self, value: T, work: &mut Work<'_>, phase: &'static str) -> Result<Self>
    where
        T: Copy,
    {
        while self.values.len() < self.values.capacity() {
            work.tick(phase)?;
            self.push(value)?;
        }
        Ok(self)
    }

    fn into_output(mut self) -> Vec<T> {
        let values = std::mem::take(&mut self.values);
        // The call's Control keeps the returned output charged, as for other native
        // result Vecs. Only temporary owners release their reservations here.
        self.charge.bytes = 0;
        values
    }
}

impl<T> std::ops::Deref for Buffer<'_, T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.values
    }
}
impl<T> std::ops::DerefMut for Buffer<'_, T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.values
    }
}

/// Convert a Bernoulli probability `p` into a 64-bit coin threshold in `0..=2^64`,
/// quantized to `floor(p * 2^64) / 2^64`.
///
/// Returns `1u128 << 64` for `p >= 1.0` (unconditionally accept), and `0` for
/// `p <= 0.0`, `p.is_nan()`, or `0 < p < 2^-64` (unconditionally reject, including
/// on a zero raw draw).
#[inline]
fn prob_threshold_u128(p: f64) -> u128 {
    if p >= 1.0 {
        return 1u128 << 64;
    }
    if p <= 0.0 || p.is_nan() {
        return 0;
    }
    // `2^64` is exact in `f64`, so `p * 2^64` shifts only the exponent with no mantissa rounding.
    const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;
    let scaled = p * TWO_POW_64;
    if scaled >= TWO_POW_64 {
        1u128 << 64
    } else {
        scaled as u64 as u128
    }
}

/// Bernoulli(`p`) coin flip using a single 64-bit SplitMix64 draw, quantized to the
/// 64-bit uniform grid `floor(p * 2^64) / 2^64`.
///
/// Supported positive probability range is `[2^-64, 1.0]`: every `p >= 2^-64` maps to a
/// non-zero threshold (`>= 1`) and is reachable under [`Rng`], while off-grid values round
/// down to the nearest multiple of `2^-64` and positive probabilities below `2^-64` map to
/// `0` and never accept (even on a zero raw draw).
#[inline]
fn flip_prob(rng: &mut Rng, p: f64) -> bool {
    let thresh = prob_threshold_u128(p);
    if thresh == 0 {
        return false;
    }
    if thresh == (1u128 << 64) {
        return true;
    }
    (rng.next_u64() as u128) < thresh
}

/// Return `true` with probability `item_w / (old_sum + item_w)` without losing precision
/// when one summand dominates the other (`1.0 - eps` rounding to `1.0`).
#[inline]
fn reservoir_replace(rng: &mut Rng, old_sum: f64, item_w: f64) -> bool {
    if old_sum <= 0.0 {
        return true;
    }
    let new_sum = old_sum + item_w;
    if item_w <= old_sum {
        flip_prob(rng, item_w / new_sum)
    } else {
        !flip_prob(rng, old_sum / new_sum)
    }
}

/// Test whether a stratified column residue `frac` (stepped by `k` from `frac_min(j) in 0..k`)
/// accepts under a 64-bit threshold `thresh in 0..=2^64`.
///
/// Equivalent to `(frac - frac % k) < thresh`, giving `ceil(thresh / k)` accepting 64-bit
/// states in every column `j in 0..k`:
/// - `thresh == 0` never accepts (even when `frac == 0`).
/// - `thresh == 2^64` always accepts.
/// - Every `thresh >= 1` has at least one accepting state in every column `j` for any `k`,
///   with absolute probability error strictly below `2^-64`.
#[inline]
fn residue_accepts(frac: u64, k: usize, thresh: u128) -> bool {
    if thresh == 0 {
        return false;
    }
    let f = frac as u128;
    if f < thresh {
        return true;
    }
    let ku = k as u128;
    if f >= thresh + ku {
        return false;
    }
    ((frac - (frac % (k as u64))) as u128) < thresh
}

/// Test whether a stratified sub-interval residue `r in [0, width)` accepts under a 64-bit
/// threshold `thresh in 0..=2^64`, i.e. `r / width < thresh / 2^64` without overflow.
#[inline]
fn subinterval_accepts(r: u128, width: u128, thresh: u128) -> bool {
    if thresh == 0 {
        return false;
    }
    if thresh == (1u128 << 64) {
        return true;
    }
    (r << 64) < width * thresh
}

/// Sample one index from a non-empty Vose alias slice using a single 64-bit SplitMix64 draw.
///
/// Computes `prod = (rng.next_u64() as u128) * (len as u128)`, selecting column
/// `j = (prod >> 64) as usize` and testing its column-aligned residue
/// `u_shifted = frac - (frac % len)` against `prob_threshold_u128(prob[j])` via
/// [`residue_accepts`]. Every column `j in 0..len` with `prob[j] >= 2^-64` (`thresh >= 1`)
/// has `ceil(thresh / len) >= 1` accepting 64-bit states across [`Rng`], while values below
/// `2^-64` map to `0` and never accept.
#[inline]
fn sample_alias_column(prob: &[f64], alias: &[u32], rng: &mut Rng) -> usize {
    let len = prob.len();
    debug_assert!(len > 0 && alias.len() == len);
    if len == 1 {
        return 0;
    }
    let prod = (rng.next_u64() as u128) * (len as u128);
    let j = (prod >> 64) as usize;
    let frac = prod as u64;
    if residue_accepts(frac, len, prob_threshold_u128(prob[j])) {
        j
    } else {
        alias[j] as usize
    }
}

/// Draw one weighted edge proposal `(j, r, width)` from a single 64-bit SplitMix64 value,
/// where `r in [0, width)` is the column-aligned residue (stepped by `k`) conditioned on
/// the chosen alias branch so second-order bias acceptance stays decorrelated from the
/// column selection and reachable for every non-zero threshold `>= 1`.
#[inline]
fn sample_weighted_proposal(
    ea: &EdgeAlias<'_>,
    start: usize,
    k: usize,
    rng: &mut Rng,
) -> (usize, u128, u128) {
    let prod = (rng.next_u64() as u128) * (k as u128);
    let j_col = (prod >> 64) as usize;
    let frac = prod as u64;
    let u_shifted = (frac - (frac % (k as u64))) as u128;
    let idx = start + j_col;
    let alias_t = prob_threshold_u128(ea.prob[idx]);
    if u_shifted < alias_t {
        (j_col, u_shifted, alias_t)
    } else {
        let ku = k as u128;
        let first_alias = alias_t.next_multiple_of(ku);
        debug_assert!(u_shifted >= first_alias && first_alias < (1u128 << 64));
        (
            ea.alias[idx] as usize,
            u_shifted - first_alias,
            (1u128 << 64) - first_alias,
        )
    }
}

/// Transform raw non-negative weights in `prob[..k]` (with sum `total > 0`) in place into
/// a Vose alias table (`prob[..k]`, `alias[..k]`), using `worklist[..k]` as a dual-ended
/// small/large stack.
fn build_vose_slice(
    prob: &mut [f64],
    worklist: &mut [u32],
    alias: &mut [u32],
    total: f64,
    work: &mut Work<'_>,
    phase: &'static str,
) -> Result<()> {
    let k = prob.len();
    debug_assert_eq!(worklist.len(), k);
    debug_assert_eq!(alias.len(), k);
    if k == 0 {
        return Ok(());
    }
    if k == 1 {
        prob[0] = 1.0;
        alias[0] = 0;
        return Ok(());
    }
    let kf = k as f64;
    let mut s_len = 0usize;
    let mut l_start = k;
    for (i, w) in prob.iter_mut().enumerate() {
        work.tick(phase)?;
        *w = (*w / total) * kf;
        if *w < 1.0 {
            worklist[s_len] = i as u32;
            s_len += 1;
        } else {
            l_start -= 1;
            worklist[l_start] = i as u32;
        }
    }
    while s_len > 0 && l_start < k {
        work.tick(phase)?;
        s_len -= 1;
        let s = worklist[s_len] as usize;
        let l = worklist[l_start] as usize;
        l_start += 1;
        let ps = prob[s].clamp(0.0, 1.0);
        prob[s] = ps;
        alias[s] = l as u32;
        let rem = (prob[l] + ps) - 1.0;
        prob[l] = rem;
        if rem < 1.0 {
            worklist[s_len] = l as u32;
            s_len += 1;
        } else {
            l_start -= 1;
            worklist[l_start] = l as u32;
        }
    }
    while l_start < k {
        work.tick(phase)?;
        let l = worklist[l_start] as usize;
        l_start += 1;
        prob[l] = 1.0;
        alias[l] = l as u32;
    }
    while s_len > 0 {
        work.tick(phase)?;
        s_len -= 1;
        let s = worklist[s_len] as usize;
        prob[s] = 1.0;
        alias[s] = s as u32;
    }
    Ok(())
}

/// Vose alias table for O(1) negative sampling over `0..n`.
struct AliasTable<'a> {
    prob: Buffer<'a, f64>,
    alias: Buffer<'a, u32>,
}

impl<'a> AliasTable<'a> {
    fn build_noise(
        g: super::graph::GraphView<'_>,
        ctl: &'a Control,
        work: &mut Work<'_>,
    ) -> Result<Self> {
        let n = g.n();
        if n > u32::MAX as usize {
            return Err(bad("node2vec", "node count overflows"));
        }
        // Incoming CSR ownership is the separate graph/transpose accounting contract.
        // Acquire it once and release it immediately after extracting degrees.
        let mut prob = Buffer::new("noise", n, ctl)?;
        let mut total = 0.0f64;
        {
            let incoming = g.inn(ctl)?;
            let inn = &*incoming;
            for u in 0..n as u32 {
                work.tick("noise")?;
                let w = ((g.out.deg(u) + if g.symmetric { 0 } else { inn.deg(u) }) as f64 + 1.0)
                    .powf(0.75);
                total += w;
                prob.push(w)?;
            }
        }
        let mut worklist = Buffer::new("noise-worklist", n, ctl)?.filled(0u32, work, "noise")?;
        let mut alias = Buffer::new("noise-alias", n, ctl)?.filled(0u32, work, "noise")?;
        build_vose_slice(&mut prob, &mut worklist, &mut alias, total, work, "noise")?;
        drop(worklist);
        Ok(Self { prob, alias })
    }

    #[inline]
    fn sample(&self, rng: &mut Rng) -> usize {
        sample_alias_column(&self.prob, &self.alias, rng)
    }
}

/// Maximum bounded rejection trials per second-order walk step before falling back to a
/// single-pass class-stratified reservoir scan.
const BOUNDED_REJECTION_TRIALS: usize = 64;

/// Per-node Vose alias table over outgoing edges of a weighted graph.
struct EdgeAlias<'a> {
    prob: Buffer<'a, f64>,
    alias: Buffer<'a, u32>,
}

impl<'a> EdgeAlias<'a> {
    fn build(
        g: super::graph::GraphView<'_>,
        max_degree: usize,
        ctl: &'a Control,
        work: &mut Work<'_>,
    ) -> Result<Self> {
        let weights = g
            .out
            .w
            .as_deref()
            .expect("EdgeAlias::build requires weighted CSR");
        let m = g.out.nnz();
        let n = g.n();
        let mut prob =
            Buffer::new("edge-alias-prob", m, ctl)?.filled(0.0f64, work, "edge-alias")?;
        let mut alias = Buffer::new("edge-alias-idx", m, ctl)?.filled(0u32, work, "edge-alias")?;
        let mut worklist = Buffer::new("edge-alias-worklist", max_degree, ctl)?;
        for u in 0..n as u32 {
            work.tick("edge-alias")?;
            let range = g.out.range(u);
            let k = range.len();
            if k == 0 {
                continue;
            }
            if k >= u32::MAX as usize {
                return Err(bad("node2vec", "node degree overflows"));
            }
            worklist.clear();
            let mut total = 0.0f64;
            for (dst, &wi) in prob[range.clone()].iter_mut().zip(&weights[range.clone()]) {
                work.tick("edge-alias")?;
                if !wi.is_finite() || wi < 0.0 {
                    return Err(bad(
                        "node2vec",
                        "edge weights must be finite and non-negative",
                    ));
                }
                let w = wi as f64;
                total += w;
                *dst = w;
                worklist.push(0)?;
            }
            if total <= 0.0 {
                prob[range.start] = 0.0;
                alias[range.start] = u32::MAX;
                continue;
            }
            build_vose_slice(
                &mut prob[range.clone()],
                &mut worklist,
                &mut alias[range],
                total,
                work,
                "edge-alias",
            )?;
        }
        drop(worklist);
        Ok(Self { prob, alias })
    }

    #[inline]
    fn row_is_empty(&self, start: usize) -> bool {
        self.alias[start] == u32::MAX
    }

    #[inline]
    fn sample_nonempty(&self, start: usize, len: usize, rng: &mut Rng) -> usize {
        sample_alias_column(
            &self.prob[start..start + len],
            &self.alias[start..start + len],
            rng,
        )
    }
}

/// Normalized second-order bias acceptance thresholds in `0..=2^64`, avoiding reciprocal
/// overflow for arbitrarily small finite `return_factor` (`p`) or `in_out_factor` (`q`).
///
/// The dominant bias class always normalizes to `1.0` (`1u128 << 64`), while any positive
/// factor below the 64-bit proposal coin's precision (`2^-64`, including all subnormals)
/// quantizes to `0` so it cannot spuriously accept on a zero raw draw.
#[derive(Clone, Copy)]
struct Bias {
    return_factor: f64,
    in_out_factor: f64,
    /// `prob_threshold_u128(min(1, p, q) / p)` in `0..=2^64`
    thresh_return: u128,
    /// `prob_threshold_u128(min(1, p, q))` in `0..=2^64`
    thresh_common: u128,
    /// `prob_threshold_u128(min(1, p, q) / q)` in `0..=2^64`
    thresh_out: u128,
    min_non_return_thresh: u128,
    max_non_return_thresh: u128,
    /// True when any bias class normalized below the 64-bit proposal coin floor (`thresh == 0`).
    has_zero_thresh: bool,
    unbiased: bool,
    q_is_one: bool,
}

impl Bias {
    fn new(p: &Params) -> Self {
        let m = p.return_factor.min(p.in_out_factor).min(1.0);
        let norm_return = (m / p.return_factor).clamp(0.0, 1.0);
        let norm_common = m.clamp(0.0, 1.0);
        let norm_out = (m / p.in_out_factor).clamp(0.0, 1.0);
        let thresh_return = prob_threshold_u128(norm_return);
        let thresh_common = prob_threshold_u128(norm_common);
        let thresh_out = prob_threshold_u128(norm_out);
        let has_zero_thresh = thresh_return == 0 || thresh_common == 0 || thresh_out == 0;
        Self {
            return_factor: p.return_factor,
            in_out_factor: p.in_out_factor,
            thresh_return,
            thresh_common,
            thresh_out,
            min_non_return_thresh: thresh_common.min(thresh_out),
            max_non_return_thresh: thresh_common.max(thresh_out),
            has_zero_thresh,
            unbiased: p.return_factor == 1.0 && p.in_out_factor == 1.0,
            q_is_one: p.in_out_factor == 1.0,
        }
    }
}

/// One step of a walk from `cur`, which it reached from `prev` (`None` at the start).
///
/// Uses O(1) acceptance-rejection sampling with 64-bit quantized acceptance thresholds in
/// `0..=2^64` and uniform proposals (unweighted) or Vose alias proposals (weighted).
/// Because the dominant class always has threshold `2^64` and factors below `2^-64` have
/// threshold `0` (cannot spuriously accept on a zero draw), bounded proposals accept
/// immediately whenever the dominant class is present, and fall back after `deg(cur).min(64)`
/// rejections to a single-pass class-stratified reservoir scan normalized strictly over
/// active classes in log-space. For bounded-degree rows (`deg(cur) <= 64`) whenever any
/// bias class has proposal threshold `0`, `step` enters the exact class-stratified scan
/// directly so rejection trials cannot consume the rare fallback path even when a globally
/// dominant class is absent or weights amplify an active class above `2^-64`, while large
/// hubs (`deg(cur) > 64`) keep O(1) bounded rejection.
fn step(
    g: super::graph::GraphView<'_>,
    bias: &Bias,
    edge_alias: Option<&EdgeAlias<'_>>,
    prev: Option<u32>,
    cur: u32,
    rng: &mut Rng,
    work: &mut Work<'_>,
) -> Result<Option<u32>> {
    let range = g.out.range(cur);
    let k = range.len();
    if k == 0 {
        return Ok(None);
    }
    let row = &g.out.adj[range.clone()];
    if let Some(ea) = edge_alias
        && ea.row_is_empty(range.start)
    {
        work.tick("neighbor")?;
        return Ok(None);
    }
    let Some(t) = prev else {
        work.tick("neighbor")?;
        let j = match edge_alias {
            Some(ea) => ea.sample_nonempty(range.start, k, rng),
            None => {
                if k == 1 {
                    0
                } else {
                    rng.below(k)
                }
            }
        };
        return Ok(Some(row[j]));
    };
    if bias.unbiased || k == 1 {
        work.tick("neighbor")?;
        let j = match edge_alias {
            Some(ea) => ea.sample_nonempty(range.start, k, rng),
            None => {
                if k == 1 {
                    0
                } else {
                    rng.below(k)
                }
            }
        };
        return Ok(Some(row[j]));
    }
    if k <= BOUNDED_REJECTION_TRIALS && bias.has_zero_thresh {
        return step_fallback(g, bias, t, cur, row, rng, work);
    }
    let max_trials = k.min(BOUNDED_REJECTION_TRIALS);
    match edge_alias {
        None => {
            for _ in 0..max_trials {
                work.tick("neighbor")?;
                let prod = (rng.next_u64() as u128) * (k as u128);
                let j = (prod >> 64) as usize;
                let frac = prod as u64;
                let x = row[j];
                if x == t {
                    if residue_accepts(frac, k, bias.thresh_return) {
                        return Ok(Some(x));
                    }
                } else if residue_accepts(frac, k, bias.min_non_return_thresh) {
                    return Ok(Some(x));
                } else if residue_accepts(frac, k, bias.max_non_return_thresh) {
                    let alpha = if g.out.has(t, x) {
                        bias.thresh_common
                    } else {
                        bias.thresh_out
                    };
                    if residue_accepts(frac, k, alpha) {
                        return Ok(Some(x));
                    }
                }
            }
        }
        Some(ea) => {
            for _ in 0..max_trials {
                work.tick("neighbor")?;
                let (j, r, width) = sample_weighted_proposal(ea, range.start, k, rng);
                let x = row[j];
                if x == t {
                    if subinterval_accepts(r, width, bias.thresh_return) {
                        return Ok(Some(x));
                    }
                } else if subinterval_accepts(r, width, bias.min_non_return_thresh) {
                    return Ok(Some(x));
                } else if subinterval_accepts(r, width, bias.max_non_return_thresh) {
                    let alpha = if g.out.has(t, x) {
                        bias.thresh_common
                    } else {
                        bias.thresh_out
                    };
                    if subinterval_accepts(r, width, alpha) {
                        return Ok(Some(x));
                    }
                }
            }
        }
    }
    step_fallback(g, bias, t, cur, row, rng, work)
}

/// Exact single-draw fallback for bounded-degree rows (`row.len() <= BOUNDED_REJECTION_TRIALS`).
///
/// Computes each edge's exact weight normalized against the strongest active edge in the row
/// (using direct ratios when finite and positive, falling back to log-space under extreme
/// scale separation), then draws a single 64-bit SplitMix64 value against an exact
/// `(u128, f64)` split accumulator over non-dominant edges. This eliminates multi-draw
/// reservoir correlation and floating-point cumulative-sum rounding so every edge or class
/// with probability `>= 2^-64` is provably reachable while `< 2^-64` mass cannot spuriously
/// accept on draw `0`.
fn step_fallback_small(
    g: super::graph::GraphView<'_>,
    bias: &Bias,
    t: u32,
    cur: u32,
    row: &[u32],
    rng: &mut Rng,
    work: &mut Work<'_>,
) -> Result<Option<u32>> {
    let k = row.len();
    debug_assert!(k <= BOUNDED_REJECTION_TRIALS);
    let w = g.out.wrow(cur);
    let max_w = match w {
        Some(ws) => {
            let mut m = 0.0f64;
            for &wi in ws {
                work.tick("neighbor")?;
                m = m.max(wi as f64);
            }
            if m <= 0.0 {
                return Ok(None);
            }
            m
        }
        None => 1.0,
    };

    let divisors = [bias.return_factor, 1.0, bias.in_out_factor];
    let mut bases = [0.0f64; BOUNDED_REJECTION_TRIALS];
    let mut divs = [1.0f64; BOUNDED_REJECTION_TRIALS];
    let mut classes = [0u8; BOUNDED_REJECTION_TRIALS];
    let mut log_w = [f64::NEG_INFINITY; BOUNDED_REJECTION_TRIALS];
    let mut max_log = f64::NEG_INFINITY;
    let mut i_max = None::<usize>;

    for (i, &x) in row.iter().enumerate() {
        work.tick("neighbor")?;
        let base = w.map_or(1.0, |ws| (ws[i] as f64) / max_w);
        if base <= 0.0 {
            continue;
        }
        let class = if x == t {
            0
        } else if bias.q_is_one || g.out.has(t, x) {
            1
        } else {
            2
        };
        let div = divisors[class];
        let lw = base.ln() - div.ln();
        bases[i] = base;
        divs[i] = div;
        classes[i] = class as u8;
        log_w[i] = lw;
        if lw > max_log {
            max_log = lw;
            i_max = Some(i);
        }
    }
    let Some(i_max) = i_max else {
        return Ok(None);
    };
    if !max_log.is_finite() {
        return Ok(None);
    }

    let base_max = bases[i_max];
    let div_max = divs[i_max];
    let mut eff_w = [0.0f64; BOUNDED_REJECTION_TRIALS];
    let mut total = 1.0f64;
    eff_w[i_max] = 1.0;
    for i in 0..k {
        if i == i_max || bases[i] <= 0.0 {
            continue;
        }
        let ratio = (bases[i] / base_max) * (div_max / divs[i]);
        let ew = if ratio.is_finite() && ratio > 0.0 {
            ratio.min(1.0)
        } else {
            (log_w[i] - max_log).exp().min(1.0)
        };
        eff_w[i] = ew;
        total += ew;
    }

    const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;
    let u = rng.next_u64() as u128;
    let mut acc_whole = 0u128;
    for class in 0u8..3 {
        // Group accumulation by bias class and reset fractional carry at each class boundary
        // so below-floor classes cannot absorb carry from an earlier class or steal slots
        // from an above-floor class.
        let mut acc_rem = 0.0f64;
        for i in 0..k {
            if i == i_max || eff_w[i] <= 0.0 || classes[i] != class {
                continue;
            }
            let scaled = (eff_w[i] / total) * TWO_POW_64;
            let whole = scaled as u64 as u128;
            let rem = scaled - (whole as f64);
            acc_whole += whole;
            acc_rem += rem;
            if acc_rem >= 1.0 {
                let carry = acc_rem as u64 as u128;
                acc_whole += carry;
                acc_rem -= carry as f64;
            }
            if u < acc_whole {
                return Ok(Some(row[i]));
            }
        }
    }
    Ok(Some(row[i_max]))
}

/// Single-pass class-stratified reservoir fallback when bounded rejection trials are exhausted
/// (delegates bounded-degree rows `<= BOUNDED_REJECTION_TRIALS` to [`step_fallback_small`]).
///
/// Within each bias class `c in {0: return, 1: common, 2: outward}`, samples a candidate
/// proportional to normalized base edge weights (`w / max_w`) using [`reservoir_replace`],
/// then selects among active classes (`class_sum[c] > 0`) in descending weight order so
/// absent classes never distort active ratios and dominant classes never round away rare
/// active classes above the 64-bit floor.
fn step_fallback(
    g: super::graph::GraphView<'_>,
    bias: &Bias,
    t: u32,
    cur: u32,
    row: &[u32],
    rng: &mut Rng,
    work: &mut Work<'_>,
) -> Result<Option<u32>> {
    if row.len() <= BOUNDED_REJECTION_TRIALS {
        return step_fallback_small(g, bias, t, cur, row, rng, work);
    }
    let w = g.out.wrow(cur);
    let max_w = match w {
        Some(ws) => {
            let mut m = 0.0f64;
            for &wi in ws {
                work.tick("neighbor")?;
                m = m.max(wi as f64);
            }
            if m <= 0.0 {
                return Ok(None);
            }
            m
        }
        None => 1.0,
    };
    let mut class_sum = [0.0f64; 3];
    let mut class_chosen = [None::<u32>; 3];
    for (i, &x) in row.iter().enumerate() {
        work.tick("neighbor")?;
        let base = w.map_or(1.0, |ws| (ws[i] as f64) / max_w);
        if base <= 0.0 {
            continue;
        }
        let class = if x == t {
            0
        } else if bias.q_is_one || g.out.has(t, x) {
            1
        } else {
            2
        };
        let prev_sum = class_sum[class];
        if class_chosen[class].is_none() || reservoir_replace(rng, prev_sum, base) {
            class_chosen[class] = Some(x);
        }
        class_sum[class] = prev_sum + base;
    }
    let divisors = [bias.return_factor, 1.0, bias.in_out_factor];
    let mut log_w = [f64::NEG_INFINITY; 3];
    let mut max_log = f64::NEG_INFINITY;
    for c in 0..3 {
        if class_sum[c] > 0.0 {
            let lw = class_sum[c].ln() - divisors[c].ln();
            log_w[c] = lw;
            if lw > max_log {
                max_log = lw;
            }
        }
    }
    if !max_log.is_finite() {
        return Ok(None);
    }
    // Sort active classes in descending `log_w` so the dominant class (`rw = 1.0`) is first.
    let mut order = [0usize, 1, 2];
    if log_w[order[0]] < log_w[order[1]] {
        order.swap(0, 1);
    }
    if log_w[order[1]] < log_w[order[2]] {
        order.swap(1, 2);
    }
    if log_w[order[0]] < log_w[order[1]] {
        order.swap(0, 1);
    }
    let c_max = order[0];
    let mut rel_total = 0.0f64;
    let mut selected = None;
    for c in order {
        if class_sum[c] > 0.0 {
            let rw = if c == c_max {
                1.0
            } else {
                let ratio = (class_sum[c] / class_sum[c_max]) * (divisors[c_max] / divisors[c]);
                if ratio.is_finite() && ratio > 0.0 {
                    ratio
                } else {
                    (log_w[c] - max_log).exp()
                }
            };
            if rw > 0.0 {
                if selected.is_none() || reservoir_replace(rng, rel_total, rw) {
                    selected = class_chosen[c];
                }
                rel_total += rw;
            }
        }
    }
    Ok(selected)
}

/// Cache-line padded spinlock used for striped per-row mutual exclusion in parallel SGD.
#[repr(align(64))]
struct PaddedLock(AtomicBool);

impl PaddedLock {
    #[inline]
    fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    #[inline]
    fn lock(&self, work: &mut Work<'_>) -> Result<LockGuard<'_>> {
        if self
            .0
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return Ok(LockGuard(self));
        }
        self.lock_contended(work)
    }

    #[cold]
    #[inline(never)]
    fn lock_contended(&self, work: &mut Work<'_>) -> Result<LockGuard<'_>> {
        let mut spins = 0u32;
        loop {
            // Charge every failed acquisition attempt in the outer retry loop so repeated
            // CAS losses across lock handoffs still poll cancellation, timeout, and stop.
            work.tick("lock-wait")?;
            if spins >= 64 {
                work.check()?;
            }
            if self
                .0
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(LockGuard(self));
            }
            if spins < 64 {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
            while self.0.load(Ordering::Relaxed) {
                work.tick("lock-wait")?;
                if spins < 64 {
                    spins += 1;
                    std::hint::spin_loop();
                } else {
                    work.check()?;
                    std::thread::yield_now();
                }
            }
        }
    }
}

struct LockGuard<'a>(&'a PaddedLock);

impl Drop for LockGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

/// Shared `f32` embedding matrix accessed through striped per-row [`PaddedLock`] guards.
#[repr(transparent)]
struct SyncF32Slice([UnsafeCell<f32>]);

// SAFETY: Every access to row `u` (`u * d .. (u + 1) * d`) holds the corresponding stripe
// lock in `locks`, guaranteeing exclusive `&mut [f32]` / `&[f32]` access with Acquire/Release
// synchronization and zero data races.
unsafe impl Sync for SyncF32Slice {}

impl SyncF32Slice {
    #[inline]
    fn from_mut(data: &mut [f32]) -> &Self {
        // SAFETY: `UnsafeCell<f32>` and `SyncF32Slice` are `#[repr(transparent)]` over `f32`/`[f32]`,
        // and `data` is exclusively borrowed for the lifetime of the returned `&Self`.
        unsafe { &*(std::ptr::from_mut(data) as *const Self) }
    }

    /// Borrow `start..start + len` mutably while `_guard` holds the stripe lock covering it.
    ///
    /// # Safety
    /// `_guard` must lock the stripe protecting all indices in `start..start + len`, and
    /// no overlapping reference to those indices may exist during `'g`.
    #[inline]
    #[allow(clippy::mut_from_ref)]
    unsafe fn row_mut<'g>(
        &self,
        _guard: &'g mut LockGuard<'_>,
        start: usize,
        len: usize,
    ) -> &'g mut [f32] {
        assert!(
            start
                .checked_add(len)
                .is_some_and(|end| end <= self.0.len())
        );
        // SAFETY: Pointer is derived from the full `[UnsafeCell<f32>]` slice via
        // `as_ptr().add(start)` + `UnsafeCell::raw_get` (preserving multi-element
        // provenance under Stacked/Tree Borrows), and `_guard` enforces exclusivity.
        unsafe {
            let ptr = UnsafeCell::raw_get(self.0.as_ptr().add(start));
            std::slice::from_raw_parts_mut(ptr, len)
        }
    }

    /// Borrow `start..start + len` immutably while `_guard` holds the stripe lock covering it.
    ///
    /// # Safety
    /// `_guard` must lock the stripe protecting all indices in `start..start + len`.
    #[inline]
    unsafe fn row<'g>(&self, _guard: &'g LockGuard<'_>, start: usize, len: usize) -> &'g [f32] {
        assert!(
            start
                .checked_add(len)
                .is_some_and(|end| end <= self.0.len())
        );
        // SAFETY: Pointer is derived from the full `[UnsafeCell<f32>]` slice via
        // `as_ptr().add(start)` + `UnsafeCell::raw_get` (preserving multi-element
        // provenance under Stacked/Tree Borrows), and `_guard` excludes concurrent writes.
        unsafe {
            let ptr = UnsafeCell::raw_get(self.0.as_ptr().add(start));
            std::slice::from_raw_parts(ptr, len)
        }
    }
}

#[inline]
fn lock_stripe(node: usize, mask: usize) -> usize {
    node.wrapping_mul(0x9E37_79B9) & mask
}

struct WorkerScratch<'a> {
    walk: Buffer<'a, u32>,
    neu1e: Buffer<'a, f32>,
    in_buf: Buffer<'a, f32>,
    lo: usize,
    hi: usize,
    error: Option<crate::Error>,
}

fn balanced_range(n: usize, w: usize, i: usize) -> (usize, usize) {
    let base = n / w;
    let rest = n % w;
    let lo = base * i + i.min(rest);
    let hi = lo + base + usize::from(i < rest);
    (lo, hi)
}

/// The embeddings, `dimension` values for each node, in node order.
///
/// Runs sequentially and deterministically for a given `(graph, params, seed)`.
pub fn run(g: &Graph, p: &Params, ctl: &Control) -> Result<Vec<f32>> {
    run_view(g.as_view(), p, ctl)
}

/// The embeddings, `dimension` values for each node, in node order, using `par` for
/// parallel skip-gram SGD when `par.threads() > 1`.
///
/// When `par.threads() <= 1`, this runs the exact same deterministic sequential path as
/// [`run`]. When `par.threads() > 1`, each walk and its negative samples are generated
/// deterministically from `(seed, walk_id)`, while concurrent striped-lock updates to
/// shared embeddings can interleave across threads.
pub fn run_parallel(g: &Graph, p: &Params, par: &Par, ctl: &Control) -> Result<Vec<f32>> {
    run_view_parallel(g.as_view(), p, par, ctl)
}

#[doc(hidden)]
pub fn run_view(g: super::graph::GraphView<'_>, p: &Params, ctl: &Control) -> Result<Vec<f32>> {
    run_view_parallel(g, p, &Par::single(), ctl)
}

#[doc(hidden)]
pub fn run_view_parallel(
    g: super::graph::GraphView<'_>,
    p: &Params,
    par: &Par,
    ctl: &Control,
) -> Result<Vec<f32>> {
    let d = p.dimension;
    if d == 0 {
        return Err(bad("node2vec", "dimension must be above 0"));
    }
    if !(p.return_factor > 0.0 && p.return_factor.is_finite())
        || !(p.in_out_factor > 0.0 && p.in_out_factor.is_finite())
    {
        return Err(bad(
            "node2vec",
            "returnFactor and inOutFactor must be above 0",
        ));
    }
    if !p.learning_rate.is_finite() {
        return Err(bad("node2vec", "learningRate must be finite"));
    }
    if p.walk_length < 2 {
        return Err(bad("node2vec", "walkLength must be at least 2"));
    }
    let mut work = Work::new(ctl)?;
    let n = g.n();
    if n == 0 {
        return Ok(Vec::new());
    }
    let nd = n
        .checked_mul(d)
        .ok_or_else(|| bad("node2vec", "dimension overflows"))?;
    let steps = p
        .epochs
        .checked_mul(p.walks_per_node)
        .and_then(|v| v.checked_mul(n))
        .filter(|&v| u64::try_from(v).is_ok())
        .ok_or_else(|| bad("node2vec", "walk count overflows"))?;
    let samples = p
        .negative_samples
        .checked_add(1)
        .ok_or_else(|| bad("node2vec", "negativeSamples overflows"))?;
    let mut degree = 0usize;
    for u in 0..n as u32 {
        work.tick("degree")?;
        degree = degree.max(g.out.deg(u));
    }
    let use_parallel = par.threads() > 1 && n > 1 && p.epochs > 0 && p.walks_per_node > 0;
    let workers_n = if use_parallel {
        par.threads().min(n)
    } else {
        1
    };
    let need_noise = p.negative_samples > 0;
    let need_edge_alias = g.out.w.is_some() && p.epochs > 0 && p.walks_per_node > 0;
    // Check every capacity and their sum before allocating any of the buffers.
    let worker_walk_bytes = bytes::<u32>(p.walk_length)?
        .checked_mul(workers_n as u64)
        .ok_or_else(|| bad("node2vec", "working memory overflows"))?;
    let worker_vec_mult = if use_parallel { 2u64 } else { 1u64 };
    let worker_grad_bytes = bytes::<f32>(d)?
        .checked_mul(worker_vec_mult)
        .and_then(|v| v.checked_mul(workers_n as u64))
        .ok_or_else(|| bad("node2vec", "working memory overflows"))?;
    let lock_stripes = if use_parallel {
        n.next_power_of_two().clamp(64, 2048)
    } else {
        0
    };
    let lock_bytes = bytes::<PaddedLock>(lock_stripes)?
        .checked_mul(2)
        .ok_or_else(|| bad("node2vec", "working memory overflows"))?;
    let noise_bytes = if need_noise {
        bytes::<f64>(n)?
            .checked_add(bytes::<u32>(n)?)
            .ok_or_else(|| bad("node2vec", "working memory overflows"))?
    } else {
        0
    };
    let edge_alias_bytes = if need_edge_alias {
        bytes::<f64>(g.out.nnz())?
            .checked_add(bytes::<u32>(g.out.nnz())?)
            .ok_or_else(|| bad("node2vec", "working memory overflows"))?
    } else {
        0
    };
    let capacities = [
        bytes::<f32>(nd)?,
        bytes::<f32>(nd)?,
        noise_bytes,
        edge_alias_bytes,
        bytes::<u32>(n)?,
        worker_walk_bytes,
        worker_grad_bytes,
        lock_bytes,
    ];
    capacities
        .into_iter()
        .try_fold(0u64, |sum, v| sum.checked_add(v))
        .ok_or_else(|| bad("node2vec", "working memory overflows"))?;

    let mut syn0 = Buffer::new("syn0", nd, ctl)?;
    for u in 0..n {
        let mut rng = Rng::for_item(p.seed, u as u64);
        for _ in 0..d {
            work.tick("initialize")?;
            syn0.push(((rng.next_f64() - 0.5) / d as f64) as f32)?;
        }
    }
    let mut syn1 = Buffer::new("syn1", nd, ctl)?.filled(0f32, &mut work, "initialize-output")?;
    let noise = if need_noise {
        Some(AliasTable::build_noise(g, ctl, &mut work)?)
    } else {
        None
    };
    let edge_alias = if need_edge_alias {
        Some(EdgeAlias::build(g, degree, ctl, &mut work)?)
    } else {
        None
    };

    let bias = Bias::new(p);
    let avx2 = has_avx2_fma();
    let total_steps = steps.max(1);
    let mut order = Buffer::new("order", n, ctl)?;
    for u in 0..n as u32 {
        work.tick("order")?;
        order.push(u)?;
    }
    let mut shuffle = Rng::new(p.seed ^ 0xABCD);

    if !use_parallel {
        let mut walk = Buffer::new("walk", p.walk_length, ctl)?;
        let mut neu1e =
            Buffer::new("gradient", d, ctl)?.filled(0f32, &mut work, "initialize-gradient")?;
        let mut done = 0usize;
        for epoch in 0..p.epochs {
            work.tick("epoch")?;
            for rep in 0..p.walks_per_node {
                work.tick("pass")?;
                for i in (1..n).rev() {
                    work.tick("shuffle")?;
                    order.swap(i, shuffle.below(i + 1));
                }
                for &start in order.iter() {
                    work.tick("start")?;
                    let item = ((epoch * p.walks_per_node + rep) * n) as u64 + start as u64;
                    let mut rng = Rng::for_item(p.seed ^ 0x5555, item);
                    walk.clear();
                    walk.push(start)?;
                    let mut prev = None;
                    let mut cur = start;
                    while walk.len() < p.walk_length {
                        work.tick("walk")?;
                        match step(
                            g,
                            &bias,
                            edge_alias.as_ref(),
                            prev,
                            cur,
                            &mut rng,
                            &mut work,
                        )? {
                            Some(next) => {
                                walk.push(next)?;
                                prev = Some(cur);
                                cur = next;
                            }
                            None => break,
                        }
                    }
                    if walk.len() < 2 {
                        done += 1;
                        continue;
                    }
                    let alpha = (p.learning_rate * (1.0 - done as f64 / total_steps as f64))
                        .max(p.learning_rate * 1e-4) as f32;
                    done += 1;
                    let win = p.window.max(1);
                    for i in 0..walk.len() {
                        work.tick("center")?;
                        let center = walk[i] as usize;
                        let b = rng.below(win);
                        let reach = win - b;
                        let lo = i.saturating_sub(reach);
                        let hi = i.saturating_add(reach).saturating_add(1).min(walk.len());
                        let l1 = center * d;
                        for (j, &ctx_node) in walk.iter().enumerate().take(hi).skip(lo) {
                            work.tick("context")?;
                            if j == i {
                                continue;
                            }
                            work.tick_n(d, "clear-gradient")?;
                            neu1e.fill(0.0);
                            for s in 0..samples {
                                work.tick("negative")?;
                                let (target, label) = if s == 0 {
                                    (ctx_node as usize, 1.0f32)
                                } else {
                                    let t = noise
                                        .as_ref()
                                        .expect("noise alias built when negative_samples > 0")
                                        .sample(&mut rng);
                                    if t == ctx_node as usize {
                                        continue;
                                    }
                                    (t, 0.0)
                                };
                                let l2 = target * d;
                                work.tick_n(d, "dot")?;
                                let input = &syn0[l1..l1 + d];
                                let output = &mut syn1[l2..l2 + d];
                                let dot = dot_f32(input, output, avx2);
                                let gr = (label - fast_sigmoid(dot)) * alpha;
                                work.tick_n(d, "update-output")?;
                                axpy_pair_f32(&mut neu1e, output, input, gr, avx2);
                            }
                            work.tick_n(d, "update-input")?;
                            add_assign_f32(&mut syn0[l1..l1 + d], &neu1e, avx2);
                        }
                    }
                }
            }
        }
    } else {
        let mut syn0_locks = Buffer::new("syn0-locks", lock_stripes, ctl)?;
        let mut syn1_locks = Buffer::new("syn1-locks", lock_stripes, ctl)?;
        for _ in 0..lock_stripes {
            work.tick("initialize-gradient")?;
            syn0_locks.push(PaddedLock::new())?;
            syn1_locks.push(PaddedLock::new())?;
        }
        let lock_mask = lock_stripes - 1;
        let mut workers = Buffer::new("workers", workers_n, ctl)?;
        for i in 0..workers_n {
            let (lo, hi) = balanced_range(n, workers_n, i);
            let walk = Buffer::new("walk", p.walk_length, ctl)?;
            let neu1e =
                Buffer::new("gradient", d, ctl)?.filled(0f32, &mut work, "initialize-gradient")?;
            let in_buf =
                Buffer::new("worker-in", d, ctl)?.filled(0f32, &mut work, "initialize-gradient")?;
            workers.push(WorkerScratch {
                walk,
                neu1e,
                in_buf,
                lo,
                hi,
                error: None,
            })?;
        }
        let win = p.window.max(1);
        let stop = AtomicBool::new(false);
        let syn0_locks_ref: &[PaddedLock] = &syn0_locks;
        let syn1_locks_ref: &[PaddedLock] = &syn1_locks;
        for epoch in 0..p.epochs {
            work.tick("epoch")?;
            for rep in 0..p.walks_per_node {
                work.tick("pass")?;
                for i in (1..n).rev() {
                    work.tick("shuffle")?;
                    order.swap(i, shuffle.below(i + 1));
                }
                let pass_base = (epoch * p.walks_per_node + rep) * n;
                let order_slice: &[u32] = &order;
                let noise_ref = noise.as_ref();
                let edge_alias_ref = edge_alias.as_ref();
                let syn0_shared = SyncF32Slice::from_mut(&mut syn0);
                let syn1_shared = SyncF32Slice::from_mut(&mut syn1);
                par.chunks_mut(&mut workers, 1, |_, chunk| {
                    let slot = &mut chunk[0];
                    let mut stopped_by_peer = false;
                    let res = (|| -> Result<()> {
                        let mut wwork = Work::with_stop(ctl, &stop)?;
                        let step_res = (|| -> Result<()> {
                            for (pos, &start) in order_slice
                                .iter()
                                .enumerate()
                                .take(slot.hi)
                                .skip(slot.lo)
                            {
                                wwork.tick("start")?;
                                let item = (pass_base + start as usize) as u64;
                                let mut rng = Rng::for_item(p.seed ^ 0x5555, item);
                                slot.walk.clear();
                                slot.walk.push(start)?;
                                let mut prev = None;
                                let mut cur = start;
                                while slot.walk.len() < p.walk_length {
                                    wwork.tick("walk")?;
                                    match step(
                                        g,
                                        &bias,
                                        edge_alias_ref,
                                        prev,
                                        cur,
                                        &mut rng,
                                        &mut wwork,
                                    )? {
                                        Some(next) => {
                                            slot.walk.push(next)?;
                                            prev = Some(cur);
                                            cur = next;
                                        }
                                        None => break,
                                    }
                                }
                                if slot.walk.len() < 2 {
                                    continue;
                                }
                                let done_pos = pass_base + pos;
                                let alpha = (p.learning_rate
                                    * (1.0 - done_pos as f64 / total_steps as f64))
                                    .max(p.learning_rate * 1e-4)
                                    as f32;
                                for i in 0..slot.walk.len() {
                                    wwork.tick("center")?;
                                    let center = slot.walk[i] as usize;
                                    let b = rng.below(win);
                                    let reach = win - b;
                                    let lo = i.saturating_sub(reach);
                                    let hi = i
                                        .saturating_add(reach)
                                        .saturating_add(1)
                                        .min(slot.walk.len());
                                    if hi <= lo + 1 {
                                        continue;
                                    }
                                    let l1 = center * d;
                                    let c_stripe = lock_stripe(center, lock_mask);
                                    wwork.tick_n(d, "clear-gradient")?;
                                    slot.neu1e.fill(0.0);
                                    {
                                        let g0 = syn0_locks_ref[c_stripe].lock(&mut wwork)?;
                                        // SAFETY: `g0` locks `c_stripe`, guarding `center`'s row in `syn0`.
                                        let row0 = unsafe { syn0_shared.row(&g0, l1, d) };
                                        slot.in_buf.copy_from_slice(row0);
                                    }
                                    for (j, &ctx_node) in
                                        slot.walk.iter().enumerate().take(hi).skip(lo)
                                    {
                                        wwork.tick("context")?;
                                        if j == i {
                                            continue;
                                        }
                                        for s in 0..samples {
                                            wwork.tick("negative")?;
                                            let (target, label) = if s == 0 {
                                                (ctx_node as usize, 1.0f32)
                                            } else {
                                                let t = noise_ref
                                                    .expect(
                                                        "noise alias built when negative_samples > 0",
                                                    )
                                                    .sample(&mut rng);
                                                if t == ctx_node as usize {
                                                    continue;
                                                }
                                                (t, 0.0)
                                            };
                                            let l2 = target * d;
                                            let t_stripe = lock_stripe(target, lock_mask);
                                            wwork.tick_n(d, "dot")?;
                                            wwork.tick_n(d, "update-output")?;
                                            let mut g1 =
                                                syn1_locks_ref[t_stripe].lock(&mut wwork)?;
                                            // SAFETY: `g1` locks `t_stripe`, exclusively guarding `target`'s row in `syn1`.
                                            let output =
                                                unsafe { syn1_shared.row_mut(&mut g1, l2, d) };
                                            let dot = dot_f32(&slot.in_buf, output, avx2);
                                            let gr = (label - fast_sigmoid(dot)) * alpha;
                                            if gr != 0.0 {
                                                axpy_pair_f32(
                                                    &mut slot.neu1e,
                                                    output,
                                                    &slot.in_buf,
                                                    gr,
                                                    avx2,
                                                );
                                            }
                                        }
                                    }
                                    wwork.tick_n(d, "update-input")?;
                                    {
                                        let mut g0 = syn0_locks_ref[c_stripe].lock(&mut wwork)?;
                                        // SAFETY: `g0` locks `c_stripe`, exclusively guarding `center`'s row in `syn0`.
                                        let row0 = unsafe { syn0_shared.row_mut(&mut g0, l1, d) };
                                        add_assign_f32(row0, &slot.neu1e, avx2);
                                    }
                                }
                            }
                            ctl.check()
                        })();
                        stopped_by_peer = wwork.stopped;
                        step_res
                    })();
                    if let Err(err) = res
                        && !stopped_by_peer
                    {
                        slot.error = Some(err);
                        stop.store(true, Ordering::Release);
                    }
                    Ok(())
                })?;
                for slot in &mut *workers {
                    if let Some(err) = slot.error.take() {
                        return Err(err);
                    }
                }
            }
        }
    }

    ctl.check()?;
    Ok(syn0.into_output())
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn r3_r4_seeded_determinism() {
        let g = ugraph(2, &[(0, 1)]);
        let p = Params {
            dimension: 2,
            walk_length: 6,
            walks_per_node: 2,
            window: 2,
            negative_samples: 1,
            epochs: 1,
            seed: 17,
            ..Params::default()
        };
        let a = run(&g, &p, &Control::unlimited()).unwrap();
        let b = run(&g, &p, &Control::unlimited()).unwrap();
        let bits_a: Vec<_> = a.iter().map(|v| v.to_bits()).collect();
        let bits_b: Vec<_> = b.iter().map(|v| v.to_bits()).collect();
        assert_eq!(bits_a, bits_b);
        assert!(a.iter().all(|v| v.is_finite()));
        let other = run(&g, &Params { seed: 18, ..p }, &Control::unlimited()).unwrap();
        assert_ne!(a, other);
    }

    #[test]
    fn r3_r4_cancel_inside_long_walk() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use std::{cell::Cell, rc::Rc};
        let g = ugraph(2, &[(0, 1)]);
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let count = Rc::new(Cell::new(0usize));
        let observed = count.clone();
        let _hook = probe::install(move |point| {
            if let probe::Point::Work("walk") = point {
                observed.set(observed.get() + 1);
                f.store(true, Ordering::Relaxed);
            }
        });
        let p = Params {
            dimension: 1,
            walk_length: 70_000,
            walks_per_node: 1,
            window: 1,
            negative_samples: 0,
            epochs: 1,
            ..Params::default()
        };
        let result = run(&g, &p, &Control::new(flag, None, u64::MAX));
        println!(
            "F14_NODE2VEC_CANCEL walk_operations={} result={:?}",
            count.get(),
            result.as_ref().map(|v| v.len())
        );
        assert!(matches!(result, Err(crate::Error::Cancelled)), "{result:?}");
        assert!(count.get() > 0 && count.get() <= CHECK_EVERY);
    }

    #[test]
    fn r3_r4_walk_budget_before_allocation() {
        use std::{
            cell::Cell,
            rc::Rc,
            sync::{Arc, atomic::AtomicBool},
        };
        let g = ugraph(2, &[(0, 1)]);
        let allocated = Rc::new(Cell::new(false));
        let observed = allocated.clone();
        let _hook = probe::install(move |point| {
            if let probe::Point::Allocation("walk", 1000) = point {
                observed.set(true);
            }
        });
        let p = Params {
            dimension: 1,
            walk_length: 1000,
            walks_per_node: 1,
            window: 1,
            negative_samples: 0,
            epochs: 1,
            ..Params::default()
        };
        let result = run(
            &g,
            &p,
            &Control::new(Arc::new(AtomicBool::new(false)), None, 32),
        );
        println!(
            "F14_NODE2VEC_BUDGET walk_allocation_reached={} result={:?}",
            allocated.get(),
            result.as_ref().map(|v| v.len())
        );
        assert!(
            matches!(result, Err(crate::Error::BudgetExceeded(_))),
            "{result:?}"
        );
        assert!(!allocated.get());
    }

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        dot / (na * nb)
    }

    #[test]
    fn deterministic_and_separates_two_cliques() {
        let mut e = Vec::new();
        for a in 0..6u32 {
            for b in a + 1..6 {
                e.push((a, b));
                e.push((a + 6, b + 6));
            }
        }
        e.push((5, 6));
        let g = ugraph(12, &e);
        let p = Params {
            dimension: 16,
            walk_length: 20,
            walks_per_node: 20,
            window: 4,
            epochs: 2,
            seed: 5,
            ..Params::default()
        };
        let a = run(&g, &p, &Control::unlimited()).unwrap();
        let b = run(&g, &p, &Control::unlimited()).unwrap();
        assert_eq!(a, b);
        let v = |i: usize| &a[i * 16..(i + 1) * 16];
        let within =
            (cosine(v(0), v(1)) + cosine(v(2), v(3)) + cosine(v(8), v(9)) + cosine(v(10), v(11)))
                / 4.0;
        let across =
            (cosine(v(0), v(11)) + cosine(v(1), v(10)) + cosine(v(2), v(9)) + cosine(v(3), v(8)))
                / 4.0;
        assert!(within > across, "within {within} across {across}");

        // Parallel Hogwild! SGD also cleanly separates the two cliques and matches single-thread when threads=1.
        let par1 = run_parallel(&g, &p, &Par::single(), &Control::unlimited()).unwrap();
        assert_eq!(a, par1);
        let par4 = run_parallel(&g, &p, &Par::with_threads(4), &Control::unlimited()).unwrap();
        assert_eq!(par4.len(), a.len());
        assert!(par4.iter().all(|x| x.is_finite()));
        let vp = |i: usize| &par4[i * 16..(i + 1) * 16];
        let within_p = (cosine(vp(0), vp(1))
            + cosine(vp(2), vp(3))
            + cosine(vp(8), vp(9))
            + cosine(vp(10), vp(11)))
            / 4.0;
        let across_p = (cosine(vp(0), vp(11))
            + cosine(vp(1), vp(10))
            + cosine(vp(2), vp(9))
            + cosine(vp(3), vp(8)))
            / 4.0;
        assert!(
            within_p > across_p,
            "parallel within {within_p} across {across_p}"
        );
    }

    #[test]
    fn seeded_branching_fixture() {
        let g = ugraph(4, &[(0, 1), (0, 2), (1, 2), (2, 3)]);
        let p = Params {
            dimension: 3,
            walk_length: 7,
            walks_per_node: 2,
            window: 3,
            negative_samples: 3,
            epochs: 2,
            seed: 1729,
            return_factor: 2.0,
            in_out_factor: 4.0,
            ..Params::default()
        };
        let a = run(&g, &p, &Control::unlimited()).unwrap();
        let b = run(&g, &p, &Control::unlimited()).unwrap();
        assert_eq!(
            a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            b.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(a.len(), 12);
        assert!(a.iter().all(|v| v.is_finite()));
    }

    fn tiny_params() -> Params {
        Params {
            dimension: 3,
            walk_length: 8,
            walks_per_node: 2,
            window: 4,
            negative_samples: 2,
            epochs: 2,
            ..Params::default()
        }
    }

    #[test]
    fn cancellation_checks_every_phase_and_releases_all_buffers() {
        use std::{
            cell::Cell,
            rc::Rc,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
        };
        let g = ugraph(3, &[(0, 1), (1, 2), (2, 0)]);
        for phase in [
            "degree",
            "initialize",
            "initialize-output",
            "noise",
            "initialize-gradient",
            "order",
            "epoch",
            "pass",
            "shuffle",
            "start",
            "walk",
            "neighbor",
            "center",
            "context",
            "clear-gradient",
            "negative",
            "dot",
            "update-output",
            "update-input",
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let f = flag.clone();
            let seen = Rc::new(Cell::new(false));
            let s = seen.clone();
            let since = Rc::new(Cell::new(0usize));
            let count = since.clone();
            let _hook = probe::install(move |point| {
                if let probe::Point::Work(p) = point {
                    if p == phase {
                        s.set(true);
                        f.store(true, Ordering::Relaxed);
                    }
                    if s.get() {
                        count.set(count.get() + 1);
                    }
                }
            });
            let ctl = Control::new(flag, None, 1_000_000);
            let result = run(&g, &tiny_params(), &ctl);
            assert!(seen.get(), "phase {phase} was not exercised");
            assert!(
                matches!(result, Err(crate::Error::Cancelled)),
                "{phase}: {result:?}"
            );
            assert!(since.get() <= CHECK_EVERY, "{phase}: {}", since.get());
            assert_eq!(ctl.remaining(), 1_000_000, "leaked {phase} reservation");
        }
    }

    #[test]
    fn large_inner_loops_stop_within_the_shared_work_bound() {
        use std::{
            cell::Cell,
            rc::Rc,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
        };
        let small = ugraph(2, &[(0, 1)]);
        let edges: Vec<_> = (1..CHECK_EVERY as u32 + 3).map(|v| (0, v)).collect();
        let star = ugraph(CHECK_EVERY as u32 + 3, &edges);
        for (phase, g, p) in [
            (
                "neighbor",
                &star,
                Params {
                    dimension: 1,
                    walk_length: 2,
                    walks_per_node: 1,
                    negative_samples: 0,
                    epochs: 1,
                    ..Params::default()
                },
            ),
            (
                "dot",
                &small,
                Params {
                    dimension: CHECK_EVERY + 3,
                    walk_length: 2,
                    walks_per_node: 1,
                    negative_samples: 0,
                    epochs: 1,
                    ..Params::default()
                },
            ),
            (
                "negative",
                &small,
                Params {
                    dimension: 1,
                    walk_length: 2,
                    walks_per_node: 1,
                    negative_samples: CHECK_EVERY + 3,
                    epochs: 1,
                    ..Params::default()
                },
            ),
            (
                "context",
                &small,
                Params {
                    dimension: 1,
                    walk_length: 300,
                    window: usize::MAX,
                    walks_per_node: 1,
                    negative_samples: 0,
                    epochs: 1,
                    ..Params::default()
                },
            ),
            (
                "epoch",
                &small,
                Params {
                    epochs: usize::MAX,
                    walks_per_node: 0,
                    ..tiny_params()
                },
            ),
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let f = flag.clone();
            let seen = Rc::new(Cell::new(false));
            let s = seen.clone();
            let since = Rc::new(Cell::new(0usize));
            let c = since.clone();
            let _hook = probe::install(move |point| {
                if let probe::Point::Work(p) = point {
                    if p == phase {
                        s.set(true);
                        f.store(true, Ordering::Relaxed);
                    }
                    if s.get() {
                        c.set(c.get() + 1);
                    }
                }
            });
            let ctl = Control::new(flag, None, 32_000_000);
            assert!(
                matches!(run(g, &p, &ctl), Err(crate::Error::Cancelled)),
                "{phase}"
            );
            assert!(seen.get(), "{phase}");
            assert!(since.get() <= CHECK_EVERY, "{phase}: {}", since.get());
            assert_eq!(ctl.remaining(), 32_000_000);
        }
    }

    #[test]
    fn deadlines_and_already_cancelled_controls() {
        use std::{
            sync::{Arc, atomic::AtomicBool},
            time::{Duration, Instant},
        };
        let g = ugraph(2, &[(0, 1)]);
        let cancelled = Control::new(Arc::new(AtomicBool::new(true)), None, 0);
        assert!(matches!(
            run(&g, &tiny_params(), &cancelled),
            Err(crate::Error::Cancelled)
        ));
        assert!(matches!(
            run_parallel(&g, &tiny_params(), &Par::with_threads(2), &cancelled),
            Err(crate::Error::Cancelled)
        ));
        let timeout = Control::new(Arc::new(AtomicBool::new(false)), Some(Instant::now()), 0);
        assert!(matches!(
            run(&g, &tiny_params(), &timeout),
            Err(crate::Error::Timeout)
        ));
        let valid = Control::new(
            Arc::new(AtomicBool::new(false)),
            Some(Instant::now() + Duration::from_secs(30)),
            1_000_000,
        );
        assert_eq!(run(&g, &tiny_params(), &valid).unwrap().len(), 6);
    }

    #[test]
    fn capacity_accounting_has_exact_peak_and_retains_only_output() {
        use std::{
            cell::RefCell,
            rc::Rc,
            sync::{Arc, atomic::AtomicBool},
        };
        let g = ugraph(2, &[(0, 1)]);
        let p = Params {
            dimension: 1,
            walk_length: 1000,
            walks_per_node: 1,
            window: 1,
            negative_samples: 0,
            epochs: 1,
            ..Params::default()
        };
        // Independent live-capacity oracle: two n*d*f32, n*u32 (order),
        // walk_length*u32, d*f32 (gradient). No noise or sampling scratch is allocated.
        let expected = 2 * 2 * 4 + 2 * 4 + 1000 * 4 + 4;
        assert_eq!(expected, 4028);
        let ctl = Control::new(Arc::new(AtomicBool::new(false)), None, expected);
        let c = ctl.clone();
        let observations = Rc::new(RefCell::new(Vec::new()));
        let observed = observations.clone();
        let _hook = probe::install(move |point| {
            if let probe::Point::Reserved(name, capacity) = point {
                observed
                    .borrow_mut()
                    .push((name, capacity, expected - c.remaining()));
            }
        });
        let output = run(&g, &p, &ctl).unwrap();
        assert_eq!(
            &*observations.borrow(),
            &[
                ("syn0", 2, 8),
                ("syn1", 2, 16),
                ("order", 2, 24),
                ("walk", 1000, 4024),
                ("gradient", 1, 4028),
            ]
        );
        assert_eq!(ctl.peak(), expected);
        assert_eq!(ctl.remaining(), expected - 8);
        assert_eq!(output.len(), 2);
        drop(output);
        // Control holds the returned Vec's charge for the call, not a Vec drop hook.
        assert_eq!(ctl.remaining(), expected - 8);
        let short = Control::new(Arc::new(AtomicBool::new(false)), None, expected - 1);
        assert!(matches!(
            run(&g, &p, &short),
            Err(crate::Error::BudgetExceeded(_))
        ));
        assert_eq!(short.remaining(), expected - 1);
    }

    #[test]
    fn every_allocation_failure_and_budget_refusal_rolls_back() {
        use std::sync::{Arc, atomic::AtomicBool};
        let g = ugraph(2, &[(0, 1)]);
        let p = tiny_params();
        for name in [
            "syn0",
            "syn1",
            "noise",
            "noise-worklist",
            "noise-alias",
            "order",
            "walk",
            "gradient",
        ] {
            let ctl = Control::new(Arc::new(AtomicBool::new(false)), None, 1_000_000);
            // Explicit caller-path adapter models fallible reserve, without OOM.
            let failure = probe::fail(name);
            assert!(
                matches!(run(&g, &p, &ctl), Err(crate::Error::Invalid(_))),
                "{name}"
            );
            drop(failure);
            assert_eq!(ctl.remaining(), 1_000_000, "{name}");
        }
        let unlimited = Control::unlimited();
        run(&g, &p, &unlimited).unwrap();
        let peak = unlimited.peak();
        for limit in [0, 23, 47, 63, 79, 95, peak - 1] {
            let ctl = Control::new(Arc::new(AtomicBool::new(false)), None, limit);
            assert!(
                matches!(run(&g, &p, &ctl), Err(crate::Error::BudgetExceeded(_))),
                "{limit} (peak={peak})"
            );
            assert_eq!(ctl.remaining(), limit);
        }
    }

    #[test]
    fn overflowing_capacities_refuse_before_allocation_and_extreme_windows_work() {
        use std::{cell::Cell, rc::Rc};
        let g = ugraph(2, &[(0, 1)]);
        for p in [
            Params {
                dimension: usize::MAX,
                ..tiny_params()
            },
            Params {
                walk_length: usize::MAX,
                ..tiny_params()
            },
            Params {
                negative_samples: usize::MAX,
                ..tiny_params()
            },
            Params {
                epochs: usize::MAX,
                walks_per_node: 2,
                ..tiny_params()
            },
            Params {
                walks_per_node: usize::MAX,
                epochs: 1,
                ..tiny_params()
            },
        ] {
            let allocated = Rc::new(Cell::new(false));
            let a = allocated.clone();
            let _hook = probe::install(move |point| {
                if matches!(point, probe::Point::Allocation(..)) {
                    a.set(true);
                }
            });
            assert!(matches!(
                run(&g, &p, &Control::unlimited()),
                Err(crate::Error::Invalid(_))
            ));
            assert!(!allocated.get());
        }
        for window in [0, usize::MAX] {
            assert_eq!(
                run(
                    &g,
                    &Params {
                        window,
                        ..tiny_params()
                    },
                    &Control::unlimited()
                )
                .unwrap()
                .len(),
                6
            );
        }
    }

    #[test]
    fn empty_and_zero_training_calls_keep_parameter_and_output_contracts() {
        let empty = ugraph(0, &[]);
        assert!(
            run(&empty, &tiny_params(), &Control::unlimited())
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            run(
                &empty,
                &Params {
                    dimension: 0,
                    ..tiny_params()
                },
                &Control::unlimited()
            ),
            Err(crate::Error::Invalid(_))
        ));
        assert!(matches!(
            run(
                &empty,
                &Params {
                    walk_length: 1,
                    ..tiny_params()
                },
                &Control::unlimited()
            ),
            Err(crate::Error::Invalid(_))
        ));
        for bad_f in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                run(
                    &empty,
                    &Params {
                        return_factor: bad_f,
                        ..tiny_params()
                    },
                    &Control::unlimited()
                ),
                Err(crate::Error::Invalid(_))
            ));
            assert!(matches!(
                run(
                    &empty,
                    &Params {
                        in_out_factor: bad_f,
                        ..tiny_params()
                    },
                    &Control::unlimited()
                ),
                Err(crate::Error::Invalid(_))
            ));
        }
        let g = ugraph(2, &[]);
        let no_epochs = run(
            &g,
            &Params {
                epochs: 0,
                ..tiny_params()
            },
            &Control::unlimited(),
        )
        .unwrap();
        let no_walks = run(
            &g,
            &Params {
                walks_per_node: 0,
                ..tiny_params()
            },
            &Control::unlimited(),
        )
        .unwrap();
        assert_eq!(no_epochs, no_walks);
        assert_eq!(no_epochs.len(), 6);
        assert!(no_epochs.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn reservation_unwind_drops_every_temporary() {
        use std::sync::{Arc, atomic::AtomicBool};
        let g = ugraph(2, &[(0, 1)]);
        let ctl = Control::new(Arc::new(AtomicBool::new(false)), None, 1_000_000);
        let _hook = probe::install(|point| {
            if let probe::Point::Reserved("order", _) = point {
                panic!("intentional node2vec reservation unwind");
            }
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&g, &tiny_params(), &ctl)
        }));
        assert!(result.is_err());
        assert_eq!(ctl.remaining(), 1_000_000);
    }

    /// Exact reference transition probabilities for `step(cur | prev)` per Grover & Leskovec.
    fn exact_step_probs(
        g: &Graph,
        p: &Params,
        prev: Option<u32>,
        cur: u32,
    ) -> std::collections::BTreeMap<u32, f64> {
        let row = g.out.row(cur);
        let w = g.out.wrow(cur);
        let mut weights = std::collections::BTreeMap::<u32, f64>::new();
        let mut total = 0.0;
        for (i, &x) in row.iter().enumerate() {
            let mut a = w.map_or(1.0, |w| w[i] as f64);
            if let Some(t) = prev {
                a *= if x == t {
                    1.0 / p.return_factor
                } else if g.out.has(t, x) {
                    1.0
                } else {
                    1.0 / p.in_out_factor
                };
            }
            if a > 0.0 {
                *weights.entry(x).or_insert(0.0) += a;
                total += a;
            }
        }
        if total > 0.0 {
            for val in weights.values_mut() {
                *val /= total;
            }
        }
        weights
    }

    #[test]
    fn step_rejection_and_alias_match_exact_transition_distribution() {
        let ctl = Control::unlimited();
        // Test unweighted with return, common neighbor, far neighbor, and self-loop.
        // Edges from 0: 1, 2 (so 2 is common neighbor of 0 and 1); from 1: 0 (return), 1 (self-loop), 2 (common), 3, 4 (far).
        let unweighted = digraph(5, &[(0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (1, 3), (1, 4)]);
        // Weighted version with non-uniform weights, a zero-weight edge, and parallel edges.
        let weighted = Graph::build(
            super::super::RawEdges {
                nodes: (0..5).collect(),
                src: vec![0, 0, 1, 1, 1, 1, 1, 1],
                dst: vec![1, 2, 0, 1, 2, 2, 3, 4],
                w: Some(vec![1.0, 1.0, 3.0, 0.5, 2.0, 1.5, 0.0, 5.0]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();

        let configs = [
            (1.0, 1.0),
            (0.25, 2.0),
            (4.0, 0.5),
            (0.5, 1.0),
            (1.0, 3.0),
            // Extreme p forces fallback path on directed graph without losing exactness.
            (1e-6, 2.0),
            (2.0, 1e-6),
        ];
        let trials = 40_000usize;
        for (label, g) in [("unweighted", &unweighted), ("weighted", &weighted)] {
            let max_deg = (0..g.n() as u32).map(|u| g.out.deg(u)).max().unwrap_or(0);
            let mut work = Work::new(&ctl).unwrap();
            let ea = if g.out.w.is_some() {
                Some(EdgeAlias::build(g.as_view(), max_deg, &ctl, &mut work).unwrap())
            } else {
                None
            };
            for (rf, iof) in configs {
                let p = Params {
                    return_factor: rf,
                    in_out_factor: iof,
                    ..Params::default()
                };
                let bias = Bias::new(&p);
                for prev in [None, Some(0), Some(1)] {
                    let expected = exact_step_probs(g, &p, prev, 1);
                    let mut counts = std::collections::BTreeMap::<u32, usize>::new();
                    let mut rng = Rng::new(42);
                    for _ in 0..trials {
                        let next = step(
                            g.as_view(),
                            &bias,
                            ea.as_ref(),
                            prev,
                            1,
                            &mut rng,
                            &mut work,
                        )
                        .unwrap()
                        .unwrap();
                        *counts.entry(next).or_insert(0) += 1;
                    }
                    // Verify zero-weight node 3 is never sampled in weighted case.
                    for (&node, &cnt) in &counts {
                        assert!(
                            expected.get(&node).copied().unwrap_or(0.0) > 0.0,
                            "{label} p={rf} q={iof} prev={prev:?}: sampled zero-prob node {node} ({cnt} times)"
                        );
                    }
                    for (&node, &prob) in &expected {
                        let emp = *counts.get(&node).unwrap_or(&0) as f64 / trials as f64;
                        let tol = 5.0 * (prob * (1.0 - prob) / trials as f64).sqrt() + 0.002;
                        assert!(
                            (emp - prob).abs() <= tol,
                            "{label} p={rf} q={iof} prev={prev:?} node={node}: empirical={emp:.5} expected={prob:.5} tol={tol:.5}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn noise_alias_table_matches_exact_unigram_distribution() {
        let ctl = Control::unlimited();
        // Star + tail gives strongly skewed degrees.
        let g = ugraph(8, &[(0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (5, 6), (6, 7)]);
        let mut work = Work::new(&ctl).unwrap();
        let table = AliasTable::build_noise(g.as_view(), &ctl, &mut work).unwrap();
        let raw: Vec<f64> = (0..g.n() as u32)
            .map(|u| (g.out.deg(u) as f64 + 1.0).powf(0.75))
            .collect();
        let total: f64 = raw.iter().sum();
        let trials = 60_000usize;
        let mut counts = vec![0usize; g.n()];
        let mut rng = Rng::new(99);
        for _ in 0..trials {
            counts[table.sample(&mut rng)] += 1;
        }
        for u in 0..g.n() {
            let expected = raw[u] / total;
            let emp = counts[u] as f64 / trials as f64;
            let tol = 5.0 * (expected * (1.0 - expected) / trials as f64).sqrt() + 0.002;
            assert!(
                (emp - expected).abs() <= tol,
                "node={u}: emp={emp:.5} expected={expected:.5} tol={tol:.5}"
            );
        }
    }

    #[test]
    fn fast_sigmoid_and_simd_kernels_match_reference() {
        for i in -1000..=1000 {
            let x = i as f32 * 0.01;
            let exact = 1.0 / (1.0 + (-x).exp());
            let approx = fast_sigmoid(x);
            assert!(
                (exact - approx).abs() < 4e-4,
                "x={x}: exact={exact} approx={approx}"
            );
        }
        assert_eq!(fast_sigmoid(-100.0), 0.0);
        assert_eq!(fast_sigmoid(100.0), 1.0);
        assert_eq!(fast_sigmoid(f32::NAN), 0.5);
        assert!((fast_sigmoid(SIGMOID_MAX.next_down()) - 1.0).abs() < 1e-3);

        let avx2 = has_avx2_fma();
        for d in [1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 64, 128, 131] {
            let a: Vec<f32> = (0..d).map(|i| (i as f32 * 0.13).sin()).collect();
            let b: Vec<f32> = (0..d).map(|i| (i as f32 * 0.29).cos()).collect();
            let got_dot = dot_f32(&a, &b, avx2);
            let want_dot = dot_f32_scalar(&a, &b);
            assert!(
                (got_dot - want_dot).abs() < 1e-4,
                "d={d}: got={got_dot} want={want_dot}"
            );

            let mut e_got = vec![0.25f32; d];
            let mut o_got = b.clone();
            let mut e_want = e_got.clone();
            let mut o_want = o_got.clone();
            axpy_pair_f32(&mut e_got, &mut o_got, &a, 0.037, avx2);
            axpy_pair_f32_scalar(&mut e_want, &mut o_want, &a, 0.037);
            for i in 0..d {
                assert!((e_got[i] - e_want[i]).abs() < 1e-5);
                assert!((o_got[i] - o_want[i]).abs() < 1e-5);
            }

            let mut dst_got = a.clone();
            let mut dst_want = a.clone();
            add_assign_f32(&mut dst_got, &e_got, avx2);
            add_assign_f32_scalar(&mut dst_want, &e_want);
            for i in 0..d {
                assert!((dst_got[i] - dst_want[i]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn hubs_self_loops_disconnected_and_zero_weight_rows() {
        // Hub node 0 connected to 500 leaves, self-loops on 0 and 1, disconnected nodes 501..510.
        let mut edges = vec![(0, 0), (1, 1)];
        for v in 1..=500u32 {
            edges.push((0, v));
            if v % 10 == 0 {
                edges.push((v, 1));
            }
        }
        let g = ugraph(510, &edges);
        let p = Params {
            dimension: 16,
            walk_length: 12,
            walks_per_node: 2,
            window: 3,
            return_factor: 0.5,
            in_out_factor: 2.0,
            negative_samples: 3,
            epochs: 1,
            seed: 7,
            ..Params::default()
        };
        let seq = run(&g, &p, &Control::unlimited()).unwrap();
        assert_eq!(seq.len(), 510 * 16);
        assert!(seq.iter().all(|v| v.is_finite()));
        let par = run_parallel(&g, &p, &Par::with_threads(4), &Control::unlimited()).unwrap();
        assert_eq!(par.len(), 510 * 16);
        assert!(par.iter().all(|v| v.is_finite()));

        // Weighted graph with an all-zero-weight outgoing row and a negative weight error.
        let zero_w = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2],
                src: vec![0, 1],
                dst: vec![1, 2],
                w: Some(vec![0.0, 2.5]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        let emb = run(&zero_w, &tiny_params(), &Control::unlimited()).unwrap();
        assert_eq!(emb.len(), 9);
        assert!(emb.iter().all(|v| v.is_finite()));

        let neg_w = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1],
                src: vec![0],
                dst: vec![1],
                w: Some(vec![-1.0]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        assert!(matches!(
            run(&neg_w, &tiny_params(), &Control::unlimited()),
            Err(crate::Error::Invalid(_))
        ));

        // Weighted graph edge-alias memory budget enforcement and cancellation.
        let weighted = Graph::build(
            super::super::RawEdges {
                nodes: (0..4).collect(),
                src: vec![0, 0, 1, 2, 3],
                dst: vec![1, 2, 2, 3, 0],
                w: Some(vec![1.0, 3.0, 2.0, 4.0, 1.5]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &Control::unlimited(),
        )
        .unwrap();
        // Warm the lazy incoming CSR cache so cold/warm transpose scratch does not skew peak.
        drop(weighted.inn(&Control::unlimited()).unwrap());
        let unlimited = Control::unlimited();
        let out = run(&weighted, &tiny_params(), &unlimited).unwrap();
        let retained = (out.capacity() * std::mem::size_of::<f32>()) as u64;
        assert_eq!(u64::MAX - unlimited.remaining(), retained);
        let peak = unlimited.peak();
        let exact = Control::new(Default::default(), None, peak);
        run(&weighted, &tiny_params(), &exact).unwrap();
        assert_eq!(exact.remaining(), peak - retained);
        let short = Control::new(Default::default(), None, peak - 1);
        assert!(matches!(
            run(&weighted, &tiny_params(), &short),
            Err(crate::Error::BudgetExceeded(_))
        ));
        assert_eq!(short.remaining(), peak - 1);
        for name in ["edge-alias-prob", "edge-alias-idx", "edge-alias-worklist"] {
            let ctl = Control::new(Default::default(), None, 1_000_000);
            let fail = probe::fail(name);
            assert!(
                matches!(
                    run(&weighted, &tiny_params(), &ctl),
                    Err(crate::Error::Invalid(_))
                ),
                "{name}"
            );
            drop(fail);
            assert_eq!(ctl.remaining(), 1_000_000, "{name}");
        }
    }

    #[test]
    fn parallel_budget_and_cancellation_release_all_temporaries() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let edges: Vec<(u32, u32)> = (0..100).map(|u| (u, (u + 1) % 100)).collect();
        let g = ugraph(100, &edges);
        let p = Params {
            dimension: 16,
            walk_length: 20,
            walks_per_node: 2,
            window: 3,
            negative_samples: 2,
            epochs: 1,
            seed: 11,
            ..Params::default()
        };
        let unlimited = Control::unlimited();
        let out = run_parallel(&g, &p, &Par::with_threads(4), &unlimited).unwrap();
        let retained = (out.capacity() * std::mem::size_of::<f32>()) as u64;
        assert_eq!(u64::MAX - unlimited.remaining(), retained);
        let peak = unlimited.peak();
        let exact = Control::new(Default::default(), None, peak);
        run_parallel(&g, &p, &Par::with_threads(4), &exact).unwrap();
        assert_eq!(exact.remaining(), peak - retained);
        let short = Control::new(Default::default(), None, peak - 1);
        assert!(matches!(
            run_parallel(&g, &p, &Par::with_threads(4), &short),
            Err(crate::Error::BudgetExceeded(_))
        ));
        assert_eq!(short.remaining(), peak - 1);

        // Cancel during parallel run.
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let ctl = Control::new(flag, None, 1 << 24);
        let long_p = Params {
            dimension: 16,
            walk_length: 5000,
            walks_per_node: 50,
            epochs: 10,
            ..p
        };
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            f.store(true, Ordering::Relaxed);
        });
        let res = run_parallel(&g, &long_p, &Par::with_threads(4), &ctl);
        handle.join().unwrap();
        assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
        assert_eq!(ctl.remaining(), 1 << 24);
    }

    #[test]
    fn sync_f32_slice_multi_element_rows_keep_slice_provenance() {
        let mut data = [0.0f32; 8];
        let lock = PaddedLock::new();
        let view = SyncF32Slice::from_mut(&mut data);
        let ctl = Control::unlimited();
        let mut work = Work::new(&ctl).unwrap();
        {
            let mut g = lock.lock(&mut work).unwrap();
            // SAFETY: `g` exclusively locks `view` in this test.
            let row = unsafe { view.row_mut(&mut g, 2, 4) };
            for (i, slot) in row.iter_mut().enumerate() {
                *slot = (i + 1) as f32;
            }
        }
        {
            let g = lock.lock(&mut work).unwrap();
            // SAFETY: `g` prevents concurrent writers to `view`.
            let row = unsafe { view.row(&g, 2, 4) };
            assert_eq!(row, &[1.0, 2.0, 3.0, 4.0]);
        }
        assert_eq!(data, [0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
    }

    #[test]
    fn subnormal_bias_factors_and_huge_weights_stay_unbiased_without_overflow() {
        let ctl = Control::unlimited();
        let mut work = Work::new(&ctl).unwrap();
        // Exact reviewer reproduction: 0 -> 1, 1 -> 0, 1 -> 2, p = q = 1e-310.
        let g = digraph(3, &[(0, 1), (1, 0), (1, 2)]);
        let p = Params {
            return_factor: 1e-310,
            in_out_factor: 1e-310,
            ..Params::default()
        };
        let bias = Bias::new(&p);
        let mut rng = Rng::new(42);
        let mut c0 = 0usize;
        let mut c2 = 0usize;
        for _ in 0..10_000 {
            match step(g.as_view(), &bias, None, Some(0), 1, &mut rng, &mut work)
                .unwrap()
                .unwrap()
            {
                0 => c0 += 1,
                2 => c2 += 1,
                other => panic!("unexpected target {other}"),
            }
        }
        let frac0 = c0 as f64 / 10_000.0;
        assert!(
            (frac0 - 0.5).abs() < 0.03,
            "expected ~0.50 split between 0 and 2, got c0={c0} c2={c2}"
        );

        // Extreme opposite factors where `norm_out = p / q` underflows to 0.0 on a directed
        // graph with no return edge: fallback must still emit vertex 2, not terminate early.
        let g_out = digraph(3, &[(0, 1), (1, 2)]);
        let bias_underflow = Bias::new(&Params {
            return_factor: 1e-310,
            in_out_factor: 1e300,
            ..Params::default()
        });
        assert_eq!(
            step(
                g_out.as_view(),
                &bias_underflow,
                None,
                Some(0),
                1,
                &mut rng,
                &mut work
            )
            .unwrap(),
            Some(2)
        );

        // Large `f32::MAX` weights combined with tiny finite bias factors must not overflow.
        let g_max = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2],
                src: vec![0, 1, 1],
                dst: vec![1, 0, 2],
                w: Some(vec![1.0, f32::MAX, f32::MAX]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea = EdgeAlias::build(g_max.as_view(), 2, &ctl, &mut work).unwrap();
        let mut m0 = 0usize;
        let mut m2 = 0usize;
        for _ in 0..4_000 {
            match step(
                g_max.as_view(),
                &bias,
                Some(&ea),
                Some(0),
                1,
                &mut rng,
                &mut work,
            )
            .unwrap()
            .unwrap()
            {
                0 => m0 += 1,
                2 => m2 += 1,
                other => panic!("unexpected target {other}"),
            }
        }
        assert!(
            ((m0 as f64 / 4_000.0) - 0.5).abs() < 0.04,
            "f32::MAX weights skewed: m0={m0} m2={m2}"
        );

        // Exact round-2 reviewer reproduction: directed edges `0 -> 1, 0 -> 2, 1 -> 2, 1 -> 3`,
        // step from prev=0, cur=1 with `p = f64::from_bits(1)` and `q = 0.75`. The return class
        // is absent, so active classes are common (vertex 2, weight 1) and outward (vertex 3,
        // weight 4/3), giving exact probability 3/7 for vertex 2.
        let g_absent_ret = digraph(4, &[(0, 1), (0, 2), (1, 2), (1, 3)]);
        let bias_sub = Bias::new(&Params {
            return_factor: f64::from_bits(1),
            in_out_factor: 0.75,
            ..Params::default()
        });
        let mut rng_sub = Rng::new(42);
        let mut v2 = 0usize;
        let mut v3 = 0usize;
        let trials = 20_000usize;
        for _ in 0..trials {
            match step(
                g_absent_ret.as_view(),
                &bias_sub,
                None,
                Some(0),
                1,
                &mut rng_sub,
                &mut work,
            )
            .unwrap()
            .unwrap()
            {
                2 => v2 += 1,
                3 => v3 += 1,
                other => panic!("unexpected target {other}"),
            }
        }
        let emp2 = v2 as f64 / trials as f64;
        let want2 = 3.0 / 7.0;
        assert!(
            (emp2 - want2).abs() < 0.02,
            "absent return class skewed common/outward ratio: emp={emp2:.4} expected={want2:.4} (v2={v2} v3={v3})"
        );

        // Weighted variant with absent return class and `p = f64::from_bits(1), q = 0.5`:
        // common weight 1.0 * 1 = 1.0, outward weight 2.0 * 2 = 4.0 -> expected 0.20 vs 0.80.
        let g_absent_w = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2, 3],
                src: vec![0, 0, 1, 1],
                dst: vec![1, 2, 2, 3],
                w: Some(vec![1.0, 1.0, 1.0, 2.0]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_w = EdgeAlias::build(g_absent_w.as_view(), 2, &ctl, &mut work).unwrap();
        let bias_sub_w = Bias::new(&Params {
            return_factor: f64::from_bits(1),
            in_out_factor: 0.5,
            ..Params::default()
        });
        let mut w2 = 0usize;
        for _ in 0..trials {
            if step(
                g_absent_w.as_view(),
                &bias_sub_w,
                Some(&ea_w),
                Some(0),
                1,
                &mut rng_sub,
                &mut work,
            )
            .unwrap()
            .unwrap()
                == 2
            {
                w2 += 1;
            }
        }
        let emp_w2 = w2 as f64 / trials as f64;
        assert!(
            (emp_w2 - 0.2).abs() < 0.02,
            "weighted absent return class skewed: emp={emp_w2:.4} expected=0.2000"
        );
    }

    /// Invert the SplitMix64 output mixer so tests can construct exact states for rare
    /// coin thresholds at the supported lower bound `2^-64`.
    fn invert_splitmix_mixer(mut x: u64) -> u64 {
        // Inverse of `x ^= x >> 31`
        x ^= x >> 31;
        x ^= x >> 62;
        // Inverse of `wrapping_mul(0x94D0_49BB_1331_11EB)` mod 2^64
        x = x.wrapping_mul(0x3196_42B2_D24D_8EC3);
        // Inverse of `x ^= x >> 27`
        x ^= x >> 27;
        x ^= x >> 54;
        // Inverse of `wrapping_mul(0xBF58_476D_1CE4_E5B9)` mod 2^64
        x = x.wrapping_mul(0x96DE_1B17_3F11_9089);
        // Inverse of `x ^= x >> 30`
        x ^= x >> 30;
        x ^= x >> 60;
        x
    }

    #[test]
    fn edge_alias_preserves_tiny_positive_edge_probabilities() {
        const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
        let seed_for_first_u64 =
            |target: u64| -> u64 { invert_splitmix_mixer(target).wrapping_sub(GAMMA) ^ GAMMA };
        let ctl = Control::unlimited();
        let mut work = Work::new(&ctl).unwrap();
        let bias = Bias::new(&Params::default());

        // Reviewer cases for degree 2:
        // - `w = 2^-35` (round-1 reproduction),
        // - `w = 2^-63` (`prob = 2^-62`, threshold 4),
        // - `w = 3 * 2^-66` (round-3 reproduction: `prob = 3 * 2^-65`, threshold 1).
        // Check both column placements (rare edge in column 1 and column 0) through the
        // combined single-draw alias sampler inside `step()`.
        let cases: [(&str, [f32; 2], usize, u32); 4] = [
            ("2^-35 col1", [1.0, 2.0f32.powi(-35)], 1, 2),
            ("2^-63 col1", [1.0, 2.0f32.powi(-63)], 1, 2),
            (
                "3*2^-66 col1 (thresh=1)",
                [1.0, 3.0 * 2.0f32.powi(-66)],
                1,
                2,
            ),
            (
                "3*2^-66 col0 (thresh=1)",
                [3.0 * 2.0f32.powi(-66), 1.0],
                0,
                1,
            ),
        ];
        for (label, ws, rare_col, rare_dst) in cases {
            let g = Graph::build(
                super::super::RawEdges {
                    nodes: vec![0, 1, 2],
                    src: vec![0, 0],
                    dst: vec![1, 2],
                    w: Some(ws.to_vec()),
                    symmetric: false,
                },
                super::super::Aggregate::None,
                &Par::single(),
                &ctl,
            )
            .unwrap();
            let ea = EdgeAlias::build(g.as_view(), 2, &ctl, &mut work).unwrap();
            let mut p_rare = 0.0f64;
            for j in 0..2 {
                if j == rare_col {
                    p_rare += ea.prob[j];
                }
                if ea.alias[j] as usize == rare_col {
                    p_rare += 1.0 - ea.prob[j];
                }
            }
            p_rare /= 2.0;
            let expected = (ws[rare_col] as f64) / (ws[0] as f64 + ws[1] as f64);
            assert!(
                p_rare > 0.0 && ((p_rare - expected).abs() / expected) < 1e-12,
                "{label}: lost rare edge probability: got {p_rare:e}, expected {expected:e}"
            );

            let thresh = prob_threshold_u128(ea.prob[rare_col]);
            if label.contains("thresh=1") {
                assert_eq!(thresh, 1, "{label}: expected threshold 1");
            } else {
                assert!(thresh >= 1, "{label}: threshold vanished");
            }
            let x = (((rare_col as u128) << 64).div_ceil(2)) as u64;
            let seed = seed_for_first_u64(x);
            let mut rng = Rng::new(seed);
            assert_eq!(
                step(g.as_view(), &bias, Some(&ea), None, 0, &mut rng, &mut work).unwrap(),
                Some(rare_dst),
                "{label}: combined alias draw failed to reach rare vertex {rare_dst}"
            );
        }

        // Non-power-of-two degree (`len = 3`) at the exact documented combined floor
        // `w_rare / total = 2^-64` (`prob[rare] = 3 * 2^-64`, `thresh == 3 == len`) across
        // every column placement (`frac_min(0) = 0`, `frac_min(1) = 2`, `frac_min(2) = 1`).
        let tiny_deg3 = 2.0f32.powi(-63);
        let deg3_cases: [([f32; 3], usize, u32); 3] = [
            ([tiny_deg3, 1.0, 1.0], 0, 1),
            ([1.0, tiny_deg3, 1.0], 1, 2),
            ([1.0, 1.0, tiny_deg3], 2, 3),
        ];
        for (ws, rare_col, rare_dst) in deg3_cases {
            let g = Graph::build(
                super::super::RawEdges {
                    nodes: vec![0, 1, 2, 3],
                    src: vec![0, 0, 0],
                    dst: vec![1, 2, 3],
                    w: Some(ws.to_vec()),
                    symmetric: false,
                },
                super::super::Aggregate::None,
                &Par::single(),
                &ctl,
            )
            .unwrap();
            let ea = EdgeAlias::build(g.as_view(), 3, &ctl, &mut work).unwrap();
            assert_eq!(
                prob_threshold_u128(ea.prob[rare_col]),
                3,
                "deg3 col={rare_col}: expected threshold == len (3)"
            );
            let x = (((rare_col as u128) << 64).div_ceil(3)) as u64;
            let mut rng = Rng::new(seed_for_first_u64(x));
            assert_eq!(
                step(g.as_view(), &bias, Some(&ea), None, 0, &mut rng, &mut work).unwrap(),
                Some(rare_dst),
                "deg3 col={rare_col}: combined alias draw failed to reach rare vertex {rare_dst}"
            );
        }

        // Verify `flip_prob` boundary behavior at `0.0`, `1.0`, `2^-64`, and below `2^-64`
        // (sub-precision positive values must never accept even when the raw draw is 0).
        let zero_seed = seed_for_first_u64(0);
        let mut rng_zero = Rng::new(zero_seed);
        assert!(flip_prob(&mut rng_zero, 2.0f64.powi(-64)));
        let mut rng_zero_sub = Rng::new(zero_seed);
        assert!(!flip_prob(&mut rng_zero_sub, 2.0f64.powi(-65)));
        assert!(!flip_prob(&mut rng_zero_sub, f64::from_bits(1)));
        let mut rng_nonzero = Rng::new(7);
        assert!(!flip_prob(&mut rng_nonzero, 2.0f64.powi(-64)));
        assert!(!flip_prob(&mut rng_nonzero, 0.0));
        assert!(flip_prob(&mut rng_nonzero, 1.0));
        assert!(!flip_prob(&mut rng_nonzero, f64::NAN));
    }

    #[test]
    fn extreme_bias_star_hub_accepts_via_bounded_rejection_and_rejects_zero_draw_subprecision() {
        use std::{cell::Cell, rc::Rc};

        const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
        let ctl = Control::unlimited();
        let mut work = Work::new(&ctl).unwrap();

        // Exact round-3 reviewer reproduction: unweighted bidirectional star with 100,000 leaves,
        // `p = 1.0`, `q = f64::from_bits(1)`. Stepping from leaf 1 to hub 0 gives every other
        // leaf normalized outward acceptance 1.0, so bounded rejection accepts immediately
        // without scanning all 100,000 hub neighbors.
        let leaves = 100_000usize;
        let mut src = Vec::with_capacity(leaves);
        let mut dst = Vec::with_capacity(leaves);
        for leaf in 1..=leaves as u64 {
            src.push(0);
            dst.push(leaf);
        }
        let star = Graph::build(
            super::super::RawEdges {
                nodes: (0..=leaves as u64).collect(),
                src,
                dst,
                w: None,
                symmetric: true,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let bias_out = Bias::new(&Params {
            return_factor: 1.0,
            in_out_factor: f64::from_bits(1),
            ..Params::default()
        });
        let ticks = Rc::new(Cell::new(0usize));
        let obs = ticks.clone();
        let _hook = probe::install(move |point| {
            if let probe::Point::Work("neighbor") = point {
                obs.set(obs.get() + 1);
            }
        });

        // First deterministic departure with seed 42 accepts on trial 1 (1 tick vs 100,000 scan).
        let mut rng = Rng::new(42);
        let next = step(
            star.as_view(),
            &bias_out,
            None,
            Some(1),
            0,
            &mut rng,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!(
            next != 1 && (1..=leaves as u32).contains(&next),
            "expected outward leaf from star hub, got {next}"
        );
        assert_eq!(
            ticks.get(),
            1,
            "star hub departure with dominant outward bias scanned instead of accepting trial 1"
        );

        // Repeated hub departures stay O(1) per step rather than scanning 100,000 neighbors.
        ticks.set(0);
        for _ in 0..500 {
            let x = step(
                star.as_view(),
                &bias_out,
                None,
                Some(1),
                0,
                &mut rng,
                &mut work,
            )
            .unwrap()
            .unwrap();
            assert!(x != 1 && (1..=leaves as u32).contains(&x));
        }
        assert!(
            ticks.get() <= 550,
            "500 hub departures used {} neighbor ticks (expected ~500, not 50_000_000)",
            ticks.get()
        );

        // Weighted star variant (`EdgeAlias`) also accepts via bounded rejection without scanning.
        let w_leaves = 10_000usize;
        let w_star = Graph::build(
            super::super::RawEdges {
                nodes: (0..=w_leaves as u64).collect(),
                src: vec![0; w_leaves],
                dst: (1..=w_leaves as u64).collect(),
                w: Some(vec![1.0f32; w_leaves]),
                symmetric: true,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_star = EdgeAlias::build(w_star.as_view(), w_leaves, &ctl, &mut work).unwrap();
        ticks.set(0);
        let mut wrng = Rng::new(42);
        let wnext = step(
            w_star.as_view(),
            &bias_out,
            Some(&ea_star),
            Some(1),
            0,
            &mut wrng,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!(wnext != 1 && (1..=w_leaves as u32).contains(&wnext));
        assert!(
            ticks.get() <= 64,
            "weighted star hub fell back to full scan: {} neighbor ticks",
            ticks.get()
        );

        // Positive bias factors below the 64-bit proposal coin precision (`< 2^-64`) must
        // never spuriously accept on a zero-residue draw during bounded rejection (`k > 64`):
        // construct a degree-65 absent-return row (`0 -> 1, 0 -> 2` plus `1 -> 2..=66`) with
        // `p = f64::from_bits(1), q = 0.75`, force draw #1 to have column-aligned residue 0
        // in both column 0 and column 1, and verify all 64 bounded proposals reject before
        // entering the 65-edge fallback (129 ticks unweighted, 194 ticks weighted).
        let k_rej = BOUNDED_REJECTION_TRIALS + 1;
        let mut rej_src = vec![0u64, 0];
        let mut rej_dst = vec![1u64, 2];
        let mut rej_w = vec![1.0f32, 1.0];
        for v in 2..(2 + k_rej as u64) {
            rej_src.push(1);
            rej_dst.push(v);
            rej_w.push(if v == 2 { 1.0 } else { 2.0 });
        }
        let g_absent_ret = Graph::build(
            super::super::RawEdges {
                nodes: (0..(2 + k_rej as u64)).collect(),
                src: rej_src.clone(),
                dst: rej_dst.clone(),
                w: None,
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let g_absent_ret_w = Graph::build(
            super::super::RawEdges {
                nodes: (0..(2 + k_rej as u64)).collect(),
                src: rej_src,
                dst: rej_dst,
                w: Some(rej_w),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_absent = EdgeAlias::build(g_absent_ret_w.as_view(), k_rej, &ctl, &mut work).unwrap();
        let bias_sub = Bias::new(&Params {
            return_factor: f64::from_bits(1),
            in_out_factor: 0.75,
            ..Params::default()
        });
        assert_eq!(bias_sub.thresh_common, 0);
        assert_eq!(bias_sub.thresh_out, 0);
        assert!(!residue_accepts(0, k_rej, 0));
        assert!(!subinterval_accepts(0, 1u128 << 64, 0));

        let raw_col1_zero_res = ((1u128 << 64).div_ceil(k_rej as u128)) as u64;
        for raw_zero_res in [0u64, raw_col1_zero_res] {
            let seed_zero_res = invert_splitmix_mixer(raw_zero_res).wrapping_sub(GAMMA) ^ GAMMA;
            let mut check_rng = Rng::new(seed_zero_res);
            assert_eq!(check_rng.next_u64(), raw_zero_res);

            ticks.set(0);
            let mut zrng = Rng::new(seed_zero_res);
            let picked = step(
                g_absent_ret.as_view(),
                &bias_sub,
                None,
                Some(0),
                1,
                &mut zrng,
                &mut work,
            )
            .unwrap()
            .unwrap();
            assert!((2..(2 + k_rej as u32)).contains(&picked));
            assert_eq!(
                ticks.get(),
                BOUNDED_REJECTION_TRIALS + k_rej,
                "unweighted raw={raw_zero_res:#x}: expected 64 rejected proposals + 65 fallback ticks (got {})",
                ticks.get()
            );

            ticks.set(0);
            let mut wzrng = Rng::new(seed_zero_res);
            let wpicked = step(
                g_absent_ret_w.as_view(),
                &bias_sub,
                Some(&ea_absent),
                Some(0),
                1,
                &mut wzrng,
                &mut work,
            )
            .unwrap()
            .unwrap();
            assert!((2..(2 + k_rej as u32)).contains(&wpicked));
            assert_eq!(
                ticks.get(),
                BOUNDED_REJECTION_TRIALS + 2 * k_rej,
                "weighted raw={raw_zero_res:#x}: expected 64 rejected proposals + 65 max_w + 65 fallback ticks (got {})",
                ticks.get()
            );
        }
    }

    #[test]
    fn second_hop_rare_bias_transition_is_reachable_in_rejection_and_fallback() {
        use std::{cell::Cell, rc::Rc};

        const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
        let seed_for_first_u64 =
            |target: u64| -> u64 { invert_splitmix_mixer(target).wrapping_sub(GAMMA) ^ GAMMA };
        let ctl = Control::unlimited();
        let mut work = Work::new(&ctl).unwrap();
        let q_rare = 3.0 * 2.0f64.powi(-65);
        let bias = Bias::new(&Params {
            return_factor: 1.0,
            in_out_factor: q_rare,
            ..Params::default()
        });
        assert_eq!(bias.thresh_common, 1);
        assert_eq!(bias.thresh_out, 1u128 << 64);

        let ticks = Rc::new(Cell::new(0usize));
        let obs = ticks.clone();
        let _hook = probe::install(move |point| {
            if let probe::Point::Work("neighbor") = point {
                obs.set(obs.get() + 1);
            }
        });

        // 1. Exact round-4 reviewer fixture: unweighted `0 -> 1, 0 -> 3, 1 -> 2, 1 -> 3`,
        //    stepping `0 -> 1` with `p = 1, q = 3 * 2^-65`. Common node 3 is in column 1
        //    with exact transition probability `q / (1 + q) > 2^-64`.
        let g_r4 = digraph(4, &[(0, 1), (0, 3), (1, 2), (1, 3)]);
        let seed_col1 = seed_for_first_u64(1u64 << 63);
        ticks.set(0);
        let mut rng = Rng::new(seed_col1);
        assert_eq!(
            step(g_r4.as_view(), &bias, None, Some(0), 1, &mut rng, &mut work).unwrap(),
            Some(3),
            "unweighted second-hop common node 3 (column 1, thresh=1) was unreachable"
        );
        assert_eq!(ticks.get(), 1);

        // Also check column-0 placement (`0 -> 1, 0 -> 2, 1 -> 2, 1 -> 3`, common node 2).
        let g_col0 = digraph(4, &[(0, 1), (0, 2), (1, 2), (1, 3)]);
        let seed_col0 = seed_for_first_u64(0);
        ticks.set(0);
        let mut rng0 = Rng::new(seed_col0);
        assert_eq!(
            step(
                g_col0.as_view(),
                &bias,
                None,
                Some(0),
                1,
                &mut rng0,
                &mut work
            )
            .unwrap(),
            Some(2),
            "unweighted second-hop common node 2 (column 0, thresh=1) was unreachable"
        );
        assert_eq!(ticks.get(), 1);

        // 2. Non-power-of-two degree 3 (`1 -> 2, 1 -> 3, 1 -> 4`, common node 3 in column 1
        //    where `frac_min(1) = 2 >= thresh_common = 1`): column-aligned residue still
        //    reaches node 3 on trial 1.
        let g_deg3 = digraph(5, &[(0, 1), (0, 3), (1, 2), (1, 3), (1, 4)]);
        let raw_deg3_col1 = ((1u128 << 64).div_ceil(3)) as u64;
        ticks.set(0);
        let mut rng3 = Rng::new(seed_for_first_u64(raw_deg3_col1));
        assert_eq!(
            step(
                g_deg3.as_view(),
                &bias,
                None,
                Some(0),
                1,
                &mut rng3,
                &mut work
            )
            .unwrap(),
            Some(3),
            "degree-3 non-power-of-two common node 3 (column 1, thresh=1) was unreachable"
        );
        assert_eq!(ticks.get(), 1);

        // 3. Weighted variants of the exact 4-edge fixture (both equal and skewed edge weights).
        for weights in [[1.0f32, 1.0, 1.0, 1.0], [1.0f32, 1.0, 1.0, 0.5]] {
            let gw = Graph::build(
                super::super::RawEdges {
                    nodes: vec![0, 1, 2, 3],
                    src: vec![0, 0, 1, 1],
                    dst: vec![1, 3, 2, 3],
                    w: Some(weights.to_vec()),
                    symmetric: false,
                },
                super::super::Aggregate::None,
                &Par::single(),
                &ctl,
            )
            .unwrap();
            let ea = EdgeAlias::build(gw.as_view(), 2, &ctl, &mut work).unwrap();
            ticks.set(0);
            let mut wrng = Rng::new(seed_col1);
            assert_eq!(
                step(
                    gw.as_view(),
                    &bias,
                    Some(&ea),
                    Some(0),
                    1,
                    &mut wrng,
                    &mut work
                )
                .unwrap(),
                Some(3),
                "weighted second-hop (weights={weights:?}) common node 3 was unreachable"
            );
            assert_eq!(ticks.get(), 1);
        }

        // 4. Direct fallback check on the exact 4-edge fixture: descending class order +
        //    `reservoir_replace` preserves common node 3 instead of rounding `1.0 + q` to `1.0`.
        let range = g_r4.as_view().out.range(1);
        let row = &g_r4.as_view().out.adj[range];
        let mut fb_rng = Rng::new(seed_for_first_u64(0));
        assert_eq!(
            step_fallback(g_r4.as_view(), &bias, 0, 1, row, &mut fb_rng, &mut work).unwrap(),
            Some(3),
            "fallback class selection dropped rare common node 3 at q = 3 * 2^-65"
        );

        // 5. `reservoir_replace` preserves tiny items in both insertion orders.
        let mut r_after = Rng::new(seed_for_first_u64(0));
        assert!(reservoir_replace(&mut r_after, 1.0, q_rare));
        let mut r_before = Rng::new(seed_for_first_u64(0));
        assert!(!reservoir_replace(&mut r_before, q_rare, 1.0));

        // 6. Exact round-5 reviewer fixture: weighted `0 -> 1 (1), 0 -> 3 (1), 1 -> 2 (1),
        //    1 -> 3 (2)` (plus reversed outgoing edge order) with `p = 1, q = 3 * 2^-66`.
        //    Common node 3 has `thresh_common == 0` yet exact transition probability
        //    `2q / (1 + 2q) > 2^-64`; verify end-to-end reachability through `step()`.
        let q_r5 = 3.0 * 2.0f64.powi(-66);
        let bias_r5 = Bias::new(&Params {
            return_factor: 1.0,
            in_out_factor: q_r5,
            ..Params::default()
        });
        assert_eq!(bias_r5.thresh_common, 0);
        assert_eq!(bias_r5.thresh_out, 1u128 << 64);

        for (label, dsts, ws) in [
            ("r5 exact [1,2]", [1u64, 3, 2, 3], [1.0f32, 1.0, 1.0, 2.0]),
            (
                "r5 reversed [2,1]",
                [1u64, 3, 3, 2],
                [1.0f32, 1.0, 2.0, 1.0],
            ),
        ] {
            let g_r5 = Graph::build(
                super::super::RawEdges {
                    nodes: vec![0, 1, 2, 3],
                    src: vec![0, 0, 1, 1],
                    dst: dsts.to_vec(),
                    w: Some(ws.to_vec()),
                    symmetric: false,
                },
                super::super::Aggregate::None,
                &Par::single(),
                &ctl,
            )
            .unwrap();
            let ea_r5 = EdgeAlias::build(g_r5.as_view(), 2, &ctl, &mut work).unwrap();
            let mut r5_rng = Rng::new(seed_for_first_u64(0));
            assert_eq!(
                step(
                    g_r5.as_view(),
                    &bias_r5,
                    Some(&ea_r5),
                    Some(0),
                    1,
                    &mut r5_rng,
                    &mut work
                )
                .unwrap(),
                Some(3),
                "{label}: end-to-end step() failed to reach common node 3 at q = 3 * 2^-66"
            );
        }

        // Unweighted multi-edge amplification at `q = 3 * 2^-66`: `1 -> 2` (outward),
        // `1 -> 3, 1 -> 4` (common) has total common probability `2q / (1 + 2q) > 2^-64`.
        // The single-draw small-row fallback accumulates the fractional common mass across
        // both edges so draw #1 == 0 selects the common class end-to-end through `step()`.
        let g_r5_unw = digraph(5, &[(0, 1), (0, 3), (0, 4), (1, 2), (1, 3), (1, 4)]);
        let mut r5_unw_rng = Rng::new(seed_for_first_u64(0));
        let picked_unw = step(
            g_r5_unw.as_view(),
            &bias_r5,
            None,
            Some(0),
            1,
            &mut r5_unw_rng,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!(
            picked_unw == 3 || picked_unw == 4,
            "unweighted multi-edge amplification at q = 3 * 2^-66 failed to reach common class: got {picked_unw}"
        );

        // 7. Exact round-6 reviewer fixture: absent globally dominant return class with
        //    weighted `0 -> 1 (1), 0 -> 3 (1), 1 -> 2 (1), 1 -> 3 (1.5)`, `q = 3 * 2^-66`,
        //    `p = 33 * q / 64`. Common node 3 has `thresh_common == 0` under global `p`
        //    normalization yet exact active probability `1.5q / (1 + 1.5q) > 2^-64`.
        let p_r6 = (33.0 * q_r5) / 64.0;
        let bias_r6 = Bias::new(&Params {
            return_factor: p_r6,
            in_out_factor: q_r5,
            ..Params::default()
        });
        assert_eq!(bias_r6.thresh_return, 1u128 << 64);
        assert_eq!(bias_r6.thresh_common, 0);
        assert!(bias_r6.has_zero_thresh);

        let g_r6 = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2, 3],
                src: vec![0, 0, 1, 1],
                dst: vec![1, 3, 2, 3],
                w: Some(vec![1.0f32, 1.0, 1.0, 1.5]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_r6 = EdgeAlias::build(g_r6.as_view(), 2, &ctl, &mut work).unwrap();
        let mut r6_rng = Rng::new(seed_for_first_u64(0));
        assert_eq!(
            step(
                g_r6.as_view(),
                &bias_r6,
                Some(&ea_r6),
                Some(0),
                1,
                &mut r6_rng,
                &mut work
            )
            .unwrap(),
            Some(3),
            "round-6 absent-return weighted fixture failed to reach common node 3 through step()"
        );

        // 8. Exact round-7 reviewer fixture: degree-3 weighted all-outward row
        //    `0 -> 1 (1), 1 -> 2 (7 * 2^-65), 1 -> 3 (1), 1 -> 4 (2)` with `p = 1, q = 2^-140`.
        //    Node 2 has transition probability `w / (3 + w) > 2^-64`; verify end-to-end `step()`
        //    reaches node 2 from draw 0, and also when the rare edge is placed after larger edges.
        let w_r7 = 7.0 * 2.0f32.powi(-65);
        let bias_r7 = Bias::new(&Params {
            return_factor: 1.0,
            in_out_factor: 2.0f64.powi(-140),
            ..Params::default()
        });
        assert!(bias_r7.has_zero_thresh);
        let g_r7 = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2, 3, 4],
                src: vec![0, 1, 1, 1],
                dst: vec![1, 2, 3, 4],
                w: Some(vec![1.0f32, w_r7, 1.0, 2.0]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_r7 = EdgeAlias::build(g_r7.as_view(), 3, &ctl, &mut work).unwrap();
        let mut r7_rng = Rng::new(seed_for_first_u64(0));
        assert_eq!(
            step(
                g_r7.as_view(),
                &bias_r7,
                Some(&ea_r7),
                Some(0),
                1,
                &mut r7_rng,
                &mut work
            )
            .unwrap(),
            Some(2),
            "round-7 degree-3 weighted fixture failed to reach rare outward node 2 from draw 0"
        );
        // Also verify when the rare edge appears AFTER the weight-1 and weight-2 edges
        // (`1 -> 2 (1), 1 -> 3 (2), 1 -> 4 (w_r7)`): exact split accumulator keeps its slot
        // right after node 2's 1/3 slot without cumulative floating-point loss.
        let g_r7_last = Graph::build(
            super::super::RawEdges {
                nodes: vec![0, 1, 2, 3, 4],
                src: vec![0, 1, 1, 1],
                dst: vec![1, 2, 3, 4],
                w: Some(vec![1.0f32, 1.0, 2.0, w_r7]),
                symmetric: false,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_r7_last = EdgeAlias::build(g_r7_last.as_view(), 3, &ctl, &mut work).unwrap();
        let third_slot = ((0.5f64 / 1.5f64) * 18_446_744_073_709_551_616.0) as u64;
        let mut r7_last_rng = Rng::new(seed_for_first_u64(third_slot));
        assert_eq!(
            step(
                g_r7_last.as_view(),
                &bias_r7,
                Some(&ea_r7_last),
                Some(0),
                1,
                &mut r7_last_rng,
                &mut work
            )
            .unwrap(),
            Some(4),
            "round-7 degree-3 weighted fixture (rare edge last) failed to reach node 4"
        );

        // 9. Exact round-8 reviewer fixture: unweighted interleaved bias classes
        //    `2 -> {0, 1, 3}`, `0 -> {1, 2, 3, 4}`, stepping `prev = 2, cur = 0` with
        //    `p = 1, q = 5 * 2^-67`. Sorted CSR row is `[1 (common), 2 (return), 3 (common),
        //    4 (outward)]`. Return has `0.625` slots (`< 1`) while common has `1.25` slots
        //    (`>= 1`). Class-grouped accumulation prevents fractional carry from letting
        //    return steal common's slot: draw `0` selects `{1, 3}` and draw `1` selects `4`.
        let g_r8 = digraph(5, &[(2, 0), (2, 1), (2, 3), (0, 1), (0, 2), (0, 3), (0, 4)]);
        let bias_r8 = Bias::new(&Params {
            return_factor: 1.0,
            in_out_factor: 5.0 * 2.0f64.powi(-67),
            ..Params::default()
        });
        assert!(bias_r8.has_zero_thresh);
        let mut r8_rng0 = Rng::new(seed_for_first_u64(0));
        let r8_pick0 = step(
            g_r8.as_view(),
            &bias_r8,
            None,
            Some(2),
            0,
            &mut r8_rng0,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!(
            r8_pick0 == 1 || r8_pick0 == 3,
            "round-8 interleaved fixture: expected common class {{1, 3}} on draw 0, got {r8_pick0}"
        );
        let mut r8_rng1 = Rng::new(seed_for_first_u64(1));
        assert_eq!(
            step(
                g_r8.as_view(),
                &bias_r8,
                None,
                Some(2),
                0,
                &mut r8_rng1,
                &mut work
            )
            .unwrap(),
            Some(4),
            "round-8 interleaved fixture: expected outward node 4 on draw 1 (return must get 0 slots)"
        );

        // 10. Large star hub (`k > 64`) with `p = 1, q = 3 * 2^-66` still stays on the O(1)
        //     bounded rejection path (1 neighbor tick instead of scanning 10,000 leaves).
        let star_leaves = 10_000usize;
        let star_q = Graph::build(
            super::super::RawEdges {
                nodes: (0..=star_leaves as u64).collect(),
                src: vec![0; star_leaves],
                dst: (1..=star_leaves as u64).collect(),
                w: Some(vec![1.0f32; star_leaves]),
                symmetric: true,
            },
            super::super::Aggregate::None,
            &Par::single(),
            &ctl,
        )
        .unwrap();
        let ea_star_q = EdgeAlias::build(star_q.as_view(), star_leaves, &ctl, &mut work).unwrap();
        ticks.set(0);
        let mut star_rng = Rng::new(42);
        let star_next = step(
            star_q.as_view(),
            &bias_r5,
            Some(&ea_star_q),
            Some(1),
            0,
            &mut star_rng,
            &mut work,
        )
        .unwrap()
        .unwrap();
        assert!(star_next != 1 && (1..=star_leaves as u32).contains(&star_next));
        assert_eq!(
            ticks.get(),
            1,
            "weighted star hub at q = 3 * 2^-66 scanned instead of accepting trial 1"
        );
    }

    #[test]
    fn stripe_lock_wait_observes_cancellation_timeout_and_peer_stop() {
        use std::sync::{Arc, mpsc};
        use std::time::{Duration, Instant};

        // Part 1: continuously held stripe — bounded deadline prevents hanging if broken.
        for mode in ["cancel", "timeout", "peer-stop"] {
            let lock = Arc::new(PaddedLock::new());
            let holder_ctl = Control::unlimited();
            let mut holder_work = Work::new(&holder_ctl).unwrap();
            let held = lock.lock(&mut holder_work).unwrap();

            let flag = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));
            let deadline = (mode == "timeout").then(|| Instant::now() + Duration::from_millis(40));
            let waiter_ctl = Control::new(flag.clone(), deadline, u64::MAX);
            let (entered_tx, entered_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let lock_w = lock.clone();
            let stop_w = stop.clone();

            let waiter = std::thread::spawn(move || {
                let mut wwork = Work::with_stop(&waiter_ctl, &stop_w).unwrap();
                entered_tx.send(()).unwrap();
                let res = lock_w.lock(&mut wwork).map(drop);
                let _ = done_tx.send(res);
            });

            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            match mode {
                "cancel" => flag.store(true, Ordering::Relaxed),
                "peer-stop" => stop.store(true, Ordering::Release),
                "timeout" => {}
                _ => unreachable!(),
            }
            // Bounded wait WHILE `held` is STILL held; drop `held` before asserting on timeout
            // so a failure cannot deadlock the test harness.
            let recv = done_rx.recv_timeout(Duration::from_secs(2));
            drop(held);
            waiter.join().unwrap();
            let res = recv.unwrap_or_else(|_| {
                panic!("waiter did not observe {mode} within 2s while stripe remained held")
            });
            match mode {
                "timeout" => assert!(matches!(res, Err(crate::Error::Timeout)), "{mode}: {res:?}"),
                _ => assert!(
                    matches!(res, Err(crate::Error::Cancelled)),
                    "{mode}: {res:?}"
                ),
            }
        }

        // Part 2: lock-handoff contention — even when `self.0.load` sees `false` at a handoff
        // boundary (no continuous hold), the outer retry loop charges `work.tick("lock-wait")`
        // and observes cancellation before retrying CAS.
        let lock = PaddedLock::new();
        let flag2 = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::new(AtomicBool::new(false));
        let ctl2 = Control::new(flag2.clone(), None, u64::MAX);
        let mut wwork2 = Work::with_stop(&ctl2, &stop2).unwrap();
        wwork2.left = 1;
        flag2.store(true, Ordering::Relaxed);
        let contended_res = lock.lock_contended(&mut wwork2).map(drop);
        assert!(
            matches!(contended_res, Err(crate::Error::Cancelled)),
            "lock_contended missed cancellation on unheld handoff retry: {contended_res:?}"
        );
        // Also verify peer-stop on the outer retry loop at a handoff boundary.
        let ctl3 = Control::unlimited();
        let stop3 = Arc::new(AtomicBool::new(false));
        let mut wwork3 = Work::with_stop(&ctl3, &stop3).unwrap();
        wwork3.left = 1;
        stop3.store(true, Ordering::Release);
        let contended_stop = lock.lock_contended(&mut wwork3).map(drop);
        assert!(
            matches!(contended_stop, Err(crate::Error::Cancelled)),
            "lock_contended missed peer-stop on handoff retry: {contended_stop:?}"
        );
    }
}
