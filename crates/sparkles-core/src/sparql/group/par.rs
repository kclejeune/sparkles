//! Parallel eager grouping over Rayon partitions.
//!
//! Three strategies share the same accumulators and exact single-pass semantics:
//!
//! 1. **Contiguous range-split with [`Accumulator::merge`]** for ungrouped queries and
//!    low-cardinality groupings whose aggregates are all mergeable. Each worker folds a
//!    contiguous slice of input rows without scattering them, then merges the local
//!    states in slice order, which preserves global first-appearance key order. If a
//!    `SUM` or `AVG` merge is refused to preserve exact rounding or overflow semantics,
//!    only that aggregate is re-folded sequentially using the already-built group index.
//! 2. **Value-hash-partitioned `DISTINCT` for zero-key and low-cardinality/skewed groupings**
//!    containing `COUNT(DISTINCT ...)`, `SUM(DISTINCT ...)`, `AVG(DISTINCT ...)`,
//!    `MIN`/`MAX`/`SAMPLE(DISTINCT ...)`, or `COUNT(DISTINCT *)`. Group keys and
//!    range-mergeable aggregates fold in contiguous slices, while each `DISTINCT`
//!    aggregate scatters bounded stripes of values (or `(group, value)` / full-row hashes)
//!    across disjoint value-hash partitions so workers deduplicate in parallel and merge
//!    deterministically. Any non-associative or order-sensitive aggregate falls back to
//!    re-folding only that aggregate over the built group index.
//! 3. **Key-hash partitioning** for medium- and high-cardinality groupings and groupings
//!    that hold non-mergeable running aggregates (`DISTINCT`, ARQ statistics). Workers
//!    bucket row indices by a hash of the group keys in one parallel pass; each partition
//!    then folds its disjoint keys in original row order with no cross-partition merge,
//!    and the finished groups are assembled in exact first-appearance order.

use super::acc::{
    Accumulator, Arg, Batch, FinishMemory, Running, hbtable_backing_for_buckets,
    hbtable_next_backing, vec_overlap,
};
use super::op::compute_column;
use super::op::{
    BatchBudget, CHUNK_ROWS, Index, RETAIN_STEP, Source, accumulator, accumulators,
    group_bytes_per_entry, sources_of, whole_sequential_with_computed,
};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx, RetainedCharge, table_bytes};
use crate::sparql::exec::{PAR_MIN_LEN, PAR_THRESHOLD, stat_aggregate};
use crate::sparql::exprcache::Report as ExprReport;
use crate::sparql::plan::Agg;
use crate::sparql::table::{Table, VarId};
use hashbrown::HashTable;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use spargebra::algebra::AggregateFunction;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Smallest eager input that enters parallel grouping.
pub(super) const PAR_GROUP_THRESHOLD: usize = PAR_THRESHOLD;

/// Rows sampled evenly across the input to distinguish tiny-cardinality groupings
/// (range-split + `merge`) from medium/high-cardinality groupings (key-hash partitions).
const SAMPLE_ROWS: usize = 256;

/// Maximum distinct keys seen in the sample to attempt contiguous range-split + `merge`.
const RANGE_SPLIT_SAMPLE_DISTINCT: usize = 64;

/// Maximum distinct keys seen in the sample (without skew) to prefer value-hash-partitioned
/// `DISTINCT` over group-key-hash partitioning.
const LOW_CARD_DISTINCT_MAX_KEYS: usize = 16;

/// Per-worker group cap in range-split and low-cardinality `DISTINCT` before aborting to
/// key-hash partitioning.
const RANGE_SPLIT_MAX_GROUPS: usize = 2_048;

/// Rows per L1-friendly folding chunk inside a hash partition.
const HASH_PART_CHUNK_ROWS: usize = 4_096;

/// Bounds on the power-of-two hash partition count.
const MIN_HASH_PARTS: usize = 4;
const MAX_HASH_PARTS: usize = 64;

use crate::sparql::ctx::is_memory_refusal as is_memory_budget_error;
use crate::sparql::distinct::mix64;

/// Bounded stripe size (rows) for value-hash-partitioned `DISTINCT` scatter buffers.
const MIN_DISTINCT_STRIPE_ROWS: usize = 4_096;
const MAX_DISTINCT_STRIPE_ROWS: usize = 65_536;

/// Fresh-value batch size flushed to a partition's `SUM`/`AVG` accumulator.
const DISTINCT_FLUSH_BATCH: usize = 1_024;

/// Migrated entries processed per cancellation/peer-abort poll during dedup table rehash.
const REHASH_POLL_STEP: usize = 1_024;

/// Upper bound on buckets per sub-table inside a partition dedup set. Keeping each
/// sub-table at most 65,536 buckets bounds every `HashTable::with_capacity` control-byte
/// initialization to ~64 KiB between cancellation/peer-abort checks.
const DEDUP_SHARD_MAX_BUCKETS: usize = 65_536;

/// Maximum entries a single capped sub-table holds at hashbrown's 7/8 load factor (57,344).
const DEDUP_SHARD_MAX_CAP: usize = DEDUP_SHARD_MAX_BUCKETS - (DEDUP_SHARD_MAX_BUCKETS / 8);

/// Bit shift selecting the sub-table shard from a 64-bit hash: uses bits `16..32`, which
/// are disjoint from per-shard bucket indexing (`0..16`), partition routing (`part_of`,
/// `32..38`), and hashbrown's top-7 `h2` tag (`57..63`).
const DEDUP_SHARD_HASH_SHIFT: u32 = 16;

/// Maximum directory shard count (`2^16 = 65,536`, covering bits `16..32`), ensuring
/// directory doubling always terminates even under pathological hash collisions.
const DEDUP_MAX_SHARDS: usize = 1 << 16;

/// Sentinel partition tag for `Id::UNDEF` arguments routed out of value-hash dedup sets.
const UNDEF_PART: u8 = u8::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchPath {
    Sequential,
    RangeSplit,
    LowCardDistinct,
    KeyHash,
}

#[cfg(test)]
mod slot_test_hook {
    use super::Ctx;
    use std::sync::{Arc, Mutex};

    type HookFn = Arc<dyn Fn(u8, usize, usize, u64) + Send + Sync>;

    static HOOKS: Mutex<Vec<(usize, HookFn)>> = Mutex::new(Vec::new());

    pub(crate) struct Guard {
        ctx_addr: usize,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Ok(mut hooks) = HOOKS.lock() {
                hooks.retain(|(addr, _)| *addr != self.ctx_addr);
            }
        }
    }

    pub(crate) fn install(
        ctx: &Ctx,
        f: impl Fn(u8, usize, usize, u64) + Send + Sync + 'static,
    ) -> Guard {
        let ctx_addr = std::ptr::from_ref(ctx) as usize;
        HOOKS.lock().unwrap().push((ctx_addr, Arc::new(f)));
        Guard { ctx_addr }
    }

    #[inline]
    pub(crate) fn observe(ctx: &Ctx, phase: u8, chunk_len: usize, slot_cap: usize) {
        let ctx_addr = std::ptr::from_ref(ctx) as usize;
        let hook = {
            let hooks = HOOKS.lock().unwrap();
            hooks
                .iter()
                .find(|(addr, _)| *addr == ctx_addr)
                .map(|(_, f)| Arc::clone(f))
        };
        if let Some(f) = hook {
            f(phase, chunk_len, slot_cap, ctx.live_bytes());
        }
    }
}

#[cfg(test)]
pub(crate) const SCATTERED: u8 = 4;
#[cfg(test)]
pub(crate) const FOLDING: u8 = 5;
#[cfg(test)]
pub(crate) const ASSEMBLING: u8 = 6;

/// Call `f` at the test points of a parallel grouping in `ctx`, with the phase: 1 to 3 are
/// those of the low-cardinality `DISTINCT` path, and the key-hash path has [`SCATTERED`],
/// [`FOLDING`] and [`ASSEMBLING`].
#[cfg(test)]
pub(crate) fn observe_low_card_distinct_slot_chunks(
    ctx: &Ctx,
    f: impl Fn(u8, usize, usize, u64) + Send + Sync + 'static,
) -> slot_test_hook::Guard {
    slot_test_hook::install(ctx, f)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParAggKind {
    /// Non-distinct mergeable aggregate, plus `SAMPLE(DISTINCT)` (unconditionally
    /// identical to `SAMPLE`) and `MIN(DISTINCT)`/`MAX(DISTINCT)` (identical to
    /// `MIN`/`MAX` when `has_best_hazard()` is false; otherwise re-folded with `Distinct`).
    RangeMergeable,
    /// `COUNT(DISTINCT expr)`, `SUM(DISTINCT expr)`, `AVG(DISTINCT expr)`:
    /// deduplicated across disjoint value-hash partitions and merged deterministically.
    ValueDistinct,
    /// `COUNT(DISTINCT *)`:
    /// deduplicated across disjoint full-row-hash partitions and merged deterministically.
    StarDistinct,
    /// Non-mergeable aggregates requiring exact input order (`GROUP_CONCAT(DISTINCT)`,
    /// ARQ statistics): re-folded sequentially over the built group index.
    SerialRefold,
}

fn classify_agg(agg: &Agg) -> ParAggKind {
    if stat_aggregate(&agg.func).is_some() {
        return ParAggKind::SerialRefold;
    }
    if !agg.distinct {
        return ParAggKind::RangeMergeable;
    }
    match &agg.func {
        AggregateFunction::Count if agg.expr.is_none() => ParAggKind::StarDistinct,
        AggregateFunction::Count | AggregateFunction::Sum | AggregateFunction::Avg => {
            ParAggKind::ValueDistinct
        }
        AggregateFunction::Min | AggregateFunction::Max | AggregateFunction::Sample => {
            ParAggKind::RangeMergeable
        }
        AggregateFunction::GroupConcat { .. } | AggregateFunction::Custom(_) => {
            ParAggKind::SerialRefold
        }
    }
}

#[inline]
fn value_hash_single(id: Id) -> u64 {
    mix64(id.0)
}

#[inline]
fn value_hash_grouped(slot: u32, id: Id) -> u64 {
    mix64(mix64(id.0) ^ u64::from(slot))
}

/// Extract the partition index from middle hash bits (`32..38`) so it stays disjoint from
/// both hashbrown's low bucket-index bits and its top-7-bit SIMD control tags.
#[inline]
fn part_of(h: u64, part_mask: usize) -> usize {
    ((h >> 32) as usize) & part_mask
}

#[inline]
fn full_row_hash(table: &Table, row: usize) -> u64 {
    match table.cols.as_slice() {
        [c0] => mix64(c0[row].0),
        [c0, c1] => mix64(mix64(c0[row].0) ^ c1[row].0),
        cols => crate::sparql::cursor::row_hash(0, cols.iter().map(|c| c[row])),
    }
}

#[inline]
fn rows_equal(table: &Table, a: usize, b: usize) -> bool {
    match table.cols.as_slice() {
        [c0] => c0[a] == c0[b],
        [c0, c1] => c0[a] == c0[b] && c1[a] == c1[b],
        cols => cols.iter().all(|c| c[a] == c[b]),
    }
}

#[inline]
fn lookup_group_slot(
    table: &Table,
    key_cols: &[Option<usize>],
    index: &Index,
    row: usize,
    key_buf: &mut [Id],
) -> u32 {
    if let [Some(c)] = key_cols {
        let Index::One(map) = index else {
            unreachable!("a one-key index")
        };
        return *map.get(&table.cols[*c][row]).expect("group indexed");
    }
    for (k, col) in key_buf.iter_mut().zip(key_cols) {
        *k = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
    }
    match index {
        Index::One(map) => *map.get(&key_buf[0]).expect("group indexed"),
        Index::Many(map) => *map.get(key_buf).expect("group indexed"),
    }
}

struct KeySample {
    distinct: usize,
    max_freq: usize,
    sampled: usize,
}

fn sample_key_stats(table: &Table, key_cols: &[Option<usize>], limit: usize) -> KeySample {
    let step = (table.len / SAMPLE_ROWS).max(1);
    let mut sampled = 0usize;
    match key_cols {
        [Some(col)] => {
            let col = &table.cols[*col];
            let mut seen: FxHashMap<Id, usize> = FxHashMap::default();
            let mut row = 0;
            while row < table.len {
                sampled += 1;
                *seen.entry(col[row]).or_insert(0) += 1;
                if seen.len() > limit {
                    return KeySample {
                        distinct: seen.len(),
                        max_freq: seen.values().copied().max().unwrap_or(0),
                        sampled,
                    };
                }
                row += step;
            }
            KeySample {
                distinct: seen.len(),
                max_freq: seen.values().copied().max().unwrap_or(0),
                sampled,
            }
        }
        [Some(c0), Some(c1)] => {
            let (col0, col1) = (&table.cols[*c0], &table.cols[*c1]);
            let mut seen: FxHashMap<(Id, Id), usize> = FxHashMap::default();
            let mut row = 0;
            while row < table.len {
                sampled += 1;
                *seen.entry((col0[row], col1[row])).or_insert(0) += 1;
                if seen.len() > limit {
                    return KeySample {
                        distinct: seen.len(),
                        max_freq: seen.values().copied().max().unwrap_or(0),
                        sampled,
                    };
                }
                row += step;
            }
            KeySample {
                distinct: seen.len(),
                max_freq: seen.values().copied().max().unwrap_or(0),
                sampled,
            }
        }
        _ => {
            let mut seen: FxHashMap<Vec<Id>, usize> = FxHashMap::default();
            let mut key = vec![Id::UNDEF; key_cols.len()];
            let mut row = 0;
            while row < table.len {
                sampled += 1;
                for (slot, col) in key.iter_mut().zip(key_cols) {
                    *slot = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
                }
                if let Some(count) = seen.get_mut(&key) {
                    *count += 1;
                } else {
                    seen.insert(key.clone(), 1);
                    if seen.len() > limit {
                        return KeySample {
                            distinct: seen.len(),
                            max_freq: seen.values().copied().max().unwrap_or(0),
                            sampled,
                        };
                    }
                }
                row += step;
            }
            KeySample {
                distinct: seen.len(),
                max_freq: seen.values().copied().max().unwrap_or(0),
                sampled,
            }
        }
    }
}

enum WorkerErr {
    Real(Error),
    Memory,
    TooManyGroups,
    Aborted,
}

impl WorkerErr {
    fn from_error(err: Error, abort: &AtomicBool) -> Self {
        abort.store(true, Ordering::Relaxed);
        if is_memory_budget_error(&err) {
            Self::Memory
        } else {
            Self::Real(err)
        }
    }
}

type ExprScratch<'a> = Option<(Vec<Option<Vec<Id>>>, Option<Charge<'a>>)>;

/// Zero-sized placeholder used while temporarily taking an accumulator out of
/// `LocalState::accs` to borrow the remaining fields mutably without heap allocation.
struct NoopAcc;

impl Accumulator for NoopAcc {
    fn init(&mut self, _groups: usize) {}

    fn add_batch(
        &mut self,
        _ctx: &Ctx,
        _batch: &Batch<'_>,
        _slots: &[u32],
        _budget: &mut BatchBudget<'_>,
    ) -> Result<()> {
        unreachable!("NoopAcc is a temporary swap placeholder")
    }

    fn finish(&mut self, _ctx: &Ctx, _group: usize) -> Result<Id> {
        unreachable!("NoopAcc is a temporary swap placeholder")
    }

    fn group_bytes(&self) -> u64 {
        0
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

struct LocalState {
    index: Index,
    order: Vec<Id>,
    first_row: Vec<u32>,
    accs: Vec<Box<dyn Accumulator>>,
    acc_growth: Vec<u64>,
    acc_group_bytes: u64,
    groups: usize,
    per_group: u64,
    charge: Option<RetainedCharge>,
    bytes: u64,
    reserved: u64,
}

impl LocalState {
    fn empty(key_count: usize, per_group: u64, acc_group_bytes: u64) -> Self {
        Self {
            index: Index::new(key_count),
            order: Vec::new(),
            first_row: Vec::new(),
            accs: Vec::new(),
            acc_growth: Vec::new(),
            acc_group_bytes,
            groups: 0,
            per_group,
            charge: None,
            bytes: 0,
            reserved: 0,
        }
    }

    fn new(
        ctx: &Ctx,
        key_count: usize,
        agg_list: &[Agg],
        charged: bool,
        per_group: u64,
        acc_group_bytes: u64,
    ) -> Result<Self> {
        let base = agg_list.len() as u64 * 256 + key_count as u64 * 64 + 1024;
        let charge = if charged {
            ctx.retained_charge(base)?
        } else {
            None
        };
        let accs = accumulators(ctx, agg_list, charge.is_some(), false);
        Ok(Self {
            index: Index::new(key_count),
            order: Vec::new(),
            first_row: Vec::new(),
            accs,
            acc_growth: vec![0; agg_list.len()],
            acc_group_bytes,
            groups: 0,
            per_group,
            charge,
            bytes: base,
            reserved: base,
        })
    }

    fn retain(&mut self, bytes: u64) -> Result<()> {
        let retained = self.bytes.saturating_add(bytes);
        if retained > self.reserved {
            let reserved = retained.saturating_add((retained / 8).max(RETAIN_STEP));
            if let Some(charge) = &mut self.charge {
                if charge.resize(reserved).is_err() {
                    charge.resize(retained)?;
                    self.reserved = retained;
                } else {
                    self.reserved = reserved;
                }
            } else {
                self.reserved = reserved;
            }
        }
        self.bytes = retained;
        Ok(())
    }

    fn spare(&self) -> u64 {
        self.reserved.saturating_sub(self.bytes)
    }

    fn charge_scratch<'a>(&mut self, ctx: &'a Ctx, bytes: u64) -> Result<Charge<'a>> {
        match ctx.charge(bytes) {
            Ok(charge) => Ok(charge),
            Err(error) if is_memory_budget_error(&error) && self.spare() > 0 => {
                let taken = self.spare().min(bytes);
                let Some(charge) = &mut self.charge else {
                    return Err(error);
                };
                let scratch = charge.split(ctx, taken, bytes)?;
                self.reserved -= taken;
                Ok(scratch)
            }
            Err(error) => Err(error),
        }
    }

    fn insert_overlap_bytes(&self, key_len: usize) -> u64 {
        let index_overlap = match &self.index {
            Index::One(index) if index.capacity() > 0 && index.len() >= index.capacity() => {
                let buckets = ((index.capacity() * 8) / 7).next_power_of_two() as u64;
                buckets.saturating_mul(13)
            }
            Index::Many(index) if index.capacity() > 0 && index.len() >= index.capacity() => {
                let buckets = ((index.capacity() * 8) / 7).next_power_of_two() as u64;
                buckets.saturating_mul(21)
            }
            _ => 0,
        };
        let order_overlap = vec_overlap(&self.order, key_len);
        let first_row_overlap = vec_overlap(&self.first_row, 1);
        let acc_overlap: u64 = self
            .accs
            .iter()
            .map(|a| a.init_overlap(1))
            .fold(0u64, u64::saturating_add);
        index_overlap
            .max(order_overlap)
            .max(first_row_overlap)
            .saturating_add(acc_overlap)
    }

    fn record_growth(&mut self, agg: usize, growth: u64) -> Result<()> {
        if growth > 0 {
            self.acc_growth[agg] = self.acc_growth[agg].saturating_add(growth);
            self.retain(growth)?;
        }
        Ok(())
    }

    fn refresh_group_bytes(&mut self, key_count: usize) {
        self.acc_group_bytes = self.accs.iter().map(|a| a.group_bytes()).sum();
        self.per_group = group_bytes_per_entry(key_count, &self.accs);
    }

    /// Reconcile per-group backing rates after `add_batch` or `merge` on `agg`.
    /// Any compact-to-generic promotion backing delta was admitted into `acc_growth[agg]`
    /// by `retain` during the call; now that `acc_group_bytes` carries the promoted rate
    /// for all `self.groups`, remove that backing delta from `acc_growth[agg]` so
    /// finalization `shrink_charge` does not double-count it.
    fn finish_acc_update(&mut self, agg: usize, old_group_bytes: u64, key_count: usize) {
        let new_group_bytes = self.accs[agg].group_bytes();
        if new_group_bytes == old_group_bytes {
            return;
        }
        if new_group_bytes > old_group_bytes {
            let promo_backing = (self.groups as u64)
                .saturating_mul(new_group_bytes.saturating_sub(old_group_bytes));
            self.acc_growth[agg] = self.acc_growth[agg].saturating_sub(promo_backing);
        }
        self.refresh_group_bytes(key_count);
    }

    fn reset_acc(&mut self, agg: usize, acc: Box<dyn Accumulator>, key_count: usize) {
        let prev = std::mem::take(&mut self.acc_growth[agg]);
        let old_gb = self.accs[agg].group_bytes();
        let new_gb = acc.group_bytes();
        let backing_released = (self.groups as u64).saturating_mul(old_gb.saturating_sub(new_gb));
        self.bytes = self
            .bytes
            .saturating_sub(prev)
            .saturating_sub(backing_released);
        self.accs[agg] = acc;
        self.refresh_group_bytes(key_count);
    }

    fn release_index(&mut self) {
        self.index = Index::One(Default::default());
    }

    fn total_growth(&self) -> u64 {
        self.acc_growth
            .iter()
            .copied()
            .fold(0u64, u64::saturating_add)
    }

    fn shrink_charge(&mut self, live_bytes: u64) {
        let target = live_bytes.min(self.reserved);
        if let Some(charge) = &mut self.charge
            && target < self.reserved
        {
            let _ = charge.resize(target);
        }
        self.bytes = target;
        self.reserved = target;
    }

    fn insert(&mut self, ctx: &Ctx, key: &[Id], row: u32) -> Result<u32> {
        let at = self.groups as u32;
        let _overlap = if self.charge.is_some() {
            let overlap = self.insert_overlap_bytes(key.len());
            let need = self
                .bytes
                .saturating_add(self.per_group)
                .saturating_add(overlap);
            if overlap > 0 && need > self.reserved {
                Some(self.charge_scratch(ctx, overlap)?)
            } else {
                None
            }
        } else {
            None
        };
        self.retain(self.per_group)?;
        match &mut self.index {
            Index::One(index) => {
                index.insert(key[0], at);
            }
            Index::Many(index) => {
                index.insert(key.into(), at);
            }
        }
        self.order.extend_from_slice(key);
        self.first_row.push(row);
        for acc in &mut self.accs {
            acc.init(1);
        }
        self.groups += 1;
        Ok(at)
    }

    fn insert_ungrouped(&mut self, row: u32) -> Result<u32> {
        let at = self.groups as u32;
        self.retain(self.per_group)?;
        self.first_row.push(row);
        for acc in &mut self.accs {
            acc.init(1);
        }
        self.groups += 1;
        Ok(at)
    }
}

/// In-place cancellable binary MSD radix sort on unique `first_row: u32` keys.
/// Allocates no heap memory and polls `ctx.check()` at most every 4,096 swaps and before
/// every `<= 4,096`-element leaf sort.
pub(crate) fn sort_order_map(ctx: &Ctx, slice: &mut [(u32, u16, u32)], max_row: u32) -> Result<()> {
    ctx.check()?;
    if slice.len() <= 4_096 {
        slice.sort_unstable_by_key(|&(row, _, _)| row);
        ctx.check()?;
        return Ok(());
    }
    if max_row == 0 {
        return Ok(());
    }
    let top_bit = 31 - max_row.leading_zeros();
    let abort = AtomicBool::new(false);
    match msd_radix_sort(ctx, &abort, slice, top_bit) {
        Ok(()) => ctx.check(),
        Err(WorkerErr::Real(e)) => Err(e),
        Err(_) => ctx.check(),
    }
}

fn msd_radix_sort(
    ctx: &Ctx,
    abort: &AtomicBool,
    slice: &mut [(u32, u16, u32)],
    bit: u32,
) -> std::result::Result<(), WorkerErr> {
    if abort.load(Ordering::Relaxed) {
        return Err(WorkerErr::Aborted);
    }
    if let Err(e) = ctx.check() {
        abort.store(true, Ordering::Relaxed);
        return Err(WorkerErr::Real(e));
    }
    if slice.len() <= 4_096 {
        slice.sort_unstable_by_key(|&(row, _, _)| row);
        return Ok(());
    }
    let mask = 1u32 << bit;
    let mut lo = 0usize;
    let mut hi = slice.len();
    let mut steps = 0usize;
    while lo < hi {
        if steps.is_multiple_of(4_096) {
            if abort.load(Ordering::Relaxed) {
                return Err(WorkerErr::Aborted);
            }
            if let Err(e) = ctx.check() {
                abort.store(true, Ordering::Relaxed);
                return Err(WorkerErr::Real(e));
            }
        }
        steps += 1;
        if (slice[lo].0 & mask) == 0 {
            lo += 1;
        } else {
            hi -= 1;
            slice.swap(lo, hi);
        }
    }
    if bit == 0 {
        return Ok(());
    }
    let (left, right) = slice.split_at_mut(lo);
    if left.len() >= 8_192 && right.len() >= 8_192 {
        let (rl, rr) = rayon::join(
            || msd_radix_sort(ctx, abort, left, bit - 1),
            || msd_radix_sort(ctx, abort, right, bit - 1),
        );
        match (rl, rr) {
            (Err(WorkerErr::Real(e)), _) | (_, Err(WorkerErr::Real(e))) => Err(WorkerErr::Real(e)),
            (Err(e), _) | (_, Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(()),
        }
    } else {
        if !left.is_empty() {
            msd_radix_sort(ctx, abort, left, bit - 1)?;
        }
        if !right.is_empty() {
            msd_radix_sort(ctx, abort, right, bit - 1)?;
        }
        Ok(())
    }
}

enum RangeOutcome {
    Done(Table),
    TooManyGroups,
    MemoryFallback { during_merge: bool },
}

/// Parallel eager grouping entry point. Caller guarantees `eager && hashable &&
/// !only_counts_rows && table.len >= PAR_GROUP_THRESHOLD && table.len <= u32::MAX &&
/// rayon::current_num_threads() > 1`. Returns `(table, merge_memory_fallback)`.
pub(super) fn whole_parallel_observing_merge_fallback(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<(Table, bool)> {
    let (out, merge_fallback, _) =
        whole_parallel_inner(ctx, table, keys, aggs, charged, eager, report)?;
    Ok((out, merge_fallback))
}

#[cfg(test)]
pub(crate) fn whole_parallel_observing_path(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<(Table, bool, DispatchPath)> {
    whole_parallel_inner(ctx, table, keys, aggs, charged, eager, report)
}

fn whole_parallel_inner(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    charged: bool,
    eager: bool,
    report: &mut ExprReport,
) -> Result<(Table, bool, DispatchPath)> {
    ctx.check()?;
    crate::sparql::table::row_end(table.len)?;
    let mut vars = keys.to_vec();
    vars.extend(aggs.iter().map(|(v, _)| *v));
    let agg_list: Vec<Agg> = aggs.iter().map(|(_, a)| a.clone()).collect();
    let key_cols: Vec<Option<usize>> = keys
        .iter()
        .map(|k| table.vars.iter().position(|v| v == k))
        .collect();
    let sources = sources_of(&agg_list, &table.vars);

    let probe_accs = accumulators(ctx, &agg_list, charged, false);
    let all_mergeable = probe_accs.iter().all(|a| a.mergeable());
    let per_group = group_bytes_per_entry(keys.len(), &probe_accs);
    let acc_group_bytes: u64 = probe_accs.iter().map(|a| a.group_bytes()).sum();
    drop(probe_accs);

    let agg_kinds: Vec<ParAggKind> = agg_list.iter().map(classify_agg).collect();
    let has_parallel_distinct = !all_mergeable
        && agg_list.iter().any(|a| a.distinct)
        && agg_kinds
            .iter()
            .any(|k| !matches!(k, ParAggKind::SerialRefold));

    // Evaluate expression arguments once up front so neither parallel strategy nor any
    // sequential fallback re-evaluates them or duplicates ExprReport entries. Hold the
    // sequential grouping slot charge (and retained base + first-group charge when
    // `charged`) during expression evaluation so `exprcache` sees the same admission
    // headroom as `Grouping::add`, then release them before parallel workers start.
    let expr_count = sources
        .iter()
        .filter(|source| matches!(source, Source::Expr(_)))
        .count();
    let eval_base = agg_list.len() as u64 * 256 + keys.len() as u64 * 64 + 1024;
    let mut eval_group = if charged && expr_count > 0 {
        let mut charge = ctx.retained_charge(eval_base)?;
        if keys.is_empty()
            && let Some(c) = &mut charge
        {
            let retained = eval_base.saturating_add(per_group);
            let reserved = retained.saturating_add((retained / 8).max(RETAIN_STEP));
            if c.resize(reserved).is_err() {
                c.resize(retained)?;
            }
        }
        charge
    } else {
        None
    };
    let eval_slots = if expr_count > 0 {
        Some(ctx.charge(table.len as u64 * 4 + 64)?)
    } else {
        None
    };
    if !keys.is_empty()
        && table.len > 0
        && let Some(c) = &mut eval_group
    {
        let retained = eval_base.saturating_add(per_group);
        let reserved = retained.saturating_add((retained / 8).max(RETAIN_STEP));
        if c.resize(reserved).is_err() {
            c.resize(retained)?;
        }
    }
    let expr_scratch = if expr_count > 0 {
        Some(ctx.charge(expr_count as u64 * (table.len as u64 * 8 + 64))?)
    } else {
        None
    };
    let computed: Vec<Option<Vec<Id>>> = sources
        .iter()
        .map(|source| match source {
            Source::Expr(expr) => compute_column(ctx, table, expr, report).map(Some),
            _ => Ok(None),
        })
        .collect::<Result<Vec<_>>>()?;
    drop(eval_slots);
    drop(eval_group);
    let mut expr_buf: ExprScratch<'_> = Some((computed, expr_scratch));

    let threads = rayon::current_num_threads().max(1);
    let workers = threads.min(table.len / PAR_MIN_LEN).max(1);
    if workers <= 1 {
        let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
        let out = whole_sequential_with_computed(
            ctx,
            table,
            keys,
            aggs,
            charged,
            eager,
            &vars,
            computed,
            expr_scratch,
        )?;
        return Ok((out, false, DispatchPath::Sequential));
    }

    if keys.is_empty() {
        let mut merge_fallback = false;
        if all_mergeable {
            match run_range_split(
                ctx,
                table,
                &key_cols,
                &agg_list,
                &sources,
                &mut expr_buf,
                &vars,
                charged,
                eager,
                per_group,
                acc_group_bytes,
                workers,
            )? {
                RangeOutcome::Done(out) => return Ok((out, false, DispatchPath::RangeSplit)),
                RangeOutcome::TooManyGroups => {}
                RangeOutcome::MemoryFallback { during_merge } => {
                    merge_fallback = during_merge;
                }
            }
        } else if has_parallel_distinct {
            match run_low_card_distinct(
                ctx,
                table,
                &key_cols,
                &agg_list,
                &agg_kinds,
                &sources,
                &mut expr_buf,
                &vars,
                charged,
                eager,
                per_group,
                acc_group_bytes,
                workers,
            )? {
                RangeOutcome::Done(out) => {
                    return Ok((out, false, DispatchPath::LowCardDistinct));
                }
                RangeOutcome::TooManyGroups => {}
                RangeOutcome::MemoryFallback { during_merge } => {
                    merge_fallback = during_merge;
                }
            }
        }
        let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
        let out = whole_sequential_with_computed(
            ctx,
            table,
            keys,
            aggs,
            charged,
            eager,
            &vars,
            computed,
            expr_scratch,
        )?;
        return Ok((out, merge_fallback, DispatchPath::Sequential));
    }

    let sample = sample_key_stats(table, &key_cols, RANGE_SPLIT_SAMPLE_DISTINCT);
    if all_mergeable && sample.distinct <= RANGE_SPLIT_SAMPLE_DISTINCT {
        match run_range_split(
            ctx,
            table,
            &key_cols,
            &agg_list,
            &sources,
            &mut expr_buf,
            &vars,
            charged,
            eager,
            per_group,
            acc_group_bytes,
            workers,
        )? {
            RangeOutcome::Done(out) => return Ok((out, false, DispatchPath::RangeSplit)),
            RangeOutcome::MemoryFallback { during_merge } => {
                let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
                let out = whole_sequential_with_computed(
                    ctx,
                    table,
                    keys,
                    aggs,
                    charged,
                    eager,
                    &vars,
                    computed,
                    expr_scratch,
                )?;
                return Ok((out, during_merge, DispatchPath::Sequential));
            }
            RangeOutcome::TooManyGroups => {
                // Fall through to key-hash partitioning for high-cardinality keys.
            }
        }
    } else if !all_mergeable {
        let low_card_or_skewed = sample.distinct <= 1
            || (sample.distinct <= RANGE_SPLIT_SAMPLE_DISTINCT
                && (sample.distinct <= workers.min(LOW_CARD_DISTINCT_MAX_KEYS)
                    || sample.max_freq.saturating_mul(workers) >= sample.sampled));
        if low_card_or_skewed && has_parallel_distinct {
            match run_low_card_distinct(
                ctx,
                table,
                &key_cols,
                &agg_list,
                &agg_kinds,
                &sources,
                &mut expr_buf,
                &vars,
                charged,
                eager,
                per_group,
                acc_group_bytes,
                workers,
            )? {
                RangeOutcome::Done(out) => {
                    return Ok((out, false, DispatchPath::LowCardDistinct));
                }
                RangeOutcome::MemoryFallback { during_merge } => {
                    let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
                    let out = whole_sequential_with_computed(
                        ctx,
                        table,
                        keys,
                        aggs,
                        charged,
                        eager,
                        &vars,
                        computed,
                        expr_scratch,
                    )?;
                    return Ok((out, during_merge, DispatchPath::Sequential));
                }
                RangeOutcome::TooManyGroups => {
                    // Fall through to key-hash partitioning for high-cardinality keys.
                }
            }
        } else if sample.distinct <= 1 {
            // Every sampled row shares one key and aggregates have no parallel DISTINCT path.
            let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
            let out = whole_sequential_with_computed(
                ctx,
                table,
                keys,
                aggs,
                charged,
                eager,
                &vars,
                computed,
                expr_scratch,
            )?;
            return Ok((out, false, DispatchPath::Sequential));
        }
    }

    if let Some(out) = run_hash_partitioned(
        ctx,
        table,
        &key_cols,
        &agg_list,
        &sources,
        &mut expr_buf,
        &vars,
        charged,
        eager,
        per_group,
        acc_group_bytes,
        workers,
    )? {
        return Ok((out, false, DispatchPath::KeyHash));
    }

    let (computed, expr_scratch) = expr_buf.take().expect("computed columns");
    let out = whole_sequential_with_computed(
        ctx,
        table,
        keys,
        aggs,
        charged,
        eager,
        &vars,
        computed,
        expr_scratch,
    )?;
    Ok((out, false, DispatchPath::Sequential))
}

#[allow(clippy::too_many_arguments)]
fn run_range_split(
    ctx: &Ctx,
    table: &Table,
    key_cols: &[Option<usize>],
    agg_list: &[Agg],
    sources: &[Source],
    expr_buf: &mut ExprScratch<'_>,
    vars: &[VarId],
    charged: bool,
    eager: bool,
    per_group: u64,
    acc_group_bytes: u64,
    workers: usize,
) -> Result<RangeOutcome> {
    let nk = key_cols.len();
    let width = vars.len();
    let abort = AtomicBool::new(false);
    let len = table.len;
    let computed_slice = &expr_buf.as_ref().expect("computed columns").0;

    let results: Vec<std::result::Result<LocalState, WorkerErr>> = (0..workers)
        .into_par_iter()
        .map(|w| {
            let start = w * len / workers;
            let end = (w + 1) * len / workers;
            if abort.load(Ordering::Relaxed) {
                return Err(WorkerErr::Aborted);
            }
            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

            let mut local = LocalState::new(ctx, nk, agg_list, charged, per_group, acc_group_bytes)
                .map_err(|e| WorkerErr::from_error(e, &abort))?;
            if nk == 0 {
                ctx.check_rows(1)
                    .map_err(|e| WorkerErr::from_error(e, &abort))?;
                if eager {
                    ctx.check_output_rows(1)
                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                }
                local
                    .insert_ungrouped(start as u32)
                    .map_err(|e| WorkerErr::from_error(e, &abort))?;
            }

            let mut slots: Vec<u32> = Vec::new();
            let mut key_buf: Vec<Id> = vec![Id::UNDEF; nk];
            let mut base = start;
            while base < end {
                if abort.load(Ordering::Relaxed) {
                    return Err(WorkerErr::Aborted);
                }
                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                let chunk_end = end.min(base + CHUNK_ROWS);
                let chunk_len = chunk_end - base;
                let _slot_charge = ctx
                    .charge(chunk_len as u64 * 4 + 64)
                    .map_err(|e| WorkerErr::from_error(e, &abort))?;
                slots.clear();
                slots.reserve(chunk_len);

                if nk == 0 {
                    slots.resize(chunk_len, 0);
                } else if let [Some(col)] = key_cols {
                    let column = &table.cols[*col];
                    for (offset, &id) in column[base..chunk_end].iter().enumerate() {
                        if offset.is_multiple_of(1024) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let found = match &local.index {
                            Index::One(index) => index.get(&id).copied(),
                            Index::Many(_) => unreachable!("a one-key index"),
                        };
                        let slot = match found {
                            Some(g) => g,
                            None => {
                                if local.groups >= RANGE_SPLIT_MAX_GROUPS {
                                    abort.store(true, Ordering::Relaxed);
                                    return Err(WorkerErr::TooManyGroups);
                                }
                                let next_groups = local.groups.saturating_add(1);
                                ctx.check_rows(next_groups)
                                    .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                if eager {
                                    ctx.check_output_rows(next_groups)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                }
                                local
                                    .insert(ctx, &[id], (base + offset) as u32)
                                    .map_err(|e| WorkerErr::from_error(e, &abort))?
                            }
                        };
                        slots.push(slot);
                    }
                } else {
                    for row in base..chunk_end {
                        if (row - base).is_multiple_of(1024) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        for (k, col) in key_buf.iter_mut().zip(key_cols) {
                            *k = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
                        }
                        let found = match &local.index {
                            Index::One(index) => index.get(&key_buf[0]).copied(),
                            Index::Many(index) => index.get(key_buf.as_slice()).copied(),
                        };
                        let slot = match found {
                            Some(g) => g,
                            None => {
                                if local.groups >= RANGE_SPLIT_MAX_GROUPS {
                                    abort.store(true, Ordering::Relaxed);
                                    return Err(WorkerErr::TooManyGroups);
                                }
                                let next_groups = local.groups.saturating_add(1);
                                ctx.check_rows(next_groups)
                                    .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                if eager {
                                    ctx.check_output_rows(next_groups)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                }
                                local
                                    .insert(ctx, &key_buf, row as u32)
                                    .map_err(|e| WorkerErr::from_error(e, &abort))?
                            }
                        };
                        slots.push(slot);
                    }
                }

                for (a, values) in computed_slice.iter().enumerate() {
                    if abort.load(Ordering::Relaxed) {
                        return Err(WorkerErr::Aborted);
                    }
                    ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                    let arg = match (&sources[a], values) {
                        (_, Some(values)) => Arg::Column(&values[base..chunk_end]),
                        (Source::Star | Source::Rows, _) => Arg::Star,
                        (Source::Column(Some(c)), _) => {
                            Arg::Column(&table.cols[*c][base..chunk_end])
                        }
                        (Source::Column(None), _) => Arg::Unbound,
                        (Source::Expr(_), None) => unreachable!("a computed argument"),
                    };
                    let batch = Batch {
                        table,
                        arg,
                        rows: None,
                        weights: None,
                        base,
                    };
                    let old_gb = local.accs[a].group_bytes();
                    let mut acc = std::mem::replace(&mut local.accs[a], Box::new(NoopAcc));
                    let mut retain = |delta| local.record_growth(a, delta);
                    let mut budget = BatchBudget::Retain(&mut retain);
                    let add_res = acc.add_batch(ctx, &batch, &slots, &mut budget);
                    local.accs[a] = acc;
                    local.finish_acc_update(a, old_gb, nk);
                    add_res.map_err(|e| WorkerErr::from_error(e, &abort))?;
                }
                base = chunk_end;
            }
            Ok(local)
        })
        .collect();

    let mut parts: Vec<LocalState> = Vec::with_capacity(workers);
    let mut saw_memory = false;
    let mut saw_too_many = false;
    for res in results {
        match res {
            Ok(state) => parts.push(state),
            Err(WorkerErr::Real(err)) => return Err(err),
            Err(WorkerErr::Memory) => saw_memory = true,
            Err(WorkerErr::TooManyGroups) => saw_too_many = true,
            Err(WorkerErr::Aborted) => {}
        }
    }
    if saw_memory {
        return Ok(RangeOutcome::MemoryFallback {
            during_merge: false,
        });
    }
    if saw_too_many {
        return Ok(RangeOutcome::TooManyGroups);
    }

    let mut iter = parts.into_iter();
    let mut merged = iter.next().expect("at least one worker");
    ctx.check_rows(merged.groups)?;
    if eager && let Err(e) = ctx.check_output(merged.groups, width) {
        if is_memory_budget_error(&e) {
            return Ok(RangeOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        return Err(e);
    }

    let mut refused = vec![false; agg_list.len()];
    let mut into: Vec<u32> = Vec::new();
    for mut part in iter {
        ctx.check()?;
        into.clear();
        into.reserve(part.groups);
        if nk == 0 {
            into.push(0);
        } else {
            for g in 0..part.groups {
                let key = &part.order[g * nk..(g + 1) * nk];
                let found = match &merged.index {
                    Index::One(index) => index.get(&key[0]).copied(),
                    Index::Many(index) => index.get(key).copied(),
                };
                let slot = match found {
                    Some(slot) => slot,
                    None => {
                        ctx.check_rows(merged.groups.saturating_add(1))?;
                        if eager
                            && let Err(e) = ctx.check_output(merged.groups.saturating_add(1), width)
                        {
                            if is_memory_budget_error(&e) {
                                return Ok(RangeOutcome::MemoryFallback {
                                    during_merge: false,
                                });
                            }
                            return Err(e);
                        }
                        match merged.insert(ctx, key, part.first_row[g]) {
                            Ok(slot) => slot,
                            Err(e) if is_memory_budget_error(&e) => {
                                return Ok(RangeOutcome::MemoryFallback {
                                    during_merge: false,
                                });
                            }
                            Err(e) => return Err(e),
                        }
                    }
                };
                into.push(slot);
            }
        }
        for (a, is_refused) in refused.iter_mut().enumerate() {
            if *is_refused {
                continue;
            }
            let old_gb = merged.accs[a].group_bytes();
            let mut acc = std::mem::replace(&mut merged.accs[a], Box::new(NoopAcc));
            let mut retain = |delta| merged.record_growth(a, delta);
            let merge_res = acc.merge(ctx, &mut *part.accs[a], &into, &mut retain);
            merged.accs[a] = acc;
            merged.finish_acc_update(a, old_gb, nk);
            match merge_res {
                Ok(()) => {}
                Err(Error::Unsupported(_)) => {
                    *is_refused = true;
                }
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(RangeOutcome::MemoryFallback { during_merge: true });
                }
                Err(e) => return Err(e),
            }
        }
    }

    // Re-fold only the aggregates whose merge was refused (e.g. non-associative float/double
    // SUM/AVG, right-side numeric overflow, or non-transitive MIN/MAX), reusing the
    // already-built global group index.
    if refused.iter().any(|&r| r) {
        let track = merged.charge.is_some();
        for (a, &is_refused) in refused.iter().enumerate() {
            if is_refused {
                let mut acc = accumulator(ctx, &agg_list[a], track, false);
                acc.init(merged.groups);
                merged.reset_acc(a, acc, nk);
            }
        }
        let mut slots: Vec<u32> = Vec::new();
        let mut key_buf: Vec<Id> = vec![Id::UNDEF; nk];
        let mut base = 0;
        while base < len {
            ctx.check()?;
            let chunk_end = len.min(base + CHUNK_ROWS);
            let chunk_len = chunk_end - base;
            let _slot_charge = match ctx.charge(chunk_len as u64 * 4 + 64) {
                Ok(c) => c,
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(RangeOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            };
            slots.clear();
            slots.reserve(chunk_len);
            if nk == 0 {
                slots.resize(chunk_len, 0);
            } else if let [Some(col)] = key_cols {
                let column = &table.cols[*col];
                let Index::One(index) = &merged.index else {
                    unreachable!("a one-key index")
                };
                for (offset, &id) in column[base..chunk_end].iter().enumerate() {
                    if offset.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    slots.push(*index.get(&id).expect("group already indexed"));
                }
            } else {
                for row in base..chunk_end {
                    if (row - base).is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    for (k, col) in key_buf.iter_mut().zip(key_cols) {
                        *k = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
                    }
                    let slot = match &merged.index {
                        Index::One(index) => *index.get(&key_buf[0]).expect("group indexed"),
                        Index::Many(index) => {
                            *index.get(key_buf.as_slice()).expect("group indexed")
                        }
                    };
                    slots.push(slot);
                }
            }
            for (a, &is_refused) in refused.iter().enumerate() {
                if !is_refused {
                    continue;
                }
                ctx.check()?;
                let arg = match (&sources[a], &computed_slice[a]) {
                    (_, Some(values)) => Arg::Column(&values[base..chunk_end]),
                    (Source::Star | Source::Rows, _) => Arg::Star,
                    (Source::Column(Some(c)), _) => Arg::Column(&table.cols[*c][base..chunk_end]),
                    (Source::Column(None), _) => Arg::Unbound,
                    (Source::Expr(_), None) => unreachable!("a computed argument"),
                };
                let batch = Batch {
                    table,
                    arg,
                    rows: None,
                    weights: None,
                    base,
                };
                let old_gb = merged.accs[a].group_bytes();
                let mut acc = std::mem::replace(&mut merged.accs[a], Box::new(NoopAcc));
                let mut retain = |delta| merged.record_growth(a, delta);
                let mut budget = BatchBudget::Retain(&mut retain);
                let add_res = acc.add_batch(ctx, &batch, &slots, &mut budget);
                merged.accs[a] = acc;
                merged.finish_acc_update(a, old_gb, nk);
                if let Err(e) = add_res {
                    if is_memory_budget_error(&e) {
                        return Ok(RangeOutcome::MemoryFallback {
                            during_merge: false,
                        });
                    }
                    return Err(e);
                }
            }
            base = chunk_end;
        }
    }

    // Release dead lookup structures, reservation slack, and expression scratch before
    // checking output and running infallible `finish()` interning.
    merged.release_index();
    merged.first_row = Vec::new();
    merged.shrink_charge(
        (merged.groups as u64)
            .saturating_mul(nk as u64 * 8 + merged.acc_group_bytes)
            .saturating_add(merged.total_growth()),
    );
    *expr_buf = None;

    ctx.check()?;
    ctx.check_rows(merged.groups)?;
    if eager {
        ctx.check_output(merged.groups, width)?;
    }

    let n = merged.groups;
    if n == 0 {
        return Ok(RangeOutcome::Done(Table::new(vars.to_vec())));
    }
    let mut out = Table::new(vars.to_vec());
    for col in &mut out.cols {
        col.reserve_exact(n);
    }
    for k in 0..nk {
        for g in 0..n {
            if g.is_multiple_of(4_096) {
                ctx.check()?;
            }
            out.cols[k].push(merged.order[g * nk + k]);
        }
    }
    merged.order = Vec::new();
    merged.shrink_charge(
        (n as u64)
            .saturating_mul(merged.acc_group_bytes)
            .saturating_add(merged.total_growth()),
    );
    for (a, acc) in merged.accs.iter_mut().enumerate() {
        ctx.check()?;
        for g in 0..n {
            if g.is_multiple_of(1024) {
                ctx.check()?;
            }
            let id = acc.finish(ctx, g)?;
            out.cols[nk + a].push(id);
        }
    }
    ctx.check()?;
    out.len = n;
    Ok(RangeOutcome::Done(out))
}

fn non_distinct_agg(agg: &Agg) -> Agg {
    let mut copy = agg.clone();
    copy.distinct = false;
    copy
}

fn choose_distinct_stripe_rows(
    ctx: &Ctx,
    len: usize,
    workers: usize,
    bytes_per_row: u64,
    fixed_scratch: u64,
) -> usize {
    let max_rows = MAX_DISTINCT_STRIPE_ROWS.min(len);
    let min_rows = MIN_DISTINCT_STRIPE_ROWS.min(len).max(workers);
    if ctx.mem_limit == u64::MAX {
        return max_rows;
    }
    let room = ctx.memory_room();
    let target = (room / 4).saturating_sub(fixed_scratch) / bytes_per_row.max(1);
    let target = usize::try_from(target).unwrap_or(max_rows);
    target.clamp(min_rows, max_rows)
}

enum DistinctAggOutcome {
    Done {
        acc: Box<dyn Accumulator>,
        payload_bytes: u64,
    },
    Refused,
    MemoryFallback {
        during_merge: bool,
    },
}

/// Exact retained-memory tracker for one `DISTINCT` hash partition. Because `HashTable`
/// growth happens logarithmically on powers of two, no speculative headroom is held:
/// `bytes` always equals live retained state, and table rehashes pre-admit the full
/// replacement backing alongside the live old backing via [`grow_hash_table_cancellable`].
struct PartMemory {
    charge: Option<RetainedCharge>,
    bytes: u64,
}

impl PartMemory {
    fn new(ctx: &Ctx, base: u64, charged: bool) -> Result<Self> {
        let charge = if charged {
            ctx.retained_charge(base)?
        } else {
            None
        };
        Ok(Self {
            charge,
            bytes: base,
        })
    }

    fn retain_exact(&mut self, delta: u64) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let target = self.bytes.saturating_add(delta);
        if let Some(charge) = &mut self.charge {
            charge.resize(target)?;
        }
        self.bytes = target;
        Ok(())
    }

    fn commit_rehash(&mut self, delta: u64, mut guard: Option<Charge<'_>>) -> Result<()> {
        let target = self.bytes.saturating_add(delta);
        if let Some(charge) = &mut self.charge {
            charge.resize_with(target, &mut guard)?;
        }
        self.bytes = target;
        drop(guard);
        Ok(())
    }

    fn shrink(&mut self, target: u64) {
        let target = target.min(self.bytes);
        if let Some(charge) = &mut self.charge
            && target < self.bytes
        {
            let _ = charge.resize(target);
        }
        self.bytes = target;
    }
}

/// Grow a full `HashTable<T>` by checking stop conditions, pre-admitting the full
/// replacement backing while the old backing remains charged in `mem`, migrating entries
/// via an owning iterator in [`REHASH_POLL_STEP`]-bounded batches with cancellation and
/// peer-abort polling, dropping the old backing, and transferring only the net retained
/// delta out of the rehash guard.
fn grow_hash_table_cancellable<T, H>(
    ctx: &Ctx,
    abort: &AtomicBool,
    set: &mut HashTable<T>,
    mem: &mut PartMemory,
    hasher: H,
) -> std::result::Result<(), WorkerErr>
where
    H: Fn(&T) -> u64,
{
    let Some((next_cap, next_bytes)) =
        hbtable_next_backing(ctx, set).map_err(|e| WorkerErr::from_error(e, abort))?
    else {
        return Ok(());
    };
    debug_assert!(
        next_cap <= DEDUP_SHARD_MAX_CAP,
        "dedup sub-table must never exceed DEDUP_SHARD_MAX_CAP"
    );
    if abort.load(Ordering::Relaxed) {
        return Err(WorkerErr::Aborted);
    }
    ctx.check().map_err(|e| WorkerErr::from_error(e, abort))?;
    let old_bytes = set.allocation_size() as u64;
    let rehash_guard = if mem.charge.is_some() {
        Some(
            ctx.charge(next_bytes)
                .map_err(|e| WorkerErr::from_error(e, abort))?,
        )
    } else {
        None
    };
    if abort.load(Ordering::Relaxed) {
        drop(rehash_guard);
        return Err(WorkerErr::Aborted);
    }
    if let Err(e) = ctx.check() {
        drop(rehash_guard);
        return Err(WorkerErr::from_error(e, abort));
    }
    let mut next = HashTable::with_capacity(next_cap);
    debug_assert_eq!(next.allocation_size() as u64, next_bytes);
    // Owning `into_iter()` discards plain-data entries in O(1) on early cancel without
    // scanning or clearing the old table's control bytes, while keeping the old backing
    // (and its credit in `mem`) alive until the iterator drops.
    let old_iter = std::mem::take(set).into_iter();
    for (moved, item) in old_iter.enumerate() {
        if moved.is_multiple_of(REHASH_POLL_STEP) {
            if abort.load(Ordering::Relaxed) {
                drop(next);
                drop(rehash_guard);
                return Err(WorkerErr::Aborted);
            }
            if let Err(e) = ctx.check() {
                drop(next);
                drop(rehash_guard);
                return Err(WorkerErr::from_error(e, abort));
            }
        }
        let h = hasher(&item);
        next.insert_unique(h, item, &hasher);
    }
    *set = next;
    let delta = next_bytes.saturating_sub(old_bytes);
    mem.commit_rehash(delta, rehash_guard)
        .map_err(|e| WorkerErr::from_error(e, abort))?;
    Ok(())
}

/// Like [`grow_hash_table_cancellable`], but reconciles net retained growth into an active
/// split-pair `Charge` guard while the old unsplit shard remains charged in `PartMemory`.
fn grow_hash_table_in_guard<T, H>(
    ctx: &Ctx,
    abort: &AtomicBool,
    set: &mut HashTable<T>,
    pair_guard: &mut Option<Charge<'_>>,
    hasher: &H,
) -> std::result::Result<(), WorkerErr>
where
    H: Fn(&T) -> u64,
{
    let Some((next_cap, next_bytes)) =
        hbtable_next_backing(ctx, set).map_err(|e| WorkerErr::from_error(e, abort))?
    else {
        return Ok(());
    };
    debug_assert!(
        next_cap <= DEDUP_SHARD_MAX_CAP,
        "split-pair sub-table must never exceed DEDUP_SHARD_MAX_CAP"
    );
    if abort.load(Ordering::Relaxed) {
        return Err(WorkerErr::Aborted);
    }
    ctx.check().map_err(|e| WorkerErr::from_error(e, abort))?;
    let old_bytes = set.allocation_size() as u64;
    let mut rehash_guard = if pair_guard.is_some() {
        Some(
            ctx.charge(next_bytes)
                .map_err(|e| WorkerErr::from_error(e, abort))?,
        )
    } else {
        None
    };
    if abort.load(Ordering::Relaxed) {
        drop(rehash_guard);
        return Err(WorkerErr::Aborted);
    }
    if let Err(e) = ctx.check() {
        drop(rehash_guard);
        return Err(WorkerErr::from_error(e, abort));
    }
    let mut next = HashTable::with_capacity(next_cap);
    debug_assert_eq!(next.allocation_size() as u64, next_bytes);
    let old_iter = std::mem::take(set).into_iter();
    for (moved, item) in old_iter.enumerate() {
        if moved.is_multiple_of(REHASH_POLL_STEP) {
            if abort.load(Ordering::Relaxed) {
                drop(next);
                drop(rehash_guard);
                return Err(WorkerErr::Aborted);
            }
            if let Err(e) = ctx.check() {
                drop(next);
                drop(rehash_guard);
                return Err(WorkerErr::from_error(e, abort));
            }
        }
        let h = hasher(&item);
        next.insert_unique(h, item, hasher);
    }
    *set = next;
    let delta = next_bytes.saturating_sub(old_bytes);
    if let Some(pg) = pair_guard.as_ref() {
        pg.resize_with(pg.bytes().saturating_add(delta), &mut rehash_guard)
            .map_err(|e| WorkerErr::from_error(e, abort))?;
    }
    drop(rehash_guard);
    Ok(())
}

/// Partition dedup set sharded into bounded power-of-two `HashTable<T>` sub-tables.
/// Every sub-table is capped at [`DEDUP_SHARD_MAX_BUCKETS`] (65,536 buckets, ~64 KiB of
/// control bytes) so no single `HashTable::with_capacity` call initializes an unbounded
/// control array between cancellation and peer-abort checks. Both the directory `Vec` and
/// every sub-table backing are accounted in the owning partition's [`PartMemory`].
struct ShardedDedupTable<T> {
    shards: Vec<HashTable<T>>,
}

impl<T> ShardedDedupTable<T> {
    fn new() -> Self {
        Self { shards: Vec::new() }
    }

    #[inline]
    fn find<F>(&self, h: u64, eq: F) -> Option<&T>
    where
        F: FnMut(&T) -> bool,
    {
        if self.shards.is_empty() {
            return None;
        }
        let idx = ((h >> DEDUP_SHARD_HASH_SHIFT) as usize) & (self.shards.len() - 1);
        self.shards[idx].find(h, eq)
    }

    fn insert_unique<H>(
        &mut self,
        ctx: &Ctx,
        abort: &AtomicBool,
        mem: &mut PartMemory,
        h: u64,
        item: T,
        hasher: H,
    ) -> std::result::Result<(), WorkerErr>
    where
        H: Fn(&T) -> u64,
    {
        if self.shards.is_empty() {
            if abort.load(Ordering::Relaxed) {
                return Err(WorkerErr::Aborted);
            }
            ctx.check().map_err(|e| WorkerErr::from_error(e, abort))?;
            mem.retain_exact(size_of::<HashTable<T>>() as u64)
                .map_err(|e| WorkerErr::from_error(e, abort))?;
            let mut shards = Vec::with_capacity(1);
            debug_assert_eq!(shards.capacity(), 1);
            shards.push(HashTable::new());
            self.shards = shards;
        }

        loop {
            let idx = ((h >> DEDUP_SHARD_HASH_SHIFT) as usize) & (self.shards.len() - 1);
            if self.shards[idx].len() < self.shards[idx].capacity() {
                self.shards[idx].insert_unique(h, item, &hasher);
                return Ok(());
            }
            let Some((next_cap, _)) = hbtable_next_backing(ctx, &self.shards[idx])
                .map_err(|e| WorkerErr::from_error(e, abort))?
            else {
                self.shards[idx].insert_unique(h, item, &hasher);
                return Ok(());
            };
            if next_cap <= DEDUP_SHARD_MAX_CAP {
                grow_hash_table_cancellable(ctx, abort, &mut self.shards[idx], mem, &hasher)?;
                self.shards[idx].insert_unique(h, item, &hasher);
                return Ok(());
            }
            if self.shards.len() >= DEDUP_MAX_SHARDS {
                // Keep the 65,536-bucket per-sub-table cap strictly enforced even at the
                // directory ceiling by refusing via the existing fallback path rather than
                // allocating an unbounded control array between cancellation checks.
                abort.store(true, Ordering::Relaxed);
                return Err(WorkerErr::Memory);
            }
            self.double_shards(ctx, abort, mem, &hasher)?;
        }
    }

    fn double_shards<H>(
        &mut self,
        ctx: &Ctx,
        abort: &AtomicBool,
        mem: &mut PartMemory,
        hasher: &H,
    ) -> std::result::Result<(), WorkerErr>
    where
        H: Fn(&T) -> u64,
    {
        let old_count = self.shards.len();
        debug_assert!(old_count.is_power_of_two() && old_count < DEDUP_MAX_SHARDS);
        let new_count = old_count * 2;
        let old_vec_bytes =
            (self.shards.capacity() as u64).saturating_mul(size_of::<HashTable<T>>() as u64);
        let new_vec_bytes = (new_count as u64).saturating_mul(size_of::<HashTable<T>>() as u64);

        if abort.load(Ordering::Relaxed) {
            return Err(WorkerErr::Aborted);
        }
        ctx.check().map_err(|e| WorkerErr::from_error(e, abort))?;

        let vec_guard = if mem.charge.is_some() {
            Some(
                ctx.charge(new_vec_bytes)
                    .map_err(|e| WorkerErr::from_error(e, abort))?,
            )
        } else {
            None
        };
        if abort.load(Ordering::Relaxed) {
            drop(vec_guard);
            return Err(WorkerErr::Aborted);
        }
        if let Err(e) = ctx.check() {
            drop(vec_guard);
            return Err(WorkerErr::from_error(e, abort));
        }

        let mut new_shards: Vec<HashTable<T>> = Vec::with_capacity(new_count);
        debug_assert_eq!(new_shards.capacity(), new_count);
        for _ in 0..new_count {
            new_shards.push(HashTable::new());
        }

        let old_shards = std::mem::take(&mut self.shards);
        let split_bit = DEDUP_SHARD_HASH_SHIFT + old_count.trailing_zeros();

        for (i, mut old_shard) in old_shards.into_iter().enumerate() {
            if old_shard.is_empty() {
                let old_bytes = old_shard.allocation_size() as u64;
                drop(old_shard);
                if old_bytes > 0 {
                    let new_total = mem.bytes.saturating_sub(old_bytes);
                    mem.shrink(new_total);
                }
                continue;
            }
            if abort.load(Ordering::Relaxed) {
                drop(old_shard);
                drop(new_shards);
                drop(vec_guard);
                return Err(WorkerErr::Aborted);
            }
            if let Err(e) = ctx.check() {
                drop(old_shard);
                drop(new_shards);
                drop(vec_guard);
                return Err(WorkerErr::from_error(e, abort));
            }

            let old_bytes = old_shard.allocation_size() as u64;
            let half_buckets = sparkles_budget::sizes::buckets(old_shard.len().div_ceil(2))
                .clamp(4, DEDUP_SHARD_MAX_BUCKETS / 2);
            let (half_cap, half_bytes) = hbtable_backing_for_buckets::<T>(half_buckets);

            // Lazily allocate each child half only when it receives its first entry, so
            // skewed splits never retain (or transiently allocate) unused empty backings.
            let mut pair_guard = if mem.charge.is_some() {
                Some(ctx.charge(0).map_err(|e| WorkerErr::from_error(e, abort))?)
            } else {
                None
            };
            let mut lo: HashTable<T> = HashTable::new();
            let mut hi: HashTable<T> = HashTable::new();

            let old_iter = std::mem::take(&mut old_shard).into_iter();
            for (moved, item) in old_iter.enumerate() {
                if moved.is_multiple_of(REHASH_POLL_STEP) {
                    if abort.load(Ordering::Relaxed) {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::Aborted);
                    }
                    if let Err(e) = ctx.check() {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::from_error(e, abort));
                    }
                }
                let h = hasher(&item);
                let target = if ((h >> split_bit) & 1) == 0 {
                    &mut lo
                } else {
                    &mut hi
                };
                if target.allocation_size() == 0 {
                    if abort.load(Ordering::Relaxed) {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::Aborted);
                    }
                    if let Err(e) = ctx.check() {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::from_error(e, abort));
                    }
                    if let Some(pg) = pair_guard.as_ref()
                        && let Err(e) = pg.add(half_bytes)
                    {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::from_error(e, abort));
                    }
                    if abort.load(Ordering::Relaxed) {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::Aborted);
                    }
                    if let Err(e) = ctx.check() {
                        drop(lo);
                        drop(hi);
                        drop(pair_guard);
                        drop(new_shards);
                        drop(vec_guard);
                        return Err(WorkerErr::from_error(e, abort));
                    }
                    *target = HashTable::with_capacity(half_cap);
                    debug_assert_eq!(target.allocation_size() as u64, half_bytes);
                } else if target.len() == target.capacity() {
                    grow_hash_table_in_guard(ctx, abort, target, &mut pair_guard, hasher)?;
                }
                target.insert_unique(h, item, hasher);
            }

            let new_pair_bytes =
                (lo.allocation_size() as u64).saturating_add(hi.allocation_size() as u64);
            new_shards[i] = lo;
            new_shards[i + old_count] = hi;

            if new_pair_bytes >= old_bytes {
                mem.commit_rehash(new_pair_bytes - old_bytes, pair_guard)
                    .map_err(|e| WorkerErr::from_error(e, abort))?;
            } else {
                let new_total = mem.bytes.saturating_sub(old_bytes - new_pair_bytes);
                mem.shrink(new_total);
                drop(pair_guard);
            }
        }

        self.shards = new_shards;
        let vec_delta = new_vec_bytes.saturating_sub(old_vec_bytes);
        mem.commit_rehash(vec_delta, vec_guard)
            .map_err(|e| WorkerErr::from_error(e, abort))?;
        Ok(())
    }

    #[cfg(test)]
    fn total_backing_bytes(&self) -> u64 {
        let vec_bytes =
            (self.shards.capacity() as u64).saturating_mul(size_of::<HashTable<T>>() as u64);
        let tables: u64 = self.shards.iter().map(|s| s.allocation_size() as u64).sum();
        vec_bytes.saturating_add(tables)
    }
}

enum ValueSet {
    Single(ShardedDedupTable<Id>),
    Grouped(ShardedDedupTable<(u32, Id)>),
}

struct ValuePartState {
    set: ValueSet,
    counts: Vec<u64>,
    acc: Option<Running>,
    mem: PartMemory,
    acc_bytes: u64,
}

impl ValuePartState {
    fn new(
        ctx: &Ctx,
        agg: &Agg,
        groups: usize,
        single_group: bool,
        is_count: bool,
        charged: bool,
    ) -> Result<Self> {
        let non_distinct = non_distinct_agg(agg);
        let mut acc = if is_count {
            None
        } else {
            Some(Running::new(&non_distinct, charged))
        };
        let acc_bytes = if let Some(r) = &acc {
            (groups as u64).saturating_mul(r.group_bytes())
        } else {
            (groups as u64).saturating_mul(size_of::<u64>() as u64)
        };
        let mem = PartMemory::new(ctx, acc_bytes, charged)?;
        if let Some(r) = &mut acc {
            r.init_exact(groups);
        }
        let set = if single_group {
            ValueSet::Single(ShardedDedupTable::new())
        } else {
            ValueSet::Grouped(ShardedDedupTable::new())
        };
        Ok(Self {
            set,
            counts: if is_count {
                vec![0u64; groups]
            } else {
                Vec::new()
            },
            acc,
            mem,
            acc_bytes,
        })
    }

    fn retain_acc(&mut self, bytes: u64) -> Result<()> {
        if bytes > 0 {
            self.mem.retain_exact(bytes)?;
            self.acc_bytes = self.acc_bytes.saturating_add(bytes);
        }
        Ok(())
    }

    fn drop_set(&mut self) {
        self.set = ValueSet::Single(ShardedDedupTable::new());
        self.mem.shrink(self.acc_bytes);
    }
}

struct ValueWorkerScratch {
    part_ids: Vec<u8>,
    slot_buf: Vec<u16>,
    out_ids: Vec<Id>,
    out_slots: Vec<u16>,
    offsets: [usize; MAX_HASH_PARTS + 1],
    undef_counts: Vec<u64>,
    key_buf: Vec<Id>,
}

impl ValueWorkerScratch {
    fn new(
        max_w_len: usize,
        single_group: bool,
        groups: usize,
        track_undef: bool,
        key_buf_len: usize,
    ) -> Self {
        Self {
            part_ids: Vec::with_capacity(max_w_len),
            slot_buf: if single_group {
                Vec::new()
            } else {
                Vec::with_capacity(max_w_len)
            },
            out_ids: Vec::with_capacity(max_w_len),
            out_slots: if single_group {
                Vec::new()
            } else {
                Vec::with_capacity(max_w_len)
            },
            offsets: [0; MAX_HASH_PARTS + 1],
            undef_counts: if track_undef {
                vec![0u64; groups]
            } else {
                Vec::new()
            },
            key_buf: if key_buf_len > 0 {
                vec![Id::UNDEF; key_buf_len]
            } else {
                Vec::new()
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_value_distinct_agg(
    ctx: &Ctx,
    table: &Table,
    agg: &Agg,
    values: Option<&[Id]>,
    key_cols: &[Option<usize>],
    group_index: Option<&Index>,
    groups: usize,
    charged: bool,
    workers: usize,
) -> Result<DistinctAggOutcome> {
    ctx.check()?;
    let is_count = matches!(agg.func, AggregateFunction::Count);
    let non_distinct = non_distinct_agg(agg);

    // Unbound variable argument (`Arg::Unbound`): every row evaluates to `Id::UNDEF`.
    let Some(vals) = values else {
        let mut acc = if !is_count && table.len > 0 {
            Running::new_generic(&non_distinct, charged)
        } else {
            Running::new(&non_distinct, charged)
        };
        acc.init_exact(groups);
        if !is_count && table.len > 0 {
            let ones_charge =
                match ctx.charge((groups as u64).saturating_mul(size_of::<u64>() as u64)) {
                    Ok(c) => c,
                    Err(e) if is_memory_budget_error(&e) => {
                        return Ok(DistinctAggOutcome::MemoryFallback {
                            during_merge: false,
                        });
                    }
                    Err(e) => return Err(e),
                };
            // Every discovered group has at least one row, and every row is `Id::UNDEF`.
            let ones = vec![1u64; groups];
            acc.add_undef_counts(ctx, &ones, &mut |_| Ok(()))?;
            drop(ones);
            drop(ones_charge);
        }
        return Ok(DistinctAggOutcome::Done {
            acc: Box::new(acc),
            payload_bytes: 0,
        });
    };

    if table.len == 0 {
        let mut acc = Running::new(&non_distinct, charged);
        acc.init_exact(groups);
        return Ok(DistinctAggOutcome::Done {
            acc: Box::new(acc),
            payload_bytes: 0,
        });
    }

    let single_group = groups == 1;
    let parts_count = (workers * 2)
        .next_power_of_two()
        .clamp(MIN_HASH_PARTS, MAX_HASH_PARTS);
    let part_mask = parts_count - 1;

    let track_undef = !is_count;
    let needs_key_buf = !single_group && !matches!(key_cols, [Some(_)]);
    let key_buf_len = if needs_key_buf { key_cols.len() } else { 0 };
    let key_buf_bytes = (key_buf_len as u64).saturating_mul(size_of::<Id>() as u64);
    let undef_vec_bytes = if track_undef {
        (groups as u64).saturating_mul(size_of::<u64>() as u64)
    } else {
        0
    };
    let flush_bytes = if is_count {
        0
    } else {
        (parts_count as u64).saturating_mul(
            (DISTINCT_FLUSH_BATCH as u64)
                .saturating_mul((size_of::<u32>() + size_of::<Id>()) as u64),
        )
    };
    let worker_fixed_bytes = (size_of::<ValueWorkerScratch>() as u64)
        .saturating_add(key_buf_bytes)
        .saturating_add(undef_vec_bytes);
    let fixed_scratch_bytes = (workers as u64)
        .saturating_mul(worker_fixed_bytes)
        .saturating_add(flush_bytes);
    let bytes_per_row: u64 = if single_group {
        (size_of::<u8>() + size_of::<Id>()) as u64
    } else {
        (size_of::<u8>() + size_of::<u16>() + size_of::<Id>() + size_of::<u16>()) as u64
    };
    let part_vec_bytes = (parts_count as u64).saturating_mul(size_of::<ValuePartState>() as u64);
    let stripe_rows = choose_distinct_stripe_rows(
        ctx,
        table.len,
        workers,
        bytes_per_row,
        fixed_scratch_bytes
            .saturating_add(undef_vec_bytes)
            .saturating_add(part_vec_bytes),
    );
    let max_w_len = stripe_rows.div_ceil(workers);
    let stripe_scratch_bytes = (workers as u64)
        .saturating_mul((max_w_len as u64).saturating_mul(bytes_per_row))
        .saturating_add(fixed_scratch_bytes);
    let stripe_charge = match ctx.charge(stripe_scratch_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        Err(e) => return Err(e),
    };
    let undef_charge = if track_undef {
        match ctx.charge(undef_vec_bytes) {
            Ok(c) => Some(c),
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(DistinctAggOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };

    let part_vec_charge = match ctx.charge(part_vec_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        Err(e) => return Err(e),
    };
    let mut part_states: Vec<ValuePartState> = Vec::with_capacity(parts_count);
    for _ in 0..parts_count {
        match ValuePartState::new(ctx, agg, groups, single_group, is_count, charged) {
            Ok(state) => part_states.push(state),
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(DistinctAggOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            Err(e) => return Err(e),
        }
    }

    let mut worker_scratch: Vec<ValueWorkerScratch> = (0..workers)
        .map(|_| ValueWorkerScratch::new(max_w_len, single_group, groups, track_undef, key_buf_len))
        .collect();
    let mut undef_counts = if track_undef {
        vec![0u64; groups]
    } else {
        Vec::new()
    };

    let mut stripe_start = 0usize;
    while stripe_start < table.len {
        ctx.check()?;
        let stripe_end = (stripe_start + stripe_rows).min(table.len);
        let stripe_len = stripe_end - stripe_start;

        // Stripe Pass 1: parallel flat radix scatter into bounded worker buffers.
        let abort = AtomicBool::new(false);
        let scatter_res: Vec<std::result::Result<(), WorkerErr>> = worker_scratch
            .par_iter_mut()
            .enumerate()
            .map(|(w, ws)| {
                let s_start = stripe_start + w * stripe_len / workers;
                let s_end = stripe_start + (w + 1) * stripe_len / workers;
                let w_len = s_end - s_start;
                ws.offsets[..=parts_count].fill(0);
                ws.out_ids.clear();
                ws.out_slots.clear();
                if track_undef {
                    ws.undef_counts.fill(0);
                }
                if w_len == 0 {
                    return Ok(());
                }
                if abort.load(Ordering::Relaxed) {
                    return Err(WorkerErr::Aborted);
                }
                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

                ws.part_ids.clear();
                let mut counts = [0usize; MAX_HASH_PARTS];
                if single_group {
                    for (i, &id) in vals[s_start..s_end].iter().enumerate() {
                        if i.is_multiple_of(4_096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        if id.is_undef() {
                            if track_undef {
                                ws.undef_counts[0] += 1;
                            }
                            ws.part_ids.push(UNDEF_PART);
                        } else {
                            let p = part_of(value_hash_single(id), part_mask);
                            ws.part_ids.push(p as u8);
                            counts[p] += 1;
                        }
                    }
                    let mut total = 0usize;
                    for (offset, &count) in ws.offsets[..parts_count]
                        .iter_mut()
                        .zip(&counts[..parts_count])
                    {
                        *offset = total;
                        total += count;
                    }
                    ws.offsets[parts_count] = total;
                    ws.out_ids.resize(total, Id::UNDEF);
                    let mut cursor = [0usize; MAX_HASH_PARTS];
                    cursor[..parts_count].copy_from_slice(&ws.offsets[..parts_count]);
                    for (i, (&id, &p)) in vals[s_start..s_end].iter().zip(&ws.part_ids).enumerate()
                    {
                        if i.is_multiple_of(4_096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        if p != UNDEF_PART {
                            let pos = cursor[p as usize];
                            cursor[p as usize] = pos + 1;
                            ws.out_ids[pos] = id;
                        }
                    }
                } else {
                    let index = group_index.expect("group index for multi-group distinct");
                    ws.slot_buf.clear();
                    for (i, &id) in vals[s_start..s_end].iter().enumerate() {
                        if i.is_multiple_of(4_096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let slot =
                            lookup_group_slot(table, key_cols, index, s_start + i, &mut ws.key_buf);
                        ws.slot_buf.push(slot as u16);
                        if id.is_undef() {
                            if track_undef {
                                ws.undef_counts[slot as usize] += 1;
                            }
                            ws.part_ids.push(UNDEF_PART);
                        } else {
                            let p = part_of(value_hash_grouped(slot, id), part_mask);
                            ws.part_ids.push(p as u8);
                            counts[p] += 1;
                        }
                    }
                    let mut total = 0usize;
                    for (offset, &count) in ws.offsets[..parts_count]
                        .iter_mut()
                        .zip(&counts[..parts_count])
                    {
                        *offset = total;
                        total += count;
                    }
                    ws.offsets[parts_count] = total;
                    ws.out_ids.resize(total, Id::UNDEF);
                    ws.out_slots.resize(total, 0);
                    let mut cursor = [0usize; MAX_HASH_PARTS];
                    cursor[..parts_count].copy_from_slice(&ws.offsets[..parts_count]);
                    for (i, ((&id, &slot), &p)) in vals[s_start..s_end]
                        .iter()
                        .zip(&ws.slot_buf)
                        .zip(&ws.part_ids)
                        .enumerate()
                    {
                        if i.is_multiple_of(4_096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        if p != UNDEF_PART {
                            let pos = cursor[p as usize];
                            cursor[p as usize] = pos + 1;
                            ws.out_ids[pos] = id;
                            ws.out_slots[pos] = slot;
                        }
                    }
                }
                Ok(())
            })
            .collect();

        let mut saw_memory = false;
        for res in scatter_res {
            match res {
                Ok(()) => {}
                Err(WorkerErr::Real(e)) => return Err(e),
                Err(WorkerErr::Memory) => saw_memory = true,
                Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
            }
        }
        if saw_memory {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        if track_undef {
            for ws in &worker_scratch {
                for (dst, &src) in undef_counts.iter_mut().zip(&ws.undef_counts) {
                    *dst += src;
                }
            }
        }

        // Stripe Pass 2: parallel per-partition deduplication and partial folding in row order.
        let abort = AtomicBool::new(false);
        let dedup_res: Vec<std::result::Result<(), WorkerErr>> = part_states
            .par_iter_mut()
            .enumerate()
            .map(|(p, part)| {
                let mut fresh_slots: Vec<u32> = if is_count {
                    Vec::new()
                } else {
                    Vec::with_capacity(DISTINCT_FLUSH_BATCH)
                };
                let mut fresh_vals: Vec<Id> = if is_count {
                    Vec::new()
                } else {
                    Vec::with_capacity(DISTINCT_FLUSH_BATCH)
                };

                for ws in &worker_scratch {
                    let lo = ws.offsets[p];
                    let hi = ws.offsets[p + 1];
                    if lo == hi {
                        continue;
                    }
                    if abort.load(Ordering::Relaxed) {
                        return Err(WorkerErr::Aborted);
                    }
                    ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

                    if single_group {
                        for (i, &id) in ws.out_ids[lo..hi].iter().enumerate() {
                            if i.is_multiple_of(1_024) {
                                if abort.load(Ordering::Relaxed) {
                                    return Err(WorkerErr::Aborted);
                                }
                                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            }
                            let h = value_hash_single(id);
                            let fresh = match &mut part.set {
                                ValueSet::Single(set) => {
                                    if set.find(h, |&x| x == id).is_some() {
                                        false
                                    } else {
                                        set.insert_unique(
                                            ctx,
                                            &abort,
                                            &mut part.mem,
                                            h,
                                            id,
                                            |&x| value_hash_single(x),
                                        )?;
                                        true
                                    }
                                }
                                ValueSet::Grouped(_) => unreachable!("single-group value set"),
                            };
                            if fresh {
                                if is_count {
                                    part.counts[0] += 1;
                                } else {
                                    fresh_slots.push(0);
                                    fresh_vals.push(id);
                                    if fresh_vals.len() >= DISTINCT_FLUSH_BATCH {
                                        flush_distinct_sum_batch(
                                            ctx,
                                            table,
                                            part,
                                            &mut fresh_slots,
                                            &mut fresh_vals,
                                        )
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    }
                                }
                            }
                        }
                    } else {
                        let ids = &ws.out_ids[lo..hi];
                        let slots = &ws.out_slots[lo..hi];
                        for (i, (&id, &slot_u16)) in ids.iter().zip(slots).enumerate() {
                            if i.is_multiple_of(1_024) {
                                if abort.load(Ordering::Relaxed) {
                                    return Err(WorkerErr::Aborted);
                                }
                                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            }
                            let slot = u32::from(slot_u16);
                            let entry = (slot, id);
                            let h = value_hash_grouped(slot, id);
                            let fresh = match &mut part.set {
                                ValueSet::Grouped(set) => {
                                    if set.find(h, |&x| x == entry).is_some() {
                                        false
                                    } else {
                                        set.insert_unique(
                                            ctx,
                                            &abort,
                                            &mut part.mem,
                                            h,
                                            entry,
                                            |&(s, v)| value_hash_grouped(s, v),
                                        )?;
                                        true
                                    }
                                }
                                ValueSet::Single(_) => unreachable!("grouped value set"),
                            };
                            if fresh {
                                if is_count {
                                    part.counts[slot as usize] += 1;
                                } else {
                                    fresh_slots.push(slot);
                                    fresh_vals.push(id);
                                    if fresh_vals.len() >= DISTINCT_FLUSH_BATCH {
                                        flush_distinct_sum_batch(
                                            ctx,
                                            table,
                                            part,
                                            &mut fresh_slots,
                                            &mut fresh_vals,
                                        )
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    }
                                }
                            }
                        }
                    }
                }

                if !fresh_vals.is_empty() {
                    flush_distinct_sum_batch(ctx, table, part, &mut fresh_slots, &mut fresh_vals)
                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                }
                Ok(())
            })
            .collect();

        let mut saw_memory = false;
        for res in dedup_res {
            match res {
                Ok(()) => {}
                Err(WorkerErr::Real(e)) => return Err(e),
                Err(WorkerErr::Memory) => saw_memory = true,
                Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
            }
        }
        if saw_memory {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        stripe_start = stripe_end;
    }

    // Release all stripe scatter scratch before deterministic partition merge.
    drop(worker_scratch);
    drop(stripe_charge);

    if is_count {
        let totals_charge =
            match ctx.charge((groups as u64).saturating_mul(size_of::<u64>() as u64)) {
                Ok(c) => c,
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(DistinctAggOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            };
        let mut totals = vec![0u64; groups];
        for part in &part_states {
            for (dst, &src) in totals.iter_mut().zip(&part.counts) {
                *dst += src;
            }
        }
        drop(part_states);
        drop(part_vec_charge);
        let mut acc = Running::new(&non_distinct, false);
        acc.init_exact(groups);
        acc.set_counts(&totals);
        drop(totals);
        drop(totals_charge);
        return Ok(DistinctAggOutcome::Done {
            acc: Box::new(acc),
            payload_bytes: 0,
        });
    }

    // Free every partition's dedup table before merging `SUM`/`AVG` subtotals.
    for part in &mut part_states {
        part.drop_set();
    }
    let into_charge = match ctx.charge((groups as u64).saturating_mul(size_of::<u32>() as u64)) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback { during_merge: true });
        }
        Err(e) => return Err(e),
    };
    let identity_into: Vec<u32> = (0..groups as u32).collect();
    let mut iter = part_states.into_iter();
    let mut base = iter.next().expect("at least one partition");
    let mut base_acc = base.acc.take().expect("SUM/AVG accumulator");
    match base_acc.add_undef_counts(ctx, &undef_counts, &mut |delta| base.retain_acc(delta)) {
        Ok(()) => {}
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback { during_merge: true });
        }
        Err(e) => return Err(e),
    }
    drop(undef_counts);
    drop(undef_charge);

    for mut part in iter {
        ctx.check()?;
        let mut other_acc = part.acc.take().expect("SUM/AVG accumulator");
        let mut retain = |delta| base.retain_acc(delta);
        let merge_res = base_acc.merge_unordered(ctx, &mut other_acc, &identity_into, &mut retain);
        match merge_res {
            Ok(()) => {}
            Err(Error::Unsupported(_)) => return Ok(DistinctAggOutcome::Refused),
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(DistinctAggOutcome::MemoryFallback { during_merge: true });
            }
            Err(e) => return Err(e),
        }
    }
    drop(identity_into);
    drop(into_charge);
    let payload_bytes = base_acc.sum_payload_bytes();
    drop(base);
    drop(part_vec_charge);
    Ok(DistinctAggOutcome::Done {
        acc: Box::new(base_acc),
        payload_bytes,
    })
}

fn flush_distinct_sum_batch(
    ctx: &Ctx,
    table: &Table,
    part: &mut ValuePartState,
    fresh_slots: &mut Vec<u32>,
    fresh_vals: &mut Vec<Id>,
) -> Result<()> {
    let mut acc = part.acc.take().expect("SUM/AVG accumulator");
    let batch = Batch {
        table,
        arg: Arg::Column(fresh_vals),
        rows: None,
        weights: None,
        base: 0,
    };
    let mut retain = |delta| part.retain_acc(delta);
    let mut budget = BatchBudget::Retain(&mut retain);
    let res = acc.add_batch(ctx, &batch, fresh_slots, &mut budget);
    part.acc = Some(acc);
    fresh_slots.clear();
    fresh_vals.clear();
    res
}

struct StarPartState {
    set: ShardedDedupTable<(u32, u64)>,
    counts: Vec<u64>,
    mem: PartMemory,
}

impl StarPartState {
    fn new(ctx: &Ctx, groups: usize, charged: bool) -> Result<Self> {
        let base = (groups as u64).saturating_mul(size_of::<u64>() as u64);
        let mem = PartMemory::new(ctx, base, charged)?;
        Ok(Self {
            set: ShardedDedupTable::new(),
            counts: vec![0u64; groups],
            mem,
        })
    }
}

struct StarWorkerScratch {
    part_ids: Vec<u8>,
    row_hashes: Vec<u64>,
    out_rows: Vec<u32>,
    out_hashes: Vec<u64>,
    offsets: [usize; MAX_HASH_PARTS + 1],
}

impl StarWorkerScratch {
    fn new(max_w_len: usize) -> Self {
        Self {
            part_ids: Vec::with_capacity(max_w_len),
            row_hashes: Vec::with_capacity(max_w_len),
            out_rows: Vec::with_capacity(max_w_len),
            out_hashes: Vec::with_capacity(max_w_len),
            offsets: [0; MAX_HASH_PARTS + 1],
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_star_distinct_agg(
    ctx: &Ctx,
    table: &Table,
    agg: &Agg,
    key_cols: &[Option<usize>],
    group_index: Option<&Index>,
    groups: usize,
    charged: bool,
    workers: usize,
) -> Result<DistinctAggOutcome> {
    ctx.check()?;
    let non_distinct = non_distinct_agg(agg);
    if table.len == 0 {
        let mut acc = Running::new(&non_distinct, false);
        acc.init_exact(groups);
        return Ok(DistinctAggOutcome::Done {
            acc: Box::new(acc),
            payload_bytes: 0,
        });
    }
    if table.cols.is_empty() {
        let counts_charge =
            match ctx.charge((groups as u64).saturating_mul(size_of::<u64>() as u64)) {
                Ok(c) => c,
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(DistinctAggOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            };
        let mut acc = Running::new(&non_distinct, false);
        acc.init_exact(groups);
        let counts = vec![1u64; groups];
        acc.set_counts(&counts);
        drop(counts);
        drop(counts_charge);
        return Ok(DistinctAggOutcome::Done {
            acc: Box::new(acc),
            payload_bytes: 0,
        });
    }

    let parts_count = (workers * 2)
        .next_power_of_two()
        .clamp(MIN_HASH_PARTS, MAX_HASH_PARTS);
    let part_mask = parts_count - 1;

    let needs_key_buf = group_index.is_some() && !matches!(key_cols, [Some(_)]);
    let key_buf_len = if needs_key_buf { key_cols.len() } else { 0 };
    let key_buf_bytes = (parts_count as u64)
        .saturating_mul((key_buf_len as u64).saturating_mul(size_of::<Id>() as u64));
    let fixed_scratch_bytes = (workers as u64)
        .saturating_mul(size_of::<StarWorkerScratch>() as u64)
        .saturating_add(key_buf_bytes);
    let bytes_per_row: u64 =
        (size_of::<u8>() + size_of::<u64>() + size_of::<u32>() + size_of::<u64>()) as u64;
    let part_vec_bytes = (parts_count as u64).saturating_mul(size_of::<StarPartState>() as u64);
    let stripe_rows = choose_distinct_stripe_rows(
        ctx,
        table.len,
        workers,
        bytes_per_row,
        fixed_scratch_bytes.saturating_add(part_vec_bytes),
    );
    let max_w_len = stripe_rows.div_ceil(workers);
    let stripe_scratch_bytes = (workers as u64)
        .saturating_mul((max_w_len as u64).saturating_mul(bytes_per_row))
        .saturating_add(fixed_scratch_bytes);
    let stripe_charge = match ctx.charge(stripe_scratch_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        Err(e) => return Err(e),
    };

    let part_vec_charge = match ctx.charge(part_vec_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        Err(e) => return Err(e),
    };
    let mut part_states: Vec<StarPartState> = Vec::with_capacity(parts_count);
    for _ in 0..parts_count {
        match StarPartState::new(ctx, groups, charged) {
            Ok(state) => part_states.push(state),
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(DistinctAggOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            Err(e) => return Err(e),
        }
    }

    let mut worker_scratch: Vec<StarWorkerScratch> = (0..workers)
        .map(|_| StarWorkerScratch::new(max_w_len))
        .collect();

    let mut stripe_start = 0usize;
    while stripe_start < table.len {
        ctx.check()?;
        let stripe_end = (stripe_start + stripe_rows).min(table.len);
        let stripe_len = stripe_end - stripe_start;

        // Stripe Pass 1: parallel full-row hashing and bounded flat radix scatter.
        let abort = AtomicBool::new(false);
        let scatter_res: Vec<std::result::Result<(), WorkerErr>> = worker_scratch
            .par_iter_mut()
            .enumerate()
            .map(|(w, ws)| {
                let s_start = stripe_start + w * stripe_len / workers;
                let s_end = stripe_start + (w + 1) * stripe_len / workers;
                let w_len = s_end - s_start;
                ws.offsets[..=parts_count].fill(0);
                ws.out_rows.clear();
                ws.out_hashes.clear();
                if w_len == 0 {
                    return Ok(());
                }
                if abort.load(Ordering::Relaxed) {
                    return Err(WorkerErr::Aborted);
                }
                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

                ws.part_ids.clear();
                ws.row_hashes.clear();
                let mut counts = [0usize; MAX_HASH_PARTS];
                for offset in 0..w_len {
                    if offset.is_multiple_of(4_096) {
                        if abort.load(Ordering::Relaxed) {
                            return Err(WorkerErr::Aborted);
                        }
                        ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                    }
                    let h = full_row_hash(table, s_start + offset);
                    let p = part_of(h, part_mask);
                    ws.row_hashes.push(h);
                    ws.part_ids.push(p as u8);
                    counts[p] += 1;
                }
                let mut total = 0usize;
                for (offset, &count) in ws.offsets[..parts_count]
                    .iter_mut()
                    .zip(&counts[..parts_count])
                {
                    *offset = total;
                    total += count;
                }
                ws.offsets[parts_count] = total;
                ws.out_rows.resize(total, 0);
                ws.out_hashes.resize(total, 0);
                let mut cursor = [0usize; MAX_HASH_PARTS];
                cursor[..parts_count].copy_from_slice(&ws.offsets[..parts_count]);
                for (offset, (&h, &p)) in ws.row_hashes.iter().zip(&ws.part_ids).enumerate() {
                    if offset.is_multiple_of(4_096) {
                        if abort.load(Ordering::Relaxed) {
                            return Err(WorkerErr::Aborted);
                        }
                        ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                    }
                    let pos = cursor[p as usize];
                    cursor[p as usize] = pos + 1;
                    ws.out_rows[pos] = (s_start + offset) as u32;
                    ws.out_hashes[pos] = h;
                }
                Ok(())
            })
            .collect();

        let mut saw_memory = false;
        for res in scatter_res {
            match res {
                Ok(()) => {}
                Err(WorkerErr::Real(e)) => return Err(e),
                Err(WorkerErr::Memory) => saw_memory = true,
                Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
            }
        }
        if saw_memory {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }

        // Stripe Pass 2: parallel per-partition full-row deduplication.
        let abort = AtomicBool::new(false);
        let dedup_res: Vec<std::result::Result<(), WorkerErr>> = part_states
            .par_iter_mut()
            .enumerate()
            .map(|(p, part)| {
                let mut key_buf = if key_buf_len > 0 {
                    vec![Id::UNDEF; key_buf_len]
                } else {
                    Vec::new()
                };
                for ws in &worker_scratch {
                    let lo = ws.offsets[p];
                    let hi = ws.offsets[p + 1];
                    if lo == hi {
                        continue;
                    }
                    if abort.load(Ordering::Relaxed) {
                        return Err(WorkerErr::Aborted);
                    }
                    ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

                    for (i, (&r, &h)) in ws.out_rows[lo..hi]
                        .iter()
                        .zip(&ws.out_hashes[lo..hi])
                        .enumerate()
                    {
                        if i.is_multiple_of(1_024) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let found = part
                            .set
                            .find(h, |&(existing, eh)| {
                                eh == h && rows_equal(table, existing as usize, r as usize)
                            })
                            .is_some();
                        if !found {
                            part.set.insert_unique(
                                ctx,
                                &abort,
                                &mut part.mem,
                                h,
                                (r, h),
                                |&(_, eh)| eh,
                            )?;
                            let slot = match group_index {
                                None => 0usize,
                                Some(index) => lookup_group_slot(
                                    table,
                                    key_cols,
                                    index,
                                    r as usize,
                                    &mut key_buf,
                                ) as usize,
                            };
                            part.counts[slot] += 1;
                        }
                    }
                }
                Ok(())
            })
            .collect();

        let mut saw_memory = false;
        for res in dedup_res {
            match res {
                Ok(()) => {}
                Err(WorkerErr::Real(e)) => return Err(e),
                Err(WorkerErr::Memory) => saw_memory = true,
                Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
            }
        }
        if saw_memory {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        stripe_start = stripe_end;
    }

    drop(worker_scratch);
    drop(stripe_charge);

    let totals_charge = match ctx.charge((groups as u64).saturating_mul(size_of::<u64>() as u64)) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => {
            return Ok(DistinctAggOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        Err(e) => return Err(e),
    };
    let mut totals = vec![0u64; groups];
    for part in &part_states {
        for (dst, &src) in totals.iter_mut().zip(&part.counts) {
            *dst += src;
        }
    }
    drop(part_states);
    drop(part_vec_charge);
    let mut acc = Running::new(&non_distinct, false);
    acc.init_exact(groups);
    acc.set_counts(&totals);
    drop(totals);
    drop(totals_charge);
    Ok(DistinctAggOutcome::Done {
        acc: Box::new(acc),
        payload_bytes: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_low_card_distinct(
    ctx: &Ctx,
    table: &Table,
    key_cols: &[Option<usize>],
    agg_list: &[Agg],
    agg_kinds: &[ParAggKind],
    sources: &[Source],
    expr_buf: &mut ExprScratch<'_>,
    vars: &[VarId],
    charged: bool,
    eager: bool,
    per_group: u64,
    acc_group_bytes: u64,
    workers: usize,
) -> Result<RangeOutcome> {
    let nk = key_cols.len();
    let width = vars.len();
    let len = table.len;
    let computed_slice = &expr_buf.as_ref().expect("computed columns").0;

    let range_indices: Vec<usize> = agg_kinds
        .iter()
        .enumerate()
        .filter_map(|(a, &k)| (k == ParAggKind::RangeMergeable).then_some(a))
        .collect();
    let range_aggs: Vec<Agg> = range_indices
        .iter()
        .map(|&a| non_distinct_agg(&agg_list[a]))
        .collect();
    let range_probe = accumulators(ctx, &range_aggs, charged, false);
    let range_per_group = group_bytes_per_entry(nk, &range_probe);
    let range_acc_group_bytes: u64 = range_probe.iter().map(|a| a.group_bytes()).sum();
    drop(range_probe);

    let mut refused = vec![false; agg_list.len()];
    for (a, &k) in agg_kinds.iter().enumerate() {
        if k == ParAggKind::SerialRefold {
            refused[a] = true;
        }
    }

    // Phase 1: discover global groups in first-appearance order and fold range-mergeable
    // aggregates across contiguous slices. Skipped entirely for ungrouped pure-DISTINCT.
    let mut merged = if nk == 0 && range_indices.is_empty() {
        ctx.check_rows(1)?;
        if eager {
            ctx.check_output_rows(1)?;
        }
        let mut state = match LocalState::new(ctx, 0, &[], charged, per_group, acc_group_bytes) {
            Ok(s) => s,
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(RangeOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            Err(e) => return Err(e),
        };
        if let Err(e) = state.insert_ungrouped(0) {
            if is_memory_budget_error(&e) {
                return Ok(RangeOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            return Err(e);
        }
        if eager && let Err(e) = ctx.check_output(1, width) {
            if is_memory_budget_error(&e) {
                return Ok(RangeOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            return Err(e);
        }
        state
    } else {
        let abort = AtomicBool::new(false);
        let results: Vec<std::result::Result<LocalState, WorkerErr>> = (0..workers)
            .into_par_iter()
            .map(|w| {
                let start = w * len / workers;
                let end = (w + 1) * len / workers;
                if abort.load(Ordering::Relaxed) {
                    return Err(WorkerErr::Aborted);
                }
                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

                let mut local = LocalState::new(
                    ctx,
                    nk,
                    &range_aggs,
                    charged,
                    range_per_group,
                    range_acc_group_bytes,
                )
                .map_err(|e| WorkerErr::from_error(e, &abort))?;
                if nk == 0 {
                    ctx.check_rows(1)
                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                    if eager {
                        ctx.check_output_rows(1)
                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                    }
                    local
                        .insert_ungrouped(start as u32)
                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                }

                let needs_key_buf = nk > 0 && !matches!(key_cols, [Some(_)]);
                let _key_buf_charge = if needs_key_buf {
                    Some(
                        ctx.charge((nk as u64).saturating_mul(size_of::<Id>() as u64))
                            .map_err(|e| WorkerErr::from_error(e, &abort))?,
                    )
                } else {
                    None
                };
                let slot_cap = if !range_indices.is_empty() {
                    (end - start).min(CHUNK_ROWS)
                } else {
                    0
                };
                let _slot_charge = if slot_cap > 0 {
                    Some(
                        ctx.charge((slot_cap as u64).saturating_mul(size_of::<u32>() as u64))
                            .map_err(|e| WorkerErr::from_error(e, &abort))?,
                    )
                } else {
                    None
                };
                let mut slots: Vec<u32> = Vec::with_capacity(slot_cap);
                let mut key_buf: Vec<Id> = if needs_key_buf {
                    vec![Id::UNDEF; nk]
                } else {
                    Vec::new()
                };
                let mut base = start;
                while base < end {
                    if abort.load(Ordering::Relaxed) {
                        return Err(WorkerErr::Aborted);
                    }
                    ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                    let chunk_end = end.min(base + CHUNK_ROWS);
                    let chunk_len = chunk_end - base;
                    if !range_indices.is_empty() {
                        slots.clear();
                    }

                    if nk == 0 {
                        if !range_indices.is_empty() {
                            slots.resize(chunk_len, 0);
                        }
                    } else if let [Some(col)] = key_cols {
                        let column = &table.cols[*col];
                        for (offset, &id) in column[base..chunk_end].iter().enumerate() {
                            if offset.is_multiple_of(1024) {
                                if abort.load(Ordering::Relaxed) {
                                    return Err(WorkerErr::Aborted);
                                }
                                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            }
                            let found = match &local.index {
                                Index::One(index) => index.get(&id).copied(),
                                Index::Many(_) => unreachable!("a one-key index"),
                            };
                            let slot = match found {
                                Some(g) => g,
                                None => {
                                    if local.groups >= RANGE_SPLIT_MAX_GROUPS {
                                        abort.store(true, Ordering::Relaxed);
                                        return Err(WorkerErr::TooManyGroups);
                                    }
                                    let next_groups = local.groups.saturating_add(1);
                                    ctx.check_rows(next_groups)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    if eager {
                                        ctx.check_output_rows(next_groups)
                                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    }
                                    local
                                        .insert(ctx, &[id], (base + offset) as u32)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?
                                }
                            };
                            if !range_indices.is_empty() {
                                slots.push(slot);
                            }
                        }
                    } else {
                        for row in base..chunk_end {
                            if (row - base).is_multiple_of(1024) {
                                if abort.load(Ordering::Relaxed) {
                                    return Err(WorkerErr::Aborted);
                                }
                                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            }
                            for (k, col) in key_buf.iter_mut().zip(key_cols) {
                                *k = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
                            }
                            let found = match &local.index {
                                Index::One(index) => index.get(&key_buf[0]).copied(),
                                Index::Many(index) => index.get(key_buf.as_slice()).copied(),
                            };
                            let slot = match found {
                                Some(g) => g,
                                None => {
                                    if local.groups >= RANGE_SPLIT_MAX_GROUPS {
                                        abort.store(true, Ordering::Relaxed);
                                        return Err(WorkerErr::TooManyGroups);
                                    }
                                    let next_groups = local.groups.saturating_add(1);
                                    ctx.check_rows(next_groups)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    if eager {
                                        ctx.check_output_rows(next_groups)
                                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    }
                                    local
                                        .insert(ctx, &key_buf, row as u32)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?
                                }
                            };
                            if !range_indices.is_empty() {
                                slots.push(slot);
                            }
                        }
                    }

                    #[cfg(test)]
                    if !range_indices.is_empty() {
                        slot_test_hook::observe(ctx, 1, chunk_len, slot_cap);
                    }
                    for (ri, &orig_a) in range_indices.iter().enumerate() {
                        if abort.load(Ordering::Relaxed) {
                            return Err(WorkerErr::Aborted);
                        }
                        ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        let arg = match (&sources[orig_a], &computed_slice[orig_a]) {
                            (_, Some(values)) => Arg::Column(&values[base..chunk_end]),
                            (Source::Star | Source::Rows, _) => Arg::Star,
                            (Source::Column(Some(c)), _) => {
                                Arg::Column(&table.cols[*c][base..chunk_end])
                            }
                            (Source::Column(None), _) => Arg::Unbound,
                            (Source::Expr(_), None) => unreachable!("a computed argument"),
                        };
                        let batch = Batch {
                            table,
                            arg,
                            rows: None,
                            weights: None,
                            base,
                        };
                        let old_gb = local.accs[ri].group_bytes();
                        let mut acc = std::mem::replace(&mut local.accs[ri], Box::new(NoopAcc));
                        let mut retain = |delta| local.record_growth(ri, delta);
                        let mut budget = BatchBudget::Retain(&mut retain);
                        let add_res = acc.add_batch(ctx, &batch, &slots, &mut budget);
                        local.accs[ri] = acc;
                        local.finish_acc_update(ri, old_gb, nk);
                        add_res.map_err(|e| WorkerErr::from_error(e, &abort))?;
                    }
                    base = chunk_end;
                }
                Ok(local)
            })
            .collect();

        let mut parts: Vec<LocalState> = Vec::with_capacity(workers);
        let mut saw_memory = false;
        let mut saw_too_many = false;
        for res in results {
            match res {
                Ok(state) => parts.push(state),
                Err(WorkerErr::Real(err)) => return Err(err),
                Err(WorkerErr::Memory) => saw_memory = true,
                Err(WorkerErr::TooManyGroups) => saw_too_many = true,
                Err(WorkerErr::Aborted) => {}
            }
        }
        if saw_memory {
            return Ok(RangeOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        if saw_too_many {
            return Ok(RangeOutcome::TooManyGroups);
        }

        let max_part_groups = parts.iter().skip(1).map(|p| p.groups).max().unwrap_or(0);
        let into_charge = if max_part_groups > 0 {
            match ctx.charge((max_part_groups as u64).saturating_mul(size_of::<u32>() as u64)) {
                Ok(c) => Some(c),
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(RangeOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let mut iter = parts.into_iter();
        let mut state = iter.next().expect("at least one worker");
        ctx.check_rows(state.groups)?;
        if eager && let Err(e) = ctx.check_output(state.groups, width) {
            if is_memory_budget_error(&e) {
                return Ok(RangeOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            return Err(e);
        }

        let mut into: Vec<u32> = Vec::with_capacity(max_part_groups);
        for mut part in iter {
            ctx.check()?;
            into.clear();
            into.reserve(part.groups);
            if nk == 0 {
                into.push(0);
            } else {
                for g in 0..part.groups {
                    let key = &part.order[g * nk..(g + 1) * nk];
                    let found = match &state.index {
                        Index::One(index) => index.get(&key[0]).copied(),
                        Index::Many(index) => index.get(key).copied(),
                    };
                    let slot = match found {
                        Some(slot) => slot,
                        None => {
                            if state.groups >= RANGE_SPLIT_MAX_GROUPS {
                                return Ok(RangeOutcome::TooManyGroups);
                            }
                            ctx.check_rows(state.groups.saturating_add(1))?;
                            if eager
                                && let Err(e) =
                                    ctx.check_output(state.groups.saturating_add(1), width)
                            {
                                if is_memory_budget_error(&e) {
                                    return Ok(RangeOutcome::MemoryFallback {
                                        during_merge: false,
                                    });
                                }
                                return Err(e);
                            }
                            match state.insert(ctx, key, part.first_row[g]) {
                                Ok(slot) => slot,
                                Err(e) if is_memory_budget_error(&e) => {
                                    return Ok(RangeOutcome::MemoryFallback {
                                        during_merge: false,
                                    });
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    };
                    into.push(slot);
                }
            }
            for (ri, &orig_a) in range_indices.iter().enumerate() {
                if refused[orig_a] {
                    continue;
                }
                let old_gb = state.accs[ri].group_bytes();
                let mut acc = std::mem::replace(&mut state.accs[ri], Box::new(NoopAcc));
                let mut retain = |delta| state.record_growth(ri, delta);
                let merge_res = acc.merge(ctx, &mut *part.accs[ri], &into, &mut retain);
                state.accs[ri] = acc;
                state.finish_acc_update(ri, old_gb, nk);
                match merge_res {
                    Ok(()) => {}
                    Err(Error::Unsupported(_)) => {
                        refused[orig_a] = true;
                    }
                    Err(e) if is_memory_budget_error(&e) => {
                        return Ok(RangeOutcome::MemoryFallback { during_merge: true });
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        drop(into);
        drop(into_charge);

        // For `MIN(DISTINCT)` / `MAX(DISTINCT)` folded as non-distinct `Best`, refuse if
        // any group observed a non-transitive ordering hazard even within a single slice.
        for (ri, &orig_a) in range_indices.iter().enumerate() {
            if !refused[orig_a]
                && agg_list[orig_a].distinct
                && matches!(
                    agg_list[orig_a].func,
                    AggregateFunction::Min | AggregateFunction::Max
                )
                && state.accs[ri]
                    .as_any()
                    .downcast_ref::<Running>()
                    .is_some_and(Running::has_best_hazard)
            {
                refused[orig_a] = true;
            }
        }
        state
    };

    if merged.groups == 0 {
        *expr_buf = None;
        return Ok(RangeOutcome::Done(Table::new(vars.to_vec())));
    }

    // Align `merged.accs` and `merged.acc_growth` with full `agg_list` indices.
    let mut full_accs: Vec<Box<dyn Accumulator>> = agg_list
        .iter()
        .map(|a| accumulator(ctx, &non_distinct_agg(a), false, false))
        .collect();
    let mut full_growth = vec![0u64; agg_list.len()];
    let prev_accs = std::mem::take(&mut merged.accs);
    let prev_growth = std::mem::take(&mut merged.acc_growth);
    for ((&orig_a, acc), g) in range_indices.iter().zip(prev_accs).zip(prev_growth) {
        full_accs[orig_a] = acc;
        full_growth[orig_a] = g;
    }
    merged.accs = full_accs;
    merged.acc_growth = full_growth;
    let extra_group_bytes = acc_group_bytes.saturating_sub(range_acc_group_bytes);
    if !(nk == 0 && range_indices.is_empty())
        && extra_group_bytes > 0
        && let Err(e) = merged.retain((merged.groups as u64).saturating_mul(extra_group_bytes))
    {
        if is_memory_budget_error(&e) {
            return Ok(RangeOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        return Err(e);
    }
    merged.refresh_group_bytes(nk);

    // Phase 2: parallel hash-partitioned DISTINCT per `ValueDistinct` / `StarDistinct`
    // aggregate, dropping each aggregate's partition buffers and dedup sets immediately
    // before moving to the next aggregate.
    for (a, &kind) in agg_kinds.iter().enumerate() {
        ctx.check()?;
        match kind {
            ParAggKind::RangeMergeable | ParAggKind::SerialRefold => {}
            ParAggKind::ValueDistinct => {
                let values = match (&sources[a], &computed_slice[a]) {
                    (_, Some(values)) => Some(values.as_slice()),
                    (Source::Column(Some(c)), _) => Some(table.cols[*c].as_slice()),
                    (Source::Column(None), _) => None,
                    (Source::Star | Source::Rows, _) => {
                        unreachable!("ValueDistinct always has an expression argument")
                    }
                    (Source::Expr(_), None) => unreachable!("a computed argument"),
                };
                let group_index = (merged.groups > 1).then_some(&merged.index);
                match run_value_distinct_agg(
                    ctx,
                    table,
                    &agg_list[a],
                    values,
                    key_cols,
                    group_index,
                    merged.groups,
                    charged,
                    workers,
                )? {
                    DistinctAggOutcome::Done { acc, payload_bytes } => {
                        let extra_acc = (merged.groups as u64).saturating_mul(
                            acc.group_bytes()
                                .saturating_sub(merged.accs[a].group_bytes()),
                        );
                        if extra_acc > 0
                            && let Err(e) = merged.retain(extra_acc)
                        {
                            if is_memory_budget_error(&e) {
                                return Ok(RangeOutcome::MemoryFallback { during_merge: true });
                            }
                            return Err(e);
                        }
                        if payload_bytes > 0
                            && let Err(e) = merged.record_growth(a, payload_bytes)
                        {
                            if is_memory_budget_error(&e) {
                                return Ok(RangeOutcome::MemoryFallback { during_merge: true });
                            }
                            return Err(e);
                        }
                        merged.accs[a] = acc;
                        merged.refresh_group_bytes(nk);
                    }
                    DistinctAggOutcome::Refused => {
                        refused[a] = true;
                    }
                    DistinctAggOutcome::MemoryFallback { during_merge } => {
                        return Ok(RangeOutcome::MemoryFallback { during_merge });
                    }
                }
            }
            ParAggKind::StarDistinct => {
                let group_index = (merged.groups > 1).then_some(&merged.index);
                match run_star_distinct_agg(
                    ctx,
                    table,
                    &agg_list[a],
                    key_cols,
                    group_index,
                    merged.groups,
                    charged,
                    workers,
                )? {
                    DistinctAggOutcome::Done { acc, .. } => {
                        merged.accs[a] = acc;
                    }
                    DistinctAggOutcome::Refused => {
                        refused[a] = true;
                    }
                    DistinctAggOutcome::MemoryFallback { during_merge } => {
                        return Ok(RangeOutcome::MemoryFallback { during_merge });
                    }
                }
            }
        }
    }

    // Phase 3: sequentially re-fold only refused or order-sensitive `DISTINCT` / stat
    // aggregates using the already-built global group index.
    if refused.iter().any(|&r| r) {
        let track = merged.charge.is_some();
        for (a, &is_refused) in refused.iter().enumerate() {
            if is_refused {
                let mut acc = accumulator(ctx, &agg_list[a], track, false);
                acc.init(merged.groups);
                merged.reset_acc(a, acc, nk);
            }
        }
        let needs_refold_key_buf = merged.groups > 1 && !matches!(key_cols, [Some(_)]);
        let refold_key_buf_charge = if needs_refold_key_buf {
            match ctx.charge((nk as u64).saturating_mul(size_of::<Id>() as u64)) {
                Ok(c) => Some(c),
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(RangeOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let slot_cap = len.min(CHUNK_ROWS);
        let slot_charge =
            match ctx.charge((slot_cap as u64).saturating_mul(size_of::<u32>() as u64)) {
                Ok(c) => c,
                Err(e) if is_memory_budget_error(&e) => {
                    return Ok(RangeOutcome::MemoryFallback {
                        during_merge: false,
                    });
                }
                Err(e) => return Err(e),
            };
        let mut slots: Vec<u32> = Vec::with_capacity(slot_cap);
        let mut key_buf: Vec<Id> = if needs_refold_key_buf {
            vec![Id::UNDEF; nk]
        } else {
            Vec::new()
        };
        let mut base = 0;
        while base < len {
            ctx.check()?;
            let chunk_end = len.min(base + CHUNK_ROWS);
            let chunk_len = chunk_end - base;
            slots.clear();
            if merged.groups == 1 {
                slots.resize(chunk_len, 0);
            } else if let [Some(col)] = key_cols {
                let column = &table.cols[*col];
                let Index::One(index) = &merged.index else {
                    unreachable!("a one-key index")
                };
                for (offset, &id) in column[base..chunk_end].iter().enumerate() {
                    if offset.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    slots.push(*index.get(&id).expect("group already indexed"));
                }
            } else {
                for row in base..chunk_end {
                    if (row - base).is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    slots.push(lookup_group_slot(
                        table,
                        key_cols,
                        &merged.index,
                        row,
                        &mut key_buf,
                    ));
                }
            }
            #[cfg(test)]
            slot_test_hook::observe(ctx, 3, chunk_len, slot_cap);
            for (a, &is_refused) in refused.iter().enumerate() {
                if !is_refused {
                    continue;
                }
                ctx.check()?;
                let arg = match (&sources[a], &computed_slice[a]) {
                    (_, Some(values)) => Arg::Column(&values[base..chunk_end]),
                    (Source::Star | Source::Rows, _) => Arg::Star,
                    (Source::Column(Some(c)), _) => Arg::Column(&table.cols[*c][base..chunk_end]),
                    (Source::Column(None), _) => Arg::Unbound,
                    (Source::Expr(_), None) => unreachable!("a computed argument"),
                };
                let batch = Batch {
                    table,
                    arg,
                    rows: None,
                    weights: None,
                    base,
                };
                let old_gb = merged.accs[a].group_bytes();
                let mut acc = std::mem::replace(&mut merged.accs[a], Box::new(NoopAcc));
                let mut retain = |delta| merged.record_growth(a, delta);
                let mut budget = BatchBudget::Retain(&mut retain);
                let add_res = acc.add_batch(ctx, &batch, &slots, &mut budget);
                merged.accs[a] = acc;
                merged.finish_acc_update(a, old_gb, nk);
                if let Err(e) = add_res {
                    if is_memory_budget_error(&e) {
                        return Ok(RangeOutcome::MemoryFallback {
                            during_merge: false,
                        });
                    }
                    return Err(e);
                }
            }
            base = chunk_end;
        }
        drop(key_buf);
        drop(slots);
        drop(slot_charge);
        drop(refold_key_buf_charge);
    }

    // Phase 4: release dead lookup structures, probe combined output + finish-interning
    // memory before dropping expression scratch and committing to infallible `finish()`.
    merged.release_index();
    merged.first_row = Vec::new();
    merged.shrink_charge(
        (merged.groups as u64)
            .saturating_mul(nk as u64 * 8 + merged.acc_group_bytes)
            .saturating_add(merged.total_growth()),
    );

    ctx.check()?;
    ctx.check_rows(merged.groups)?;
    if eager && let Err(e) = ctx.check_output(merged.groups, width) {
        if is_memory_budget_error(&e) {
            return Ok(RangeOutcome::MemoryFallback {
                during_merge: false,
            });
        }
        return Err(e);
    }

    let mut finish_memory = FinishMemory::default();
    for acc in &merged.accs {
        ctx.check()?;
        finish_memory.add_serial(acc.finish_memory(ctx)?);
    }
    let assembly_peak = (if eager {
        table_bytes(merged.groups, width)
    } else {
        0
    })
    .saturating_add(finish_memory.retained)
    .saturating_add(finish_memory.scratch);
    if assembly_peak > 0 {
        match ctx.charge(assembly_peak) {
            Ok(probe) => drop(probe),
            Err(e) if is_memory_budget_error(&e) => {
                return Ok(RangeOutcome::MemoryFallback {
                    during_merge: false,
                });
            }
            Err(e) => return Err(e),
        }
    }

    *expr_buf = None;

    let n = merged.groups;
    let mut out = Table::new(vars.to_vec());
    for col in &mut out.cols {
        col.reserve_exact(n);
    }
    for k in 0..nk {
        for g in 0..n {
            if g.is_multiple_of(4_096) {
                ctx.check()?;
            }
            out.cols[k].push(merged.order[g * nk + k]);
        }
    }
    merged.order = Vec::new();
    merged.shrink_charge(
        (n as u64)
            .saturating_mul(merged.acc_group_bytes)
            .saturating_add(merged.total_growth()),
    );
    for (a, acc) in merged.accs.iter_mut().enumerate() {
        ctx.check()?;
        for g in 0..n {
            if g.is_multiple_of(1024) {
                ctx.check()?;
            }
            let id = acc.finish(ctx, g)?;
            out.cols[nk + a].push(id);
        }
    }
    ctx.check()?;
    out.len = n;
    Ok(RangeOutcome::Done(out))
}

#[allow(clippy::too_many_arguments)]
fn run_hash_partitioned(
    ctx: &Ctx,
    table: &Table,
    key_cols: &[Option<usize>],
    agg_list: &[Agg],
    sources: &[Source],
    expr_buf: &mut ExprScratch<'_>,
    vars: &[VarId],
    charged: bool,
    eager: bool,
    per_group: u64,
    acc_group_bytes: u64,
    workers: usize,
) -> Result<Option<Table>> {
    let nk = key_cols.len();
    let width = vars.len();
    let len = table.len;
    let parts_count = (workers * 2)
        .next_power_of_two()
        .clamp(MIN_HASH_PARTS, MAX_HASH_PARTS);
    let part_mask = parts_count - 1;

    // Pre-admit worst-case radix bucket scratch including all preallocated buckets and
    // transient Vec reallocation peaks; fall back to sequential if memory refuses.
    let reserve_per_bucket = ((len / workers) / parts_count).clamp(16, 4_096);
    let initial_bucket_bytes =
        (workers * parts_count) as u64 * (reserve_per_bucket as u64 * 4 + 64);
    let radix_retained_bytes = (len as u64)
        .saturating_mul(8)
        .saturating_add(initial_bucket_bytes)
        .saturating_add(4096);
    let radix_realloc_bytes = (len as u64).saturating_mul(4);
    let radix_charge = match ctx.charge(radix_retained_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let realloc_charge = match ctx.charge(radix_realloc_bytes) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    };

    // Pass 1: bucket row indices into `parts_count` disjoint key-hash partitions per worker.
    let abort = AtomicBool::new(false);
    let bucket_results: Vec<std::result::Result<Vec<Vec<u32>>, WorkerErr>> = (0..workers)
        .into_par_iter()
        .map(|w| {
            let start = w * len / workers;
            let end = (w + 1) * len / workers;
            if abort.load(Ordering::Relaxed) {
                return Err(WorkerErr::Aborted);
            }
            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
            let mut buckets: Vec<Vec<u32>> = (0..parts_count)
                .map(|_| Vec::with_capacity(reserve_per_bucket))
                .collect();
            match key_cols {
                [Some(c)] => {
                    let col = &table.cols[*c];
                    for (offset, &id) in col[start..end].iter().enumerate() {
                        if offset.is_multiple_of(4096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let p = (mix64(id.0) as usize) & part_mask;
                        buckets[p].push((start + offset) as u32);
                    }
                }
                [Some(c0), Some(c1)] => {
                    let (col0, col1) = (&table.cols[*c0], &table.cols[*c1]);
                    for row in start..end {
                        if (row - start).is_multiple_of(4096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let h = mix64(mix64(col0[row].0) ^ col1[row].0);
                        buckets[(h as usize) & part_mask].push(row as u32);
                    }
                }
                _ => {
                    for row in start..end {
                        if (row - start).is_multiple_of(4096) {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                        let h = crate::sparql::cursor::row_hash(
                            0,
                            key_cols
                                .iter()
                                .map(|k| k.map_or(Id::UNDEF, |c| table.cols[c][row])),
                        );
                        buckets[(h as usize) & part_mask].push(row as u32);
                    }
                }
            }
            #[cfg(test)]
            slot_test_hook::observe(ctx, SCATTERED, end - start, 0);
            Ok(buckets)
        })
        .collect();
    drop(realloc_charge);

    let mut worker_buckets: Vec<Vec<Vec<u32>>> = Vec::with_capacity(workers);
    let mut saw_memory = false;
    for res in bucket_results {
        match res {
            Ok(b) => worker_buckets.push(b),
            Err(WorkerErr::Real(e)) => return Err(e),
            Err(WorkerErr::Memory) => saw_memory = true,
            Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
        }
    }
    if saw_memory {
        return Ok(None);
    }

    // Pass 2: fold each partition independently in worker order (exact original row order).
    let computed_slice = &expr_buf.as_ref().expect("computed columns").0;
    let has_distinct_star = agg_list.iter().any(|a| a.distinct && a.expr.is_none());
    let global_groups = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);

    let part_results: Vec<std::result::Result<LocalState, WorkerErr>> = (0..parts_count)
        .into_par_iter()
        .map(|p| {
            let total_rows: usize = worker_buckets.iter().map(|wb| wb[p].len()).sum();
            if total_rows == 0 {
                return Ok(LocalState::empty(nk, per_group, acc_group_bytes));
            }
            if abort.load(Ordering::Relaxed) {
                return Err(WorkerErr::Aborted);
            }
            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;

            let chunk_cap = total_rows.min(HASH_PART_CHUNK_ROWS);
            let chunk_scratch = (chunk_cap as u64)
                .saturating_mul(
                    4 + 8
                        + if has_distinct_star {
                            table.cols.len() as u64 * 8
                        } else {
                            0
                        },
                )
                .saturating_add(256);
            let _chunk_charge = ctx
                .charge(chunk_scratch)
                .map_err(|e| WorkerErr::from_error(e, &abort))?;

            let mut local = LocalState::new(ctx, nk, agg_list, charged, per_group, acc_group_bytes)
                .map_err(|e| WorkerErr::from_error(e, &abort))?;
            let mut slots: Vec<u32> = Vec::with_capacity(chunk_cap);
            let mut vals: Vec<Id> = Vec::with_capacity(chunk_cap);
            let mut key_buf: Vec<Id> = vec![Id::UNDEF; nk];
            let mut chunk_table = if has_distinct_star {
                Some(Table::new(table.vars.clone()))
            } else {
                None
            };
            let mut uncounted_groups: usize = 0;

            for wb in &worker_buckets {
                for chunk in wb[p].chunks(HASH_PART_CHUNK_ROWS) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(WorkerErr::Aborted);
                    }
                    ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                    slots.clear();

                    if let [Some(c)] = key_cols {
                        let col = &table.cols[*c];
                        let mut base = 0;
                        while base < chunk.len() {
                            if abort.load(Ordering::Relaxed) {
                                return Err(WorkerErr::Aborted);
                            }
                            ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            let end = chunk.len().min(base + 1024);
                            for &r in &chunk[base..end] {
                                let id = col[r as usize];
                                let found = match &local.index {
                                    Index::One(index) => index.get(&id).copied(),
                                    Index::Many(_) => unreachable!("a one-key index"),
                                };
                                let slot = match found {
                                    Some(g) => g,
                                    None => {
                                        let g = local
                                            .insert(ctx, &[id], r)
                                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                        uncounted_groups += 1;
                                        if uncounted_groups >= 64 {
                                            let total = global_groups
                                                .fetch_add(uncounted_groups, Ordering::Relaxed)
                                                + uncounted_groups;
                                            uncounted_groups = 0;
                                            ctx.check_rows(total)
                                                .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                            if eager {
                                                ctx.check_output(total, width).map_err(|e| {
                                                    WorkerErr::from_error(e, &abort)
                                                })?;
                                            }
                                        }
                                        g
                                    }
                                };
                                slots.push(slot);
                            }
                            base = end;
                        }
                    } else {
                        for (i, &r) in chunk.iter().enumerate() {
                            if i.is_multiple_of(1024) {
                                if abort.load(Ordering::Relaxed) {
                                    return Err(WorkerErr::Aborted);
                                }
                                ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                            }
                            let row = r as usize;
                            for (k, col) in key_buf.iter_mut().zip(key_cols) {
                                *k = col.map_or(Id::UNDEF, |c| table.cols[c][row]);
                            }
                            let found = match &local.index {
                                Index::One(index) => index.get(&key_buf[0]).copied(),
                                Index::Many(index) => index.get(key_buf.as_slice()).copied(),
                            };
                            let slot = match found {
                                Some(g) => g,
                                None => {
                                    let g = local
                                        .insert(ctx, &key_buf, r)
                                        .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                    uncounted_groups += 1;
                                    if uncounted_groups >= 64 {
                                        let total = global_groups
                                            .fetch_add(uncounted_groups, Ordering::Relaxed)
                                            + uncounted_groups;
                                        uncounted_groups = 0;
                                        ctx.check_rows(total)
                                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                        if eager {
                                            ctx.check_output(total, width)
                                                .map_err(|e| WorkerErr::from_error(e, &abort))?;
                                        }
                                    }
                                    g
                                }
                            };
                            slots.push(slot);
                        }
                    }

                    if uncounted_groups > 0 {
                        let total = global_groups.fetch_add(uncounted_groups, Ordering::Relaxed)
                            + uncounted_groups;
                        uncounted_groups = 0;
                        ctx.check_rows(total)
                            .map_err(|e| WorkerErr::from_error(e, &abort))?;
                        if eager {
                            ctx.check_output(total, width)
                                .map_err(|e| WorkerErr::from_error(e, &abort))?;
                        }
                    }

                    if let Some(ct) = &mut chunk_table {
                        for (to, from) in ct.cols.iter_mut().zip(&table.cols) {
                            to.clear();
                            to.extend(chunk.iter().map(|&r| from[r as usize]));
                        }
                        ct.len = chunk.len();
                    }

                    #[cfg(test)]
                    slot_test_hook::observe(ctx, FOLDING, chunk.len(), chunk_cap);
                    let mut last_gathered_col: Option<usize> = None;
                    for (a, values) in computed_slice.iter().enumerate() {
                        if abort.load(Ordering::Relaxed) {
                            return Err(WorkerErr::Aborted);
                        }
                        ctx.check().map_err(|e| WorkerErr::from_error(e, &abort))?;
                        let batch = match (&sources[a], values) {
                            (_, Some(values)) => {
                                last_gathered_col = None;
                                vals.clear();
                                vals.extend(chunk.iter().map(|&r| values[r as usize]));
                                Batch {
                                    table,
                                    arg: Arg::Column(&vals),
                                    rows: None,
                                    weights: None,
                                    base: 0,
                                }
                            }
                            (Source::Column(Some(c)), _) => {
                                if last_gathered_col != Some(*c) {
                                    let col = &table.cols[*c];
                                    vals.clear();
                                    vals.extend(chunk.iter().map(|&r| col[r as usize]));
                                    last_gathered_col = Some(*c);
                                }
                                Batch {
                                    table,
                                    arg: Arg::Column(&vals),
                                    rows: None,
                                    weights: None,
                                    base: 0,
                                }
                            }
                            (Source::Column(None), _) => Batch {
                                table,
                                arg: Arg::Unbound,
                                rows: None,
                                weights: None,
                                base: 0,
                            },
                            (Source::Star | Source::Rows, _) => Batch {
                                table: if agg_list[a].distinct {
                                    chunk_table.as_ref().expect("gathered chunk table")
                                } else {
                                    table
                                },
                                arg: Arg::Star,
                                rows: None,
                                weights: None,
                                base: 0,
                            },
                            (Source::Expr(_), None) => unreachable!("a computed argument"),
                        };
                        let old_gb = local.accs[a].group_bytes();
                        let mut acc = std::mem::replace(&mut local.accs[a], Box::new(NoopAcc));
                        let mut retain = |delta| local.record_growth(a, delta);
                        let mut budget = BatchBudget::Retain(&mut retain);
                        let add_res = acc.add_batch(ctx, &batch, &slots, &mut budget);
                        local.accs[a] = acc;
                        local.finish_acc_update(a, old_gb, nk);
                        add_res.map_err(|e| WorkerErr::from_error(e, &abort))?;
                    }
                }
            }
            Ok(local)
        })
        .collect();

    // Drop radix buckets and their charge before assembling the output table.
    drop(worker_buckets);
    drop(radix_charge);

    let mut parts: Vec<LocalState> = Vec::with_capacity(parts_count);
    let mut saw_memory = false;
    for res in part_results {
        match res {
            Ok(state) => parts.push(state),
            Err(WorkerErr::Real(e)) => return Err(e),
            Err(WorkerErr::Memory) => saw_memory = true,
            Err(WorkerErr::TooManyGroups | WorkerErr::Aborted) => {}
        }
    }
    if saw_memory {
        return Ok(None);
    }

    // Drop dead per-partition hash indexes and release RETAIN_STEP reservation slack
    // before admitting assembly buffers and running infallible `finish()` interning.
    for part in &mut parts {
        part.release_index();
        part.shrink_charge(
            (part.groups as u64)
                .saturating_mul(nk as u64 * 8 + 4 + part.acc_group_bytes)
                .saturating_add(part.total_growth()),
        );
    }

    // Pass 3: deterministic assembly in exact first-appearance order.
    let total_groups: usize = parts.iter().map(|p| p.groups).sum();
    ctx.check()?;
    ctx.check_rows(total_groups)?;
    if eager {
        ctx.check_output_rows(total_groups)?;
    }
    if total_groups == 0 {
        *expr_buf = None;
        return Ok(Some(Table::new(vars.to_vec())));
    }

    // Charge `order_map` BEFORE checking the combined output + finish-interning peak,
    // so any memory refusal falls back cleanly to sequential before committing to
    // infallible `acc.finish()` interning (preventing a sticky `ctx.memory_failure`).
    let _order_charge = match ctx.charge(total_groups as u64 * 12 + 64) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    if eager && let Err(e) = ctx.check_output(total_groups, width) {
        if is_memory_budget_error(&e) {
            return Ok(None);
        }
        return Err(e);
    }
    let mut finish_memory = FinishMemory::default();
    for part in &parts {
        for acc in &part.accs {
            ctx.check()?;
            finish_memory.add_serial(acc.finish_memory(ctx)?);
        }
    }
    let assembly_peak = (if eager {
        table_bytes(total_groups, width)
    } else {
        0
    })
    .saturating_add(finish_memory.retained)
    .saturating_add(finish_memory.scratch);
    if assembly_peak > 0 {
        match ctx.charge(assembly_peak) {
            Ok(probe) => drop(probe),
            Err(e) if is_memory_budget_error(&e) => return Ok(None),
            Err(e) => return Err(e),
        }
    }

    // Committed to Pass 3: drop expression scratch before allocating output or interning.
    *expr_buf = None;

    let mut order_map: Vec<(u32, u16, u32)> = Vec::with_capacity(total_groups);
    let mut written = 0usize;
    for (p_idx, part) in parts.iter_mut().enumerate() {
        for (g, first_row) in std::mem::take(&mut part.first_row).into_iter().enumerate() {
            if written.is_multiple_of(1024) {
                ctx.check()?;
            }
            order_map.push((first_row, p_idx as u16, g as u32));
            written += 1;
        }
    }
    #[cfg(test)]
    slot_test_hook::observe(ctx, ASSEMBLING, total_groups, 0);
    sort_order_map(ctx, &mut order_map, (len - 1) as u32)?;

    let mut out = Table::new(vars.to_vec());
    for col in &mut out.cols {
        col.reserve_exact(total_groups);
    }
    for k in 0..nk {
        for (i, &(_, p, g)) in order_map.iter().enumerate() {
            if i.is_multiple_of(4_096) {
                ctx.check()?;
            }
            out.cols[k].push(parts[p as usize].order[g as usize * nk + k]);
        }
    }
    for part in &mut parts {
        part.order = Vec::new();
        part.shrink_charge(
            (part.groups as u64)
                .saturating_mul(part.acc_group_bytes)
                .saturating_add(part.total_growth()),
        );
    }
    for a in 0..agg_list.len() {
        ctx.check()?;
        for (i, &(_, p, g)) in order_map.iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            let id = parts[p as usize].accs[a].finish(ctx, g as usize)?;
            out.cols[nk + a].push(id);
        }
    }
    ctx.check()?;
    out.len = total_groups;
    Ok(Some(out))
}

#[cfg(test)]
pub(crate) fn range_split_hits_too_many_groups(
    ctx: &Ctx,
    table: &Table,
    keys: &[VarId],
    aggs: &[(VarId, Agg)],
    workers: usize,
) -> Result<bool> {
    let mut vars = keys.to_vec();
    vars.extend(aggs.iter().map(|(v, _)| *v));
    let agg_list: Vec<Agg> = aggs.iter().map(|(_, a)| a.clone()).collect();
    let key_cols: Vec<Option<usize>> = keys
        .iter()
        .map(|k| table.vars.iter().position(|v| v == k))
        .collect();
    let sources = sources_of(&agg_list, &table.vars);
    let computed: Vec<Option<Vec<Id>>> = vec![None; sources.len()];
    let mut expr_buf: ExprScratch<'_> = Some((computed, None));
    let probe_accs = accumulators(ctx, &agg_list, false, false);
    let per_group = group_bytes_per_entry(keys.len(), &probe_accs);
    let acc_group_bytes: u64 = probe_accs.iter().map(|a| a.group_bytes()).sum();
    drop(probe_accs);
    Ok(matches!(
        run_range_split(
            ctx,
            table,
            &key_cols,
            &agg_list,
            &sources,
            &mut expr_buf,
            &vars,
            false,
            true,
            per_group,
            acc_group_bytes,
            workers,
        )?,
        RangeOutcome::TooManyGroups
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::expr::Expr;
    use crate::sparql::value::Value;
    use crate::store::{Store, StoreOptions};
    use spargebra::algebra::AggregateFunction;

    #[test]
    fn hash_average_assembly_reuses_division_scratch() {
        const GROUPS: usize = 8_192;
        let mut ctx = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        let decimal = ctx.intern_value(&Value::Decimal(1_i64.into()));
        let one = Id::from_i64(1).unwrap();
        let zero = Id::from_i64(0).unwrap();
        let mut table = Table::new(vec![0, 1]);
        for g in 0..GROUPS {
            let key = Id::from_i64(g as i64).unwrap();
            let value = if g % 2 == 0 { decimal } else { one };
            table.push_row(&[key, value]);
            table.push_row(&[key, zero]);
            table.push_row(&[key, zero]);
        }
        let aggs = [Agg {
            func: AggregateFunction::Avg,
            expr: Some(Expr::Var(1)),
            distinct: false,
            fold: None,
            registered: None,
        }];
        let sources = sources_of(&aggs, &table.vars);
        let accs = accumulators(&ctx, &aggs, true, false);
        let per_group = group_bytes_per_entry(1, &accs);
        let acc_group_bytes = accs.iter().map(|acc| acc.group_bytes()).sum();
        drop(accs);
        let mut expr_buf = Some((vec![None], None));

        // This covers retained terms and one division at a time. Summing just the
        // per-group division scratch would need 8 MiB.
        ctx.mem_limit = 5 * 1024 * 1024;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let out = pool
            .install(|| {
                run_hash_partitioned(
                    &ctx,
                    &table,
                    &[Some(0)],
                    &aggs,
                    &sources,
                    &mut expr_buf,
                    &[0, 2],
                    true,
                    true,
                    per_group,
                    acc_group_bytes,
                    4,
                )
            })
            .unwrap()
            .expect("hash assembly should fit without a sequential fallback");
        assert_eq!(out.len, GROUPS);
        let avg = out.cols[1][0];
        let value = ctx.value(avg).unwrap();
        assert_eq!(
            value.lexical().unwrap().as_ref(),
            "0.333333333333333333333333"
        );
        for g in 0..GROUPS {
            assert_eq!(out.cols[0][g], table.cols[0][3 * g]);
            assert_eq!(out.cols[1][g], avg);
        }
    }

    #[test]
    fn hash_average_and_concat_probe_preserves_computed_arguments() {
        const GROUPS: usize = 128;
        const CHUNK_BYTES: usize = 128 * 1024;
        const REPEATS: usize = 16;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        // The 2 MiB concat fills its buffer exactly. Folding now retains
        // only the live text. At 5 MiB the extra key during interning
        // still cannot fit, while 7 MiB covers both phases.
        for (limit, fits) in [(5 * 1024 * 1024, false), (7 * 1024 * 1024, true)] {
            let mut ctx = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
            ctx.mem_limit = limit;
            let ctx = std::sync::Arc::new(ctx);
            ctx.attach_owner();
            let text = ctx.intern_value(&Value::Str("x".repeat(CHUNK_BYTES).into()));
            let empty = ctx.intern_value(&Value::Str("".into()));
            let one = Id::from_i64(1).unwrap();
            let zero = Id::from_i64(0).unwrap();
            let mut table = Table::new(vec![0, 1, 2]);
            for g in 0..GROUPS {
                let key = Id::from_i64(g as i64).unwrap();
                for value in [one, zero, zero] {
                    table.push_row(&[key, value, empty]);
                }
                if g == 0 {
                    for _ in 0..REPEATS {
                        table.push_row(&[key, zero, text]);
                    }
                }
            }
            let aggs = [
                Agg {
                    func: AggregateFunction::Avg,
                    expr: Some(Expr::Var(1)),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
                Agg {
                    func: AggregateFunction::GroupConcat {
                        separator: Some(String::new()),
                    },
                    expr: Some(Expr::Coalesce(vec![Expr::Var(2), Expr::Const(empty)])),
                    distinct: false,
                    fold: None,
                    registered: None,
                },
            ];
            let sources = sources_of(&aggs, &table.vars);
            let accs = accumulators(&ctx, &aggs, true, false);
            let per_group = group_bytes_per_entry(1, &accs);
            let acc_group_bytes = accs.iter().map(|acc| acc.group_bytes()).sum();
            drop(accs);
            let args_charge = ctx.charge(table_bytes(table.len, 1)).unwrap();
            let mut expr_buf = Some((vec![None, Some(table.cols[2].clone())], Some(args_charge)));

            let out = pool
                .install(|| {
                    run_hash_partitioned(
                        &ctx,
                        &table,
                        &[Some(0)],
                        &aggs,
                        &sources,
                        &mut expr_buf,
                        &[0, 3, 4],
                        true,
                        true,
                        per_group,
                        acc_group_bytes,
                        4,
                    )
                })
                .expect("the memory probe should decline assembly before finalization fails");
            assert_eq!(out.is_some(), fits);
            assert_eq!(expr_buf.is_none(), fits);
            if let Some(out) = out {
                assert_eq!(out.len, GROUPS);
                let concat = out.cols[2][0];
                assert_eq!(concat.tag(), crate::id::Tag::Local);
                assert_eq!(
                    ctx.with_local_key(concat.payload(), |key| key.len()),
                    Some(CHUNK_BYTES * REPEATS + 2)
                );
            }
        }
    }

    #[test]
    fn hbtable_next_backing_matches_hashbrown_allocations() {
        let ctx = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        let abort = AtomicBool::new(false);

        let mut single: HashTable<Id> = HashTable::new();
        let mut mem = PartMemory::new(&ctx, 0, false).unwrap();
        for i in 0..512i64 {
            let id = Id::from_i64(i).unwrap();
            let planned = hbtable_next_backing(&ctx, &single).unwrap();
            grow_hash_table_cancellable(&ctx, &abort, &mut single, &mut mem, |&x| {
                value_hash_single(x)
            })
            .unwrap_or_else(|_| panic!("unexpected growth failure at i={i}"));
            if let Some((_, expected_bytes)) = planned {
                assert_eq!(
                    single.allocation_size() as u64,
                    expected_bytes,
                    "Id HashTable allocation mismatch at i={i}"
                );
            }
            let h = value_hash_single(id);
            single.insert_unique(h, id, |&x| value_hash_single(x));
        }

        let mut grouped: HashTable<(u32, Id)> = HashTable::new();
        let mut mem = PartMemory::new(&ctx, 0, false).unwrap();
        for i in 0..512i64 {
            let entry = ((i % 7) as u32, Id::from_i64(i).unwrap());
            let planned = hbtable_next_backing(&ctx, &grouped).unwrap();
            grow_hash_table_cancellable(&ctx, &abort, &mut grouped, &mut mem, |&(s, v)| {
                value_hash_grouped(s, v)
            })
            .unwrap_or_else(|_| panic!("unexpected grouped growth failure at i={i}"));
            if let Some((_, expected_bytes)) = planned {
                assert_eq!(
                    grouped.allocation_size() as u64,
                    expected_bytes,
                    "(u32, Id) HashTable allocation mismatch at i={i}"
                );
            }
            let h = value_hash_grouped(entry.0, entry.1);
            grouped.insert_unique(h, entry, |&(s, v)| value_hash_grouped(s, v));
        }

        let mut star: HashTable<(u32, u64)> = HashTable::new();
        let mut mem = PartMemory::new(&ctx, 0, false).unwrap();
        for i in 0..512u32 {
            let h = mix64(u64::from(i));
            let planned = hbtable_next_backing(&ctx, &star).unwrap();
            grow_hash_table_cancellable(&ctx, &abort, &mut star, &mut mem, |&(_, eh)| eh)
                .unwrap_or_else(|_| panic!("unexpected star growth failure at i={i}"));
            if let Some((_, expected_bytes)) = planned {
                assert_eq!(
                    star.allocation_size() as u64,
                    expected_bytes,
                    "(u32, u64) HashTable allocation mismatch at i={i}"
                );
            }
            star.insert_unique(h, (i, h), |&(_, eh)| eh);
        }
    }

    #[test]
    fn dedup_rehash_admits_simultaneous_old_and_new_backing_single_and_overlapping() {
        use std::sync::{Arc, Barrier};

        // Determine exact old (256-bucket -> cap 224) and next (512-bucket) allocation sizes.
        let probe_ctx = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        let mut probe: HashTable<Id> = HashTable::with_capacity(224);
        for i in 0..224i64 {
            let id = Id::from_i64(i).unwrap();
            probe.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
        }
        let old_bytes = probe.allocation_size() as u64;
        let (_, next_bytes) = hbtable_next_backing(&probe_ctx, &probe)
            .unwrap()
            .expect("full 256-bucket table must grow");
        assert!(old_bytes > 0 && next_bytes > old_bytes);
        let base_bytes = size_of::<ValuePartState>() as u64 + 8;

        // 1. Single partition: budget fits post-growth (`base + next_bytes`) and even
        // `base + old + next - 1`, but NOT simultaneous `base + old + next`.
        {
            let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
            raw.mem_limit = base_bytes + old_bytes + next_bytes - 1;
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            let abort = AtomicBool::new(false);
            let mut mem = PartMemory::new(&ctx, base_bytes, true).unwrap();
            let mut set: HashTable<Id> = HashTable::new();
            for i in 0..224i64 {
                grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                    value_hash_single(x)
                })
                .unwrap_or_else(|_| panic!("must fit up to 224 entries (i={i})"));
                let id = Id::from_i64(i).unwrap();
                set.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
            }
            assert_eq!(set.allocation_size() as u64, old_bytes);
            assert_eq!(ctx.live_bytes(), base_bytes + old_bytes);

            let res = grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                value_hash_single(x)
            });
            assert!(
                matches!(res, Err(WorkerErr::Memory)),
                "rehash must refuse when budget fits post-growth but not old + new"
            );
            assert_eq!(
                set.allocation_size() as u64,
                old_bytes,
                "table must remain un-resized on refusal"
            );
            assert_eq!(ctx.live_bytes(), base_bytes + old_bytes);
            assert!(ctx.mem_peak() <= ctx.mem_limit);
            drop(set);
            drop(mem);
            assert_eq!(ctx.live_bytes(), 0);
        }

        // 2. Single partition: exact `base + old + next` succeeds, peaks at `base + old + next`,
        // and releases `old_bytes` once rehash completes.
        {
            let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
            raw.mem_limit = base_bytes + old_bytes + next_bytes;
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            let abort = AtomicBool::new(false);
            let mut mem = PartMemory::new(&ctx, base_bytes, true).unwrap();
            let mut set: HashTable<Id> = HashTable::new();
            for i in 0..224i64 {
                grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                    value_hash_single(x)
                })
                .unwrap_or_else(|_| panic!("must fit up to 224 entries (i={i})"));
                let id = Id::from_i64(i).unwrap();
                set.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
            }
            grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                value_hash_single(x)
            })
            .unwrap_or_else(|_| panic!("exact old + new budget must succeed"));
            assert_eq!(set.allocation_size() as u64, next_bytes);
            assert_eq!(ctx.mem_peak(), base_bytes + old_bytes + next_bytes);
            assert_eq!(
                ctx.live_bytes(),
                base_bytes + next_bytes,
                "old backing charge must be released after rehash"
            );
            drop(set);
            drop(mem);
            assert_eq!(ctx.live_bytes(), 0);
        }

        // 3. Overlapping growth across 4 concurrent partitions:
        //    (a) Budget `4 * (base + next) + old - 1` fits all 4 post-growth tables (and
        //        almost one old backing), so regardless of thread scheduling the final
        //        overlapping rehash cannot fit and must refuse cleanly.
        //    (b) Budget `4 * (base + old + next)` with all 4 partitions synchronized inside
        //        migration succeeds and peaks at exact simultaneous `4 * (base + old + next)`.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        for (limit, expect_ok) in [
            (4 * (base_bytes + next_bytes) + old_bytes - 1, false),
            (4 * (base_bytes + old_bytes + next_bytes), true),
        ] {
            let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
            raw.mem_limit = limit;
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            let mut parts: Vec<(HashTable<Id>, PartMemory)> = (0..4)
                .map(|p| {
                    let abort = AtomicBool::new(false);
                    let mut mem = PartMemory::new(&ctx, base_bytes, true).unwrap();
                    let mut set: HashTable<Id> = HashTable::new();
                    for i in 0..224i64 {
                        grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                            value_hash_single(x)
                        })
                        .unwrap_or_else(|_| panic!("init part {p} i={i}"));
                        let id = Id::from_i64((p as i64) * 1_000 + i).unwrap();
                        set.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
                    }
                    (set, mem)
                })
                .collect();
            let start_barrier = Barrier::new(4);
            let mid_barrier = Barrier::new(4);
            let abort = AtomicBool::new(false);
            let results: Vec<std::result::Result<(), WorkerErr>> = pool.install(|| {
                parts
                    .par_iter_mut()
                    .map(|(set, mem)| {
                        let first = AtomicBool::new(true);
                        start_barrier.wait();
                        grow_hash_table_cancellable(&ctx, &abort, set, mem, |&x| {
                            if expect_ok && first.swap(false, Ordering::Relaxed) {
                                // Hold all 4 replacement backings simultaneously while all 4 old
                                // backings remain live to assert the exact overlapping peak.
                                mid_barrier.wait();
                            }
                            value_hash_single(x)
                        })
                    })
                    .collect()
            });
            let all_ok = results.iter().all(Result::is_ok);
            let any_mem = results.iter().any(|r| matches!(r, Err(WorkerErr::Memory)));
            if expect_ok {
                assert!(all_ok, "exact overlapping old+new budget must succeed");
                assert_eq!(ctx.mem_peak(), 4 * (base_bytes + old_bytes + next_bytes));
                assert_eq!(ctx.live_bytes(), 4 * (base_bytes + next_bytes));
            } else {
                assert!(
                    any_mem && !all_ok,
                    "overlapping rehashes must refuse when budget fits post-growth but not old+new"
                );
            }
            assert!(ctx.mem_peak() <= ctx.mem_limit);
            drop(parts);
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    #[test]
    fn dedup_rehash_cancellation_mid_migration_stops_bounded_and_releases_credit() {
        use std::sync::{Arc, Barrier};

        // 1. Single-partition deterministic mid-migration cancellation: fill to 3,584 entries
        // (4,096 buckets), trigger `ctx.cancel` on the 500th migrated entry, and verify
        // migration stops at the `REHASH_POLL_STEP` (1,024) boundary and releases all credit.
        let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw.mem_limit = 8 * 1024 * 1024;
        let cancel = Arc::new(AtomicBool::new(false));
        raw.cancel = cancel.clone();
        let ctx = Arc::new(raw);
        ctx.attach_owner();

        let base_bytes = size_of::<ValuePartState>() as u64 + 8;
        let abort = AtomicBool::new(false);
        let mut mem = PartMemory::new(&ctx, base_bytes, true).unwrap();
        let mut set: HashTable<Id> = HashTable::new();
        for i in 0..3_584i64 {
            grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
                value_hash_single(x)
            })
            .unwrap_or_else(|_| panic!("init i={i}"));
            let id = Id::from_i64(i).unwrap();
            set.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
        }
        assert_eq!(set.len(), set.capacity());
        assert!(ctx.live_bytes() > base_bytes);

        let migrated = AtomicUsize::new(0);
        let res = grow_hash_table_cancellable(&ctx, &abort, &mut set, &mut mem, |&x| {
            let n = migrated.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 500 {
                cancel.store(true, Ordering::Release);
            }
            value_hash_single(x)
        });
        assert!(
            matches!(res, Err(WorkerErr::Real(Error::Cancelled))),
            "expected Cancelled from mid-migration poll"
        );
        assert!(abort.load(Ordering::Relaxed));
        assert_eq!(
            migrated.load(Ordering::Relaxed),
            REHASH_POLL_STEP,
            "migration must stop at the first REHASH_POLL_STEP boundary after cancellation"
        );
        drop(set);
        drop(mem);
        assert_eq!(
            ctx.live_bytes(),
            0,
            "all worker and rehash credit must be released after cancellation"
        );

        // 2. Peer-abort across parallel partitions mid-migration: synchronize both workers
        // inside migration so worker 1 is guaranteed to be in flight when worker 0 cancels
        // and publishes `abort2`, then verify worker 1 stops on `abort2` with bounded work
        // and both workers release 100% of their credit.
        let mut raw0 = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw0.mem_limit = 16 * 1024 * 1024;
        let cancel0 = Arc::new(AtomicBool::new(false));
        raw0.cancel = cancel0.clone();
        let ctx0 = Arc::new(raw0);
        ctx0.attach_owner();

        let mut raw1 = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw1.mem_limit = 16 * 1024 * 1024;
        let ctx1 = Arc::new(raw1);
        ctx1.attach_owner();

        let init_part = |c: &Arc<Ctx>, offset: i64| {
            let a = AtomicBool::new(false);
            let mut m = PartMemory::new(c, base_bytes, true).unwrap();
            let mut s: HashTable<Id> = HashTable::new();
            for i in 0..3_584i64 {
                grow_hash_table_cancellable(c, &a, &mut s, &mut m, |&x| value_hash_single(x))
                    .unwrap_or_else(|_| panic!("init offset={offset} i={i}"));
                let id = Id::from_i64(offset + i).unwrap();
                s.insert_unique(value_hash_single(id), id, |&x| value_hash_single(x));
            }
            (s, m)
        };
        let (mut set0, mut mem0) = init_part(&ctx0, 0);
        let (mut set1, mut mem1) = init_part(&ctx1, 10_000);

        let mid_barrier = Barrier::new(2);
        let after_p0_abort = Barrier::new(2);
        let abort2 = AtomicBool::new(false);
        let count0 = AtomicUsize::new(0);
        let count1 = AtomicUsize::new(0);

        let (res0, res1) = std::thread::scope(|scope| {
            let h0 = scope.spawn(|| {
                let res = grow_hash_table_cancellable(&ctx0, &abort2, &mut set0, &mut mem0, |&x| {
                    let n = count0.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 500 {
                        mid_barrier.wait();
                        cancel0.store(true, Ordering::Release);
                    }
                    value_hash_single(x)
                });
                after_p0_abort.wait();
                res
            });
            let h1 = scope.spawn(|| {
                grow_hash_table_cancellable(&ctx1, &abort2, &mut set1, &mut mem1, |&x| {
                    let n = count1.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 500 {
                        mid_barrier.wait();
                        after_p0_abort.wait();
                    }
                    value_hash_single(x)
                })
            });
            (h0.join().unwrap(), h1.join().unwrap())
        });
        assert!(
            matches!(res0, Err(WorkerErr::Real(Error::Cancelled))),
            "worker 0 must report Cancelled"
        );
        assert!(
            matches!(res1, Err(WorkerErr::Aborted)),
            "worker 1 must stop via peer abort rather than completing"
        );
        assert_eq!(
            count0.load(Ordering::Relaxed),
            REHASH_POLL_STEP,
            "worker 0 must stop at the first REHASH_POLL_STEP boundary after cancel"
        );
        assert_eq!(
            count1.load(Ordering::Relaxed),
            REHASH_POLL_STEP,
            "worker 1 must stop at the first REHASH_POLL_STEP boundary after peer abort"
        );
        drop((set0, mem0, set1, mem1));
        assert_eq!(ctx0.live_bytes(), 0);
        assert_eq!(ctx1.live_bytes(), 0);
    }

    #[test]
    fn low_card_distinct_tight_budget_refuses_and_preserves_computed_arguments() {
        let mut ctx = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        let mut table = Table::new(vec![0]);
        for i in 0..20_000i64 {
            table.push_row(&[Id::from_i64(i % 2_000).unwrap()]);
        }
        let aggs = [
            Agg {
                func: AggregateFunction::Count,
                expr: Some(Expr::Var(0)),
                distinct: true,
                fold: None,
                registered: None,
            },
            Agg {
                func: AggregateFunction::Sum,
                expr: Some(Expr::Coalesce(vec![
                    Expr::Var(0),
                    Expr::Const(Id::from_i64(0).unwrap()),
                ])),
                distinct: true,
                fold: None,
                registered: None,
            },
        ];
        let agg_kinds: Vec<ParAggKind> = aggs.iter().map(classify_agg).collect();
        let sources = sources_of(&aggs, &table.vars);
        let probe = accumulators(&ctx, &aggs, true, false);
        let per_group = group_bytes_per_entry(0, &probe);
        let acc_group_bytes: u64 = probe.iter().map(|a| a.group_bytes()).sum();
        drop(probe);

        // Tight budget that holds `expr_buf` (~160 KiB) but refuses the stripe scatter
        // buffer + partition states: must return MemoryFallback and keep `expr_buf` intact.
        let expr_bytes = table_bytes(table.len, 1);
        ctx.mem_limit = expr_bytes + 8 * 1024;
        let args_charge = ctx.charge(expr_bytes).unwrap();
        let mut expr_buf = Some((vec![None, Some(table.cols[0].clone())], Some(args_charge)));

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let outcome = pool
            .install(|| {
                run_low_card_distinct(
                    &ctx,
                    &table,
                    &[],
                    &aggs,
                    &agg_kinds,
                    &sources,
                    &mut expr_buf,
                    &[1, 2],
                    true,
                    true,
                    per_group,
                    acc_group_bytes,
                    4,
                )
            })
            .expect("memory refusal must return MemoryFallback rather than a hard error");
        assert!(
            matches!(outcome, RangeOutcome::MemoryFallback { .. }),
            "expected MemoryFallback under tight budget"
        );
        assert!(
            expr_buf.is_some(),
            "expr_buf must stay intact for sequential fallback without re-evaluating expressions"
        );
        assert!(ctx.mem_peak() <= ctx.mem_limit);
    }

    #[test]
    fn sharded_dedup_table_bounds_subtable_size_splits_exactly_and_cancels_bounded() {
        use std::sync::Arc;

        // 1. Inserting past `DEDUP_SHARD_MAX_CAP` (57,344) splits into 2 bounded sub-tables,
        // never allocating any sub-table past `DEDUP_SHARD_MAX_BUCKETS`, keeps exact
        // `PartMemory` accounting, preserves every entry, and releases 100% of credit.
        let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw.mem_limit = 64 * 1024 * 1024;
        let ctx = Arc::new(raw);
        ctx.attach_owner();

        let base_bytes = 64u64;
        let abort = AtomicBool::new(false);
        let mut mem = PartMemory::new(&ctx, base_bytes, true).unwrap();
        let mut table: ShardedDedupTable<Id> = ShardedDedupTable::new();
        let total = DEDUP_SHARD_MAX_CAP + 4_000;
        for i in 0..total as i64 {
            let id = Id::from_i64(i).unwrap();
            let h = value_hash_single(id);
            table
                .insert_unique(&ctx, &abort, &mut mem, h, id, |&x| value_hash_single(x))
                .unwrap_or_else(|_| panic!("insert i={i}"));
        }
        assert_eq!(
            table.shards.len(),
            2,
            "exceeding DEDUP_SHARD_MAX_CAP must split the directory into 2 shards"
        );
        for (idx, shard) in table.shards.iter().enumerate() {
            assert!(
                shard.capacity() <= DEDUP_SHARD_MAX_CAP,
                "shard {idx} capacity {} must stay bounded by DEDUP_SHARD_MAX_CAP ({DEDUP_SHARD_MAX_CAP})",
                shard.capacity()
            );
        }
        assert_eq!(
            mem.bytes,
            base_bytes + table.total_backing_bytes(),
            "PartMemory must match exact directory Vec + all sub-table allocations after split"
        );
        for i in 0..total as i64 {
            let id = Id::from_i64(i).unwrap();
            let h = value_hash_single(id);
            assert!(
                table.find(h, |&x| x == id).is_some(),
                "missing entry i={i} after shard split"
            );
        }
        drop(table);
        drop(mem);
        assert_eq!(ctx.live_bytes(), 0);

        // 2. Cancelling mid-split inside `double_shards` stops at the first REHASH_POLL_STEP
        // boundary and releases 100% of directory, split-pair, and old-shard credit.
        let mut raw2 = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw2.mem_limit = 64 * 1024 * 1024;
        let cancel = Arc::new(AtomicBool::new(false));
        raw2.cancel = cancel.clone();
        let ctx2 = Arc::new(raw2);
        ctx2.attach_owner();

        let abort2 = AtomicBool::new(false);
        let mut mem2 = PartMemory::new(&ctx2, base_bytes, true).unwrap();
        let mut table2: ShardedDedupTable<Id> = ShardedDedupTable::new();
        for i in 0..DEDUP_SHARD_MAX_CAP as i64 {
            let id = Id::from_i64(i).unwrap();
            let h = value_hash_single(id);
            table2
                .insert_unique(&ctx2, &abort2, &mut mem2, h, id, |&x| value_hash_single(x))
                .unwrap_or_else(|_| panic!("fill i={i}"));
        }
        assert_eq!(table2.shards.len(), 1);
        assert_eq!(table2.shards[0].len(), DEDUP_SHARD_MAX_CAP);

        let migrated = AtomicUsize::new(0);
        let trigger_id = Id::from_i64(DEDUP_SHARD_MAX_CAP as i64).unwrap();
        let trigger_h = value_hash_single(trigger_id);
        let res = table2.insert_unique(&ctx2, &abort2, &mut mem2, trigger_h, trigger_id, |&x| {
            let n = migrated.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 500 {
                cancel.store(true, Ordering::Release);
            }
            value_hash_single(x)
        });
        assert!(
            matches!(res, Err(WorkerErr::Real(Error::Cancelled))),
            "expected Cancelled during mid-split migration"
        );
        assert_eq!(
            migrated.load(Ordering::Relaxed),
            REHASH_POLL_STEP,
            "mid-split cancellation must stop at the first REHASH_POLL_STEP boundary"
        );
        drop(table2);
        drop(mem2);
        assert_eq!(ctx2.live_bytes(), 0);

        // 3. Two consecutive splits with an empty child (all entries share bit 16 == 0,
        // split on bit 17): verifies empty children hold 0 backing bytes and exact
        // `PartMemory` == live query ledger credit holds after BOTH splits before teardown.
        let mut raw3 = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw3.mem_limit = 64 * 1024 * 1024;
        let ctx3 = Arc::new(raw3);
        ctx3.attach_owner();

        let abort3 = AtomicBool::new(false);
        let mut mem3 = PartMemory::new(&ctx3, base_bytes, true).unwrap();
        let mut table3: ShardedDedupTable<Id> = ShardedDedupTable::new();
        // Force bit 16 (first split bit) to 0 while keeping bit 17 (second split bit)
        // balanced across entries so split #1 leaves shard 1 empty and split #2 divides
        // shard 0 across shards 0 and 2 while discarding empty shard 1.
        let skew_bit16_hash = |&x: &Id| value_hash_single(x) & !(1u64 << DEDUP_SHARD_HASH_SHIFT);
        for i in 0..DEDUP_SHARD_MAX_CAP as i64 {
            let id = Id::from_i64(i).unwrap();
            let h = skew_bit16_hash(&id);
            table3
                .insert_unique(&ctx3, &abort3, &mut mem3, h, id, skew_bit16_hash)
                .unwrap_or_else(|_| panic!("skew fill i={i}"));
        }
        assert_eq!(table3.shards.len(), 1);
        // Trigger split #1 (1 -> 2, shard 1 empty) and split #2 (2 -> 4, shard 0 splits into
        // shards 0 and 2 while empty shards 1 and 3 stay unallocated).
        let extra_id = Id::from_i64(DEDUP_SHARD_MAX_CAP as i64).unwrap();
        let extra_h = skew_bit16_hash(&extra_id);
        table3
            .insert_unique(
                &ctx3,
                &abort3,
                &mut mem3,
                extra_h,
                extra_id,
                skew_bit16_hash,
            )
            .unwrap_or_else(|_| panic!("two-split insert failed"));
        assert_eq!(
            table3.shards.len(),
            4,
            "all bit-16==0 entries must split 1 -> 2 (empty child) -> 4"
        );
        assert_eq!(table3.shards[1].allocation_size(), 0);
        assert_eq!(table3.shards[3].allocation_size(), 0);
        for (idx, shard) in table3.shards.iter().enumerate() {
            assert!(
                shard.capacity() <= DEDUP_SHARD_MAX_CAP,
                "shard {idx} capacity {} exceeds DEDUP_SHARD_MAX_CAP",
                shard.capacity()
            );
        }
        assert_eq!(
            mem3.bytes,
            base_bytes + table3.total_backing_bytes(),
            "PartMemory must exactly match live directory + sub-table allocations after 2 splits"
        );
        assert_eq!(
            ctx3.live_bytes(),
            mem3.bytes,
            "live ledger credit must equal PartMemory after 2 splits with empty children (before teardown)"
        );
        drop(table3);
        drop(mem3);
        assert_eq!(ctx3.live_bytes(), 0);

        // 4. Directory ceiling with synthetic hash sharing all 16 shard bits (16..32):
        // must never grow any sub-table past `DEDUP_SHARD_MAX_CAP`, must refuse cleanly
        // with `WorkerErr::Memory` (triggering sequential fallback), and must leak 0 bytes.
        let mut raw4 = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw4.mem_limit = 64 * 1024 * 1024;
        let ctx4 = Arc::new(raw4);
        ctx4.attach_owner();

        let abort4 = AtomicBool::new(false);
        let mut mem4 = PartMemory::new(&ctx4, base_bytes, true).unwrap();
        let mut table4: ShardedDedupTable<Id> = ShardedDedupTable::new();
        let all_shard_bits_zero =
            |&x: &Id| value_hash_single(x) & !(0xFFFFu64 << DEDUP_SHARD_HASH_SHIFT);
        for i in 0..DEDUP_SHARD_MAX_CAP as i64 {
            let id = Id::from_i64(i).unwrap();
            let h = all_shard_bits_zero(&id);
            table4
                .insert_unique(&ctx4, &abort4, &mut mem4, h, id, all_shard_bits_zero)
                .unwrap_or_else(|_| panic!("ceiling fill i={i}"));
        }
        let overflow_id = Id::from_i64(DEDUP_SHARD_MAX_CAP as i64).unwrap();
        let overflow_h = all_shard_bits_zero(&overflow_id);
        let overflow_res = table4.insert_unique(
            &ctx4,
            &abort4,
            &mut mem4,
            overflow_h,
            overflow_id,
            all_shard_bits_zero,
        );
        assert!(
            matches!(overflow_res, Err(WorkerErr::Memory)),
            "full shard at directory ceiling must refuse via WorkerErr::Memory rather than exceeding DEDUP_SHARD_MAX_CAP"
        );
        assert!(abort4.load(Ordering::Relaxed));
        assert_eq!(table4.shards.len(), DEDUP_MAX_SHARDS);
        for shard in &table4.shards {
            assert!(shard.capacity() <= DEDUP_SHARD_MAX_CAP);
        }
        assert_eq!(mem4.bytes, base_bytes + table4.total_backing_bytes());
        assert_eq!(ctx4.live_bytes(), mem4.bytes);
        drop(table4);
        drop(mem4);
        assert_eq!(ctx4.live_bytes(), 0);
    }

    #[test]
    fn low_card_distinct_slot_admission_refuses_deterministically_before_first_chunk() {
        use std::sync::Arc;

        // Budget of 192 KiB is strictly below a single worker's full-chunk `slots` buffer
        // (`CHUNK_ROWS * 4 = 256 KiB`), so refusal in Phase 1 slot admission is 100%
        // deterministic regardless of Rayon thread scheduling, zero Phase 1/3 chunks run,
        // and zero live bytes leak.
        let mut raw = Ctx::new(Store::in_memory(StoreOptions::default()).snapshot());
        raw.mem_limit = 192 * 1024;
        let ctx = Arc::new(raw);
        ctx.attach_owner();

        let observed_chunks = Arc::new(AtomicUsize::new(0));
        let observed_cb = Arc::clone(&observed_chunks);
        let _obs = observe_low_card_distinct_slot_chunks(&ctx, move |_, _, _, _| {
            observed_cb.fetch_add(1, Ordering::Relaxed);
        });

        let n = 2 * (CHUNK_ROWS + 512);
        let mut table = Table::new(vec![0, 1]);
        for i in 0..n as i64 {
            table.push_row(&[Id::from_i64(i % 8).unwrap(), Id::from_i64(i % 64).unwrap()]);
        }
        let aggs = [
            Agg {
                func: AggregateFunction::Sum,
                expr: Some(Expr::Var(1)),
                distinct: false,
                fold: None,
                registered: None,
            },
            Agg {
                func: AggregateFunction::Count,
                expr: Some(Expr::Var(1)),
                distinct: true,
                fold: None,
                registered: None,
            },
        ];
        let agg_kinds: Vec<ParAggKind> = aggs.iter().map(classify_agg).collect();
        let sources = sources_of(&aggs, &table.vars);
        let probe = accumulators(&ctx, &aggs, true, false);
        let per_group = group_bytes_per_entry(1, &probe);
        let acc_group_bytes: u64 = probe.iter().map(|a| a.group_bytes()).sum();
        drop(probe);

        let mut expr_buf: ExprScratch<'_> = Some((vec![None, None], None));
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let outcome = pool
            .install(|| {
                run_low_card_distinct(
                    &ctx,
                    &table,
                    &[Some(0)],
                    &aggs,
                    &agg_kinds,
                    &sources,
                    &mut expr_buf,
                    &[0, 2, 3],
                    true,
                    true,
                    per_group,
                    acc_group_bytes,
                    2,
                )
            })
            .expect("slot admission refusal must return MemoryFallback");
        drop(_obs);
        assert!(
            matches!(
                outcome,
                RangeOutcome::MemoryFallback {
                    during_merge: false
                }
            ),
            "budget below one CHUNK_ROWS slot buffer must refuse in Phase 1 slot admission"
        );
        assert_eq!(
            observed_chunks.load(Ordering::Relaxed),
            0,
            "refusal must occur during Phase 1 slot admission before any chunk executes"
        );
        assert!(ctx.mem_peak() <= ctx.mem_limit);
        assert_eq!(ctx.live_bytes(), 0);
    }
}
