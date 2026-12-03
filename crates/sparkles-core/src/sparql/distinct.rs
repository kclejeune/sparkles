//! Zero-allocation flat and parallel radix-partitioned `DISTINCT` over columnar [`Table`]s.
//!
//! Eager `DISTINCT` deduplicates input rows while keeping each distinct key's first
//! occurrence in input order, preserving `Table::sorted` and supporting numbered `DISTINCT`
//! below `ORDER BY`.
//!
//! Key storage avoids per-row `Vec<Id>` heap allocations:
//! - Width 0 keeps at most the first row.
//! - Widths 1–4 store inline `Copy` keys (`Id`, `[Id; 2]`, `[Id; 3]`, `[Id; 4]`) in a
//!   `hashbrown::HashTable` with precomputed 64-bit hashes.
//! - Widths 5+ store unique keys contiguously in a flat `Vec<Id>` arena indexed by 4-byte
//!   `u32` slot numbers in `hashbrown::HashTable<u32>`.
//! - Fully sorted inputs deduplicate in a single linear pass with no hash table; inputs
//!   sorted on a leading key column deduplicate one run at a time.
//! - Large unsorted inputs (`>= PAR_DISTINCT_THRESHOLD` rows on multi-threaded pools) use
//!   either a low-cardinality parallel chunk dedup or a 2-pass cache-resident parallel
//!   radix-partitioned dedup followed by in-place parallel MSD radix sort of kept indices.
//!
//! All scratch and hash-table memory is admitted against [`Ctx`] via [`Charge`] before
//! allocation. On a memory-budget refusal with query spill enabled and reorderable input,
//! execution falls back to the spilling cursor `DISTINCT` operator.

use super::ctx::{Charge, Ctx};
use super::exec::{PAR_MIN_LEN, PAR_THRESHOLD, values_leaf};
use super::join::hash;
use super::plan::Node;
use super::table::Table;
use crate::error::{Error, Result};
use crate::id::Id;
use hashbrown::HashTable;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Minimum row count to enter parallel deduplication.
const PAR_DISTINCT_THRESHOLD: usize = 65_536;

/// Target rows per radix partition so each partition's hash table stays L2-resident.
const RADIX_PART_ROWS: usize = 8_192;

/// Bounds on the power-of-two radix partition count (bits 32..43 of the mixed hash).
const MIN_RADIX_PARTS: usize = 16;
const MAX_RADIX_PARTS: usize = 2_048;

/// Sample size used to detect very low cardinality before committing to radix scatter.
const SAMPLE_ROWS: usize = 256;

/// Maximum distinct keys in the sample to attempt parallel chunk-local deduplication.
const LOW_CARD_SAMPLE_LIMIT: usize = 64;

/// Maximum distinct keys per chunk in the low-cardinality path before aborting to radix.
const LOW_CARD_CHUNK_CAP: usize = 2_048;

/// Chunk size for parallel histogram + scatter passes (65,536 rows -> 128 KiB `u16` part buffer).
const PAR_CHUNK_ROWS: usize = 65_536;

/// Cancellation poll stride in inner loops.
const CHECK_STRIDE: usize = 4_096;

#[inline]
fn is_memory_budget_error(err: &Error) -> bool {
    matches!(
        err,
        Error::BudgetExceeded(b)
            if matches!(b.kind, crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory)
    )
}

#[inline]
fn alloc_err() -> Error {
    Error::invalid("a DISTINCT operator could not allocate its state")
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_1(a: Id) -> u64 {
    mix64(a.0)
}

#[inline]
fn hash_2(k: [Id; 2]) -> u64 {
    mix64(k[0].0 ^ mix64(k[1].0))
}

#[inline]
fn hash_3(k: [Id; 3]) -> u64 {
    mix64(k[0].0 ^ mix64(k[1].0 ^ mix64(k[2].0)))
}

#[inline]
fn hash_4(k: [Id; 4]) -> u64 {
    mix64(k[0].0 ^ mix64(k[1].0 ^ mix64(k[2].0 ^ mix64(k[3].0))))
}

#[inline]
fn hash_slice(ids: &[Id]) -> u64 {
    let mut h = 0u64;
    for &id in ids {
        h = mix64(h ^ id.0);
    }
    h
}

#[inline]
fn hash_wide_row(cols: &[Vec<Id>], row: usize) -> u64 {
    let mut h = 0u64;
    for col in cols {
        h = mix64(h ^ col[row].0);
    }
    h
}

/// Choose a radix partition from bits `32..43` of the mixed 64-bit hash.
///
/// Hashbrown uses low bits (`0..20`) for the bucket index and top 7 bits (`57..63`) for
/// SIMD H2 control tags; bits `32..43` are disjoint from both so per-partition tables keep
/// full H2 and bucket entropy without re-mixing.
#[inline]
fn part_of(h: u64, part_mask: usize) -> usize {
    ((h >> 32) as usize) & part_mask
}

/// Upper bound on bytes allocated by a `hashbrown::HashTable<T>` for `target` entries.
#[inline]
fn table_bound<T>(target: usize) -> u64 {
    let buckets = if target < 4 {
        4usize
    } else if target < 8 {
        8usize
    } else {
        (target.saturating_mul(8) / 7).next_power_of_two()
    };
    let entry = std::mem::size_of::<T>();
    (buckets as u64)
        .saturating_mul((entry + 1) as u64)
        .saturating_add(32)
}

/// Reserve room for one more entry in `table`, admitting the old + new allocations on
/// `charge` before growing and reconciling to the exact live size afterwards.
#[cold]
fn grow_table<T>(
    table: &mut HashTable<T>,
    charge: &Charge<'_>,
    other_bytes: u64,
    hasher: impl Fn(&T) -> u64,
) -> Result<()> {
    let old_bytes = table.allocation_size() as u64;
    let next_target = table.capacity().saturating_add(1).max(16);
    let new_bound = table_bound::<T>(next_target);
    charge.resize(
        other_bytes
            .saturating_add(old_bytes)
            .saturating_add(new_bound),
    )?;
    table.try_reserve(1, hasher).map_err(|_| alloc_err())?;
    let actual = table.allocation_size() as u64;
    charge.resize(other_bytes.saturating_add(actual))?;
    Ok(())
}

/// Reserve room for `more` elements in `vec`, admitting old + new capacity on `charge`
/// before growing and reconciling afterwards.
#[cold]
fn grow_vec<T>(vec: &mut Vec<T>, more: usize, charge: &Charge<'_>, other_bytes: u64) -> Result<()> {
    let elem = std::mem::size_of::<T>() as u64;
    let old_bytes = (vec.capacity() as u64).saturating_mul(elem);
    let need = vec.len().checked_add(more).ok_or_else(alloc_err)?;
    let target = need.max(vec.capacity().saturating_mul(2)).max(64);
    let try_grow = |vec: &mut Vec<T>, cap: usize| -> Result<()> {
        let new_bytes = (cap as u64).saturating_mul(elem);
        charge.resize(
            other_bytes
                .saturating_add(old_bytes)
                .saturating_add(new_bytes),
        )?;
        vec.try_reserve_exact(cap - vec.len())
            .map_err(|_| alloc_err())?;
        let actual = (vec.capacity() as u64).saturating_mul(elem);
        charge.resize(other_bytes.saturating_add(actual))?;
        Ok(())
    };
    match try_grow(vec, target) {
        Err(ref e) if target > need && is_memory_budget_error(e) => try_grow(vec, need),
        res => res,
    }
}

/// Result of in-memory deduplication: either every row was unique (enabling zero-copy
/// return) or the strictly ascending indices of kept rows.
enum Kept {
    All,
    Indices(Vec<u32>),
}

impl Kept {
    fn len(&self, total: usize) -> usize {
        match self {
            Self::All => total,
            Self::Indices(v) => v.len(),
        }
    }
}

/// The `DISTINCT` node `n` over `t`.
///
/// A numbered `DISTINCT` below an `ORDER BY` adds each kept row's 0-based first-occurrence
/// index in `t` as its final column. When in-memory deduplication hits a memory budget on
/// a spilling query whose order may change, execution falls back to the spilling cursor
/// `DISTINCT` operator.
pub(super) fn distinct_of(
    ctx: &Ctx,
    n: &Node,
    t: Table,
    note: &mut Option<String>,
) -> Result<Table> {
    let numbered = super::demand::numbered_distinct(n);
    if t.width() == 0 {
        return distinct_zero_width(ctx, n, t, numbered);
    }
    if t.is_empty() {
        return distinct_empty(n, t, numbered);
    }
    let can_spill = numbered
        || (t.sorted.is_empty() && !n.children.first().is_some_and(super::cursor::value_ordered));
    let kept = match distinct_rows_in_memory(ctx, &t) {
        Ok(k) => k,
        Err(error) if can_spill && hash::spills(ctx, &error) => {
            return spilled_distinct(ctx, n, t, note, error);
        }
        Err(error) => return Err(error),
    };
    materialize_distinct(ctx, n, t, kept, numbered)
}

fn distinct_zero_width(ctx: &Ctx, n: &Node, mut t: Table, numbered: bool) -> Result<Table> {
    t.len = t.len.min(1);
    if !numbered {
        return Ok(t);
    }
    let number = *n.vars.last().expect("a numbered DISTINCT's number");
    ctx.check_output(t.len, 1)?;
    let column = if t.len == 1 {
        vec![Id::from_i64(0).ok_or_else(|| Error::invalid("too many DISTINCT rows"))?]
    } else {
        Vec::new()
    };
    t.sorted.clear();
    t.vars.push(number);
    t.cols.push(column);
    Ok(t)
}

fn distinct_empty(n: &Node, mut t: Table, numbered: bool) -> Result<Table> {
    if !numbered {
        return Ok(t);
    }
    let number = *n.vars.last().expect("a numbered DISTINCT's number");
    t.sorted.clear();
    t.vars.push(number);
    t.cols.push(Vec::new());
    Ok(t)
}

fn materialize_distinct(
    ctx: &Ctx,
    n: &Node,
    mut t: Table,
    kept: Kept,
    numbered: bool,
) -> Result<Table> {
    let total = t.len();
    let out_len = kept.len(total);
    if !numbered {
        return match kept {
            Kept::All => Ok(t),
            Kept::Indices(idx) => {
                ctx.check_output(out_len, t.width())?;
                let sorted = t.sorted.clone();
                let mut out = take_rows_u32(&t, &idx);
                out.sorted = sorted;
                Ok(out)
            }
        };
    }
    let number = *n.vars.last().expect("a numbered DISTINCT's number");
    ctx.check_output(out_len, t.width() + 1)?;
    match kept {
        Kept::All => {
            let column: Vec<Id> = (0..total)
                .map(|i| {
                    Id::from_i64(i as i64).ok_or_else(|| Error::invalid("too many DISTINCT rows"))
                })
                .collect::<Result<_>>()?;
            t.sorted.clear();
            t.vars.push(number);
            t.cols.push(column);
            Ok(t)
        }
        Kept::Indices(idx) => {
            let column: Vec<Id> = idx
                .iter()
                .map(|&i| {
                    Id::from_i64(i as i64).ok_or_else(|| Error::invalid("too many DISTINCT rows"))
                })
                .collect::<Result<_>>()?;
            let mut out = take_rows_u32(&t, &idx);
            out.sorted.clear();
            out.vars.push(number);
            out.cols.push(column);
            Ok(out)
        }
    }
}

fn spilled_distinct(
    ctx: &Ctx,
    n: &Node,
    t: Table,
    note: &mut Option<String>,
    error: Error,
) -> Result<Table> {
    let Some(shared) = ctx.shared() else {
        return Err(error);
    };
    let mut node = Node::leaf(n.kind.clone(), n.vars.clone(), n.est, String::new());
    node.certain.clone_from(&n.certain);
    node.children = vec![values_leaf(t)];
    let mut out = Table::new(n.vars.clone());
    match super::cursor::spilled_join(&shared, node, &mut out) {
        Ok(()) => {}
        Err(Error::Unsupported(_)) => return Err(error),
        Err(other) => return Err(other),
    }
    let spilled = "[distinct did not fit: partitioned to disk]";
    *note = Some(match note.take() {
        Some(prev) => format!("{prev} {spilled}"),
        None => spilled.to_string(),
    });
    Ok(out)
}

fn take_rows_u32(t: &Table, idx: &[u32]) -> Table {
    let cols: Vec<Vec<Id>> = if idx.len() >= PAR_MIN_LEN && t.width() > 1 {
        t.cols
            .par_iter()
            .map(|c| idx.iter().map(|&i| c[i as usize]).collect())
            .collect()
    } else {
        t.cols
            .iter()
            .map(|c| idx.iter().map(|&i| c[i as usize]).collect())
            .collect()
    };
    Table {
        vars: t.vars.clone(),
        cols,
        len: idx.len(),
        sorted: Vec::new(),
    }
}

/// Deduplicate all rows of `t` in memory, returning the strictly ascending first-occurrence
/// indices (or [`Kept::All`] if all rows are distinct).
fn distinct_rows_in_memory(ctx: &Ctx, t: &Table) -> Result<Kept> {
    let n = t.len();
    if n <= 1 {
        return Ok(Kept::All);
    }
    if u32::try_from(n - 1).is_err() {
        return Err(Error::invalid("too many DISTINCT rows"));
    }
    // Fast path 1: input is sorted on every column -> equal rows are adjacent.
    if !t.sorted.is_empty() && t.vars.iter().all(|v| t.sorted.contains(v)) {
        return dedup_adjacent(ctx, t);
    }
    // Fast path 2: input is sorted on a leading column present in `t` -> equal rows lie
    // within a single contiguous run of that column.
    if let Some(seg_col) = t.sorted.first().and_then(|v| t.col_of(*v)) {
        return dedup_segmented(ctx, t, seg_col);
    }
    dedup_range(ctx, t, 0..n)
}

/// Linear-pass deduplication when `t` is sorted on all columns.
fn dedup_adjacent(ctx: &Ctx, t: &Table) -> Result<Kept> {
    let n = t.len();
    let charge = ctx.charge(0)?;
    let mut kept: Vec<u32> = Vec::new();
    let mut all_kept = true;
    for row in 1..n {
        if row.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        let differs = t.cols.iter().any(|c| c[row] != c[row - 1]);
        if all_kept {
            if !differs {
                all_kept = false;
                grow_vec(&mut kept, row, &charge, 0)?;
                kept.extend(0..row as u32);
            }
        } else if differs {
            if kept.len() == kept.capacity() {
                grow_vec(&mut kept, 1, &charge, 0)?;
            }
            kept.push(row as u32);
        }
    }
    ctx.check()?;
    if all_kept {
        Ok(Kept::All)
    } else {
        Ok(Kept::Indices(kept))
    }
}

/// Deduplicate input ordered on `seg_col` one run at a time.
fn dedup_segmented(ctx: &Ctx, t: &Table, seg_col: usize) -> Result<Kept> {
    let n = t.len();
    let col = &t.cols[seg_col];
    let charge = ctx.charge(0)?;
    let mut kept: Vec<u32> = Vec::new();
    let mut all_kept = true;
    let mut start = 0usize;
    while start < n {
        ctx.check()?;
        let val = col[start];
        let mut end = start + 1;
        while end < n && col[end] == val {
            end += 1;
        }
        let run_len = end - start;
        if run_len == 1 {
            if !all_kept {
                if kept.len() == kept.capacity() {
                    grow_vec(&mut kept, 1, &charge, 0)?;
                }
                kept.push(start as u32);
            }
        } else {
            let run_kept = dedup_range(ctx, t, start..end)?;
            match run_kept {
                Kept::All => {
                    if !all_kept {
                        if kept.capacity() - kept.len() < run_len {
                            grow_vec(&mut kept, run_len, &charge, 0)?;
                        }
                        kept.extend(start as u32..end as u32);
                    }
                }
                Kept::Indices(indices) => {
                    if all_kept {
                        all_kept = false;
                        grow_vec(&mut kept, start + indices.len(), &charge, 0)?;
                        kept.extend(0..start as u32);
                        kept.extend_from_slice(&indices);
                    } else {
                        if kept.capacity() - kept.len() < indices.len() {
                            grow_vec(&mut kept, indices.len(), &charge, 0)?;
                        }
                        kept.extend_from_slice(&indices);
                    }
                }
            }
        }
        start = end;
    }
    if all_kept {
        Ok(Kept::All)
    } else {
        Ok(Kept::Indices(kept))
    }
}

/// Deduplicate rows `range` of `t`, choosing parallel radix/chunk dedup for large ranges
/// on multi-threaded pools and sequential flat dedup otherwise.
fn dedup_range(ctx: &Ctx, t: &Table, range: std::ops::Range<usize>) -> Result<Kept> {
    let len = range.end - range.start;
    if len <= 1 {
        return Ok(Kept::All);
    }
    if len >= PAR_DISTINCT_THRESHOLD
        && rayon::current_num_threads() > 1
        && let Some(kept) = dedup_parallel(ctx, t, range.clone())?
    {
        return Ok(kept);
    }
    dedup_sequential(ctx, t, range)
}

// ------------------------------------------------------------------ sequential --

fn dedup_sequential(ctx: &Ctx, t: &Table, range: std::ops::Range<usize>) -> Result<Kept> {
    match t.width() {
        1 => {
            let c0 = &t.cols[0];
            dedup_seq_fixed(ctx, range, |r| c0[r], hash_1)
        }
        2 => {
            let (c0, c1) = (&t.cols[0], &t.cols[1]);
            dedup_seq_fixed(ctx, range, |r| [c0[r], c1[r]], hash_2)
        }
        3 => {
            let (c0, c1, c2) = (&t.cols[0], &t.cols[1], &t.cols[2]);
            dedup_seq_fixed(ctx, range, |r| [c0[r], c1[r], c2[r]], hash_3)
        }
        4 => {
            let (c0, c1, c2, c3) = (&t.cols[0], &t.cols[1], &t.cols[2], &t.cols[3]);
            dedup_seq_fixed(ctx, range, |r| [c0[r], c1[r], c2[r], c3[r]], hash_4)
        }
        _ => dedup_seq_wide(ctx, &t.cols, range),
    }
}

/// Zero-allocation sequential dedup for fixed-width inline `Copy` keys (`width` 1..=4).
fn dedup_seq_fixed<K: Copy + Eq>(
    ctx: &Ctx,
    range: std::ops::Range<usize>,
    key_of: impl Fn(usize) -> K,
    hash_of: impl Fn(K) -> u64,
) -> Result<Kept> {
    let charge = ctx.charge(0)?;
    let mut table: HashTable<K> = HashTable::new();
    let mut kept: Vec<u32> = Vec::new();
    let mut all_kept = true;
    let start = range.start;
    for row in range {
        if (row - start).is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        let k = key_of(row);
        let h = hash_of(k);
        if table.find(h, |&e| e == k).is_some() {
            if all_kept {
                all_kept = false;
                let prefix_len = row - start;
                let table_bytes = table.allocation_size() as u64;
                grow_vec(&mut kept, prefix_len, &charge, table_bytes)?;
                kept.extend(start as u32..row as u32);
            }
            continue;
        }
        if table.len() == table.capacity() {
            let kept_bytes = (kept.capacity() as u64).saturating_mul(4);
            grow_table(&mut table, &charge, kept_bytes, |&e| hash_of(e))?;
        }
        table.insert_unique(h, k, |&e| hash_of(e));
        if !all_kept {
            if kept.len() == kept.capacity() {
                let table_bytes = table.allocation_size() as u64;
                grow_vec(&mut kept, 1, &charge, table_bytes)?;
            }
            kept.push(row as u32);
        }
    }
    ctx.check()?;
    if all_kept {
        Ok(Kept::All)
    } else {
        Ok(Kept::Indices(kept))
    }
}

/// Zero-allocation sequential dedup for wide rows (`width >= 5`) using a flat contiguous
/// `Vec<Id>` key arena and a `HashTable<u32>` of arena slot indices.
fn dedup_seq_wide(ctx: &Ctx, cols: &[Vec<Id>], range: std::ops::Range<usize>) -> Result<Kept> {
    let width = cols.len();
    let charge = ctx.charge(0)?;
    let mut table: HashTable<u32> = HashTable::new();
    let mut arena: Vec<Id> = Vec::new();
    let mut kept: Vec<u32> = Vec::new();
    let mut key_buf: Vec<Id> = vec![Id::UNDEF; width];
    let mut all_kept = true;
    let start = range.start;

    for row in range {
        if (row - start).is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        for (dst, col) in key_buf.iter_mut().zip(cols) {
            *dst = col[row];
        }
        let h = hash_slice(&key_buf);
        let found = table
            .find(h, |&slot| {
                let off = slot as usize * width;
                arena[off..off + width] == key_buf[..]
            })
            .is_some();
        if found {
            if all_kept {
                all_kept = false;
                let prefix_len = row - start;
                let other = table.allocation_size() as u64 + (arena.capacity() as u64) * 8;
                grow_vec(&mut kept, prefix_len, &charge, other)?;
                kept.extend(start as u32..row as u32);
            }
            continue;
        }
        if table.len() == table.capacity() {
            let other = (arena.capacity() as u64) * 8 + (kept.capacity() as u64) * 4;
            grow_table(&mut table, &charge, other, |&slot| {
                let off = slot as usize * width;
                hash_slice(&arena[off..off + width])
            })?;
        }
        if arena.capacity() - arena.len() < width {
            let other = table.allocation_size() as u64 + (kept.capacity() as u64) * 4;
            grow_vec(&mut arena, width, &charge, other)?;
        }
        let slot = u32::try_from(table.len()).map_err(|_| alloc_err())?;
        arena.extend_from_slice(&key_buf);
        table.insert_unique(h, slot, |&s| {
            let off = s as usize * width;
            hash_slice(&arena[off..off + width])
        });
        if !all_kept {
            if kept.len() == kept.capacity() {
                let other = table.allocation_size() as u64 + (arena.capacity() as u64) * 8;
                grow_vec(&mut kept, 1, &charge, other)?;
            }
            kept.push(row as u32);
        }
    }
    ctx.check()?;
    if all_kept {
        Ok(Kept::All)
    } else {
        Ok(Kept::Indices(kept))
    }
}

// ------------------------------------------------------------------ parallel ----

/// Sample up to `SAMPLE_ROWS` evenly spaced rows in `range` to estimate distinct keys.
fn sample_distinct_count(t: &Table, range: std::ops::Range<usize>, limit: usize) -> usize {
    let len = range.end - range.start;
    let step = (len / SAMPLE_ROWS).max(1);
    let mut table: HashTable<usize> = HashTable::new();
    let mut row = range.start;
    while row < range.end {
        let h = hash_row(t, row);
        let found = table.find(h, |&r| rows_eq(t, r, row)).is_some();
        if !found {
            table.insert_unique(h, row, |&r| hash_row(t, r));
            if table.len() > limit {
                return table.len();
            }
        }
        row += step;
    }
    table.len()
}

#[inline]
fn hash_row(t: &Table, row: usize) -> u64 {
    match t.width() {
        1 => hash_1(t.cols[0][row]),
        2 => hash_2([t.cols[0][row], t.cols[1][row]]),
        3 => hash_3([t.cols[0][row], t.cols[1][row], t.cols[2][row]]),
        4 => hash_4([
            t.cols[0][row],
            t.cols[1][row],
            t.cols[2][row],
            t.cols[3][row],
        ]),
        _ => hash_wide_row(&t.cols, row),
    }
}

#[inline]
fn rows_eq(t: &Table, a: usize, b: usize) -> bool {
    t.cols.iter().all(|c| c[a] == c[b])
}

/// Parallel deduplication for `range`.
///
/// Returns `Ok(None)` if parallel scratch does not fit in the query's remaining memory
/// room so the caller falls back cleanly to incremental sequential deduplication (which
/// can still succeed on low-cardinality inputs or trigger spill cleanly).
fn dedup_parallel(ctx: &Ctx, t: &Table, range: std::ops::Range<usize>) -> Result<Option<Kept>> {
    let sample = sample_distinct_count(t, range.clone(), LOW_CARD_SAMPLE_LIMIT);
    if sample <= LOW_CARD_SAMPLE_LIMIT
        && let Some(kept) = dedup_parallel_low_card(ctx, t, range.clone())?
    {
        return Ok(Some(kept));
    }
    dedup_parallel_radix(ctx, t, range)
}

enum ChunkOutcome {
    Done(Vec<u32>),
    Overflow,
    Aborted,
    Err(Error),
}

/// Low-cardinality parallel path: each contiguous chunk deduplicates locally (capped at
/// `LOW_CARD_CHUNK_CAP` keys), then the small per-chunk winner lists are merged in chunk
/// order to preserve exact global first-occurrence indices.
fn dedup_parallel_low_card(
    ctx: &Ctx,
    t: &Table,
    range: std::ops::Range<usize>,
) -> Result<Option<Kept>> {
    let len = range.end - range.start;
    let threads = rayon::current_num_threads().max(1);
    let chunk_size = (len / (threads * 2)).clamp(8_192, PAR_CHUNK_ROWS);
    let num_chunks = len.div_ceil(chunk_size);
    let abort = AtomicBool::new(false);

    let outcomes: Vec<ChunkOutcome> = (0..num_chunks)
        .into_par_iter()
        .map(|c| {
            if abort.load(Ordering::Relaxed) {
                return ChunkOutcome::Aborted;
            }
            let c_start = range.start + c * chunk_size;
            let c_end = (c_start + chunk_size).min(range.end);
            match dedup_chunk_capped(ctx, t, c_start..c_end, &abort) {
                Ok(Some(rows)) => ChunkOutcome::Done(rows),
                Ok(None) => {
                    abort.store(true, Ordering::Relaxed);
                    ChunkOutcome::Overflow
                }
                Err(e) => {
                    abort.store(true, Ordering::Relaxed);
                    ChunkOutcome::Err(e)
                }
            }
        })
        .collect();

    let mut overflow = false;
    let mut mem_refused = false;
    let mut chunk_rows: Vec<Vec<u32>> = Vec::with_capacity(num_chunks);
    for outcome in outcomes {
        match outcome {
            ChunkOutcome::Done(v) => chunk_rows.push(v),
            ChunkOutcome::Overflow => overflow = true,
            ChunkOutcome::Aborted => {}
            ChunkOutcome::Err(e) if is_memory_budget_error(&e) => mem_refused = true,
            ChunkOutcome::Err(e) => return Err(e),
        }
    }
    ctx.check()?;
    if overflow || mem_refused {
        return Ok(None);
    }

    // Merge the small per-chunk distinct lists sequentially in ascending chunk order.
    let charge = ctx.charge(0)?;
    let mut table: HashTable<u32> = HashTable::new();
    let mut kept: Vec<u32> = Vec::new();
    for rows in chunk_rows {
        ctx.check()?;
        for row in rows {
            let r = row as usize;
            let h = hash_row(t, r);
            if table.find(h, |&e| rows_eq(t, e as usize, r)).is_some() {
                continue;
            }
            if table.len() == table.capacity() {
                let kept_bytes = (kept.capacity() as u64).saturating_mul(4);
                grow_table(&mut table, &charge, kept_bytes, |&e| {
                    hash_row(t, e as usize)
                })?;
            }
            table.insert_unique(h, row, |&e| hash_row(t, e as usize));
            if kept.len() == kept.capacity() {
                let tbl_bytes = table.allocation_size() as u64;
                grow_vec(&mut kept, 1, &charge, tbl_bytes)?;
            }
            kept.push(row);
        }
    }
    if kept.len() == len {
        Ok(Some(Kept::All))
    } else {
        Ok(Some(Kept::Indices(kept)))
    }
}

fn dedup_chunk_capped(
    ctx: &Ctx,
    t: &Table,
    range: std::ops::Range<usize>,
    abort: &AtomicBool,
) -> Result<Option<Vec<u32>>> {
    let charge = ctx.charge(0)?;
    let mut table: HashTable<u32> = HashTable::new();
    let mut kept: Vec<u32> = Vec::new();
    let start = range.start;
    for row in range {
        if (row - start).is_multiple_of(CHECK_STRIDE) {
            if abort.load(Ordering::Relaxed) {
                return Ok(None);
            }
            ctx.check()?;
        }
        let h = hash_row(t, row);
        if table.find(h, |&e| rows_eq(t, e as usize, row)).is_some() {
            continue;
        }
        if table.len() >= LOW_CARD_CHUNK_CAP {
            return Ok(None);
        }
        if table.len() == table.capacity() {
            let kept_bytes = (kept.capacity() as u64).saturating_mul(4);
            grow_table(&mut table, &charge, kept_bytes, |&e| {
                hash_row(t, e as usize)
            })?;
        }
        table.insert_unique(h, row as u32, |&e| hash_row(t, e as usize));
        if kept.len() == kept.capacity() {
            let tbl_bytes = table.allocation_size() as u64;
            grow_vec(&mut kept, 1, &charge, tbl_bytes)?;
        }
        kept.push(row as u32);
    }
    Ok(Some(kept))
}

/// Per-chunk radix-scattered row indices.
///
/// Within each partition slice `buf[offsets[p]..offsets[p + 1]]`, row indices are in
/// strictly ascending order. Across chunks `0..C`, chunk `c` contains strictly smaller
/// row indices than chunk `c + 1`. Therefore scanning chunks `0..C` for partition `p`
/// visits every row in partition `p` in exact global ascending input order.
struct ScatteredChunk {
    buf: Vec<u32>,
    offsets: Vec<u32>,
}

/// 2-pass cache-resident parallel radix-partitioned deduplication.
fn dedup_parallel_radix(
    ctx: &Ctx,
    t: &Table,
    range: std::ops::Range<usize>,
) -> Result<Option<Kept>> {
    let len = range.end - range.start;
    let num_parts = (len / RADIX_PART_ROWS)
        .next_power_of_two()
        .clamp(MIN_RADIX_PARTS, MAX_RADIX_PARTS);
    let part_mask = num_parts - 1;
    let threads = rayon::current_num_threads().max(1);
    let num_chunks = (len.div_ceil(PAR_CHUNK_ROWS)).max(threads * 2).min(128);
    let chunk_size = len.div_ceil(num_chunks);
    let actual_chunks = len.div_ceil(chunk_size);

    // Estimate the scatter buffer + offset arrays + transient per-worker u16 part buffers.
    let scatter_bytes = (len as u64)
        .saturating_mul(4)
        .saturating_add((actual_chunks as u64).saturating_mul((num_parts + 1) as u64 * 4));
    let transient_u16_bytes = (threads as u64).saturating_mul((chunk_size as u64) * 2);
    // Require enough headroom so parallel scatter + per-partition tables fit comfortably;
    // otherwise fall back to incremental sequential dedup (which can succeed on smaller
    // cardinalities or spill cleanly).
    let needed_headroom = scatter_bytes.saturating_add(transient_u16_bytes);
    if needed_headroom.saturating_mul(2) > ctx.memory_room() {
        return Ok(None);
    }
    let scatter_charge = match ctx.charge(scatter_bytes) {
        Ok(c) => c,
        Err(ref e) if is_memory_budget_error(e) => return Ok(None),
        Err(e) => return Err(e),
    };

    // Pass 1 + 2 (parallel per chunk): hash once into a small L2-resident `Vec<u16>`,
    // histogram partition counts, and scatter ascending row indices into chunk's flat `buf`.
    let abort = AtomicBool::new(false);
    let chunk_results: Vec<Result<ScatteredChunk>> = (0..actual_chunks)
        .into_par_iter()
        .map(|c| {
            let c_start = range.start + c * chunk_size;
            let c_end = (c_start + chunk_size).min(range.end);
            scatter_chunk(ctx, t, c_start..c_end, num_parts, part_mask, &abort)
        })
        .collect();

    let mut chunks: Vec<ScatteredChunk> = Vec::with_capacity(actual_chunks);
    for res in chunk_results {
        match res {
            Ok(ch) => chunks.push(ch),
            Err(e) if is_memory_budget_error(&e) => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    ctx.check()?;

    // Pass 3 (parallel per partition): deduplicate each partition independently in L2 cache.
    let abort_dedup = AtomicBool::new(false);
    let part_results: Vec<Result<Vec<u32>>> = (0..num_parts)
        .into_par_iter()
        .map(|p| dedup_partition(ctx, t, &chunks, p, &abort_dedup))
        .collect();

    // Free scatter buffers before assembling and sorting the kept index vector.
    drop(chunks);
    drop(scatter_charge);

    let mut parts_kept: Vec<Vec<u32>> = Vec::with_capacity(num_parts);
    let mut total_kept = 0usize;
    let mut first_err: Option<Error> = None;
    let mut mem_refused = false;
    for res in part_results {
        match res {
            Ok(v) => {
                total_kept += v.len();
                parts_kept.push(v);
            }
            Err(e) if is_memory_budget_error(&e) => mem_refused = true,
            Err(e) if first_err.is_none() => first_err = Some(e),
            Err(_) => {}
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    if mem_refused {
        return Ok(None);
    }
    ctx.check()?;

    if total_kept == len {
        return Ok(Some(Kept::All));
    }

    let kept_charge = match ctx.charge((total_kept as u64).saturating_mul(8)) {
        Ok(c) => c,
        Err(ref e) if is_memory_budget_error(e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut kept = Vec::new();
    kept.try_reserve_exact(total_kept)
        .map_err(|_| alloc_err())?;
    for v in parts_kept {
        kept.extend_from_slice(&v);
    }
    kept_charge.resize((total_kept as u64).saturating_mul(4))?;
    msd_sort_u32(ctx, &mut kept, (range.end - 1) as u32)?;
    drop(kept_charge);
    Ok(Some(Kept::Indices(kept)))
}

fn scatter_chunk(
    ctx: &Ctx,
    t: &Table,
    range: std::ops::Range<usize>,
    num_parts: usize,
    part_mask: usize,
    abort: &AtomicBool,
) -> Result<ScatteredChunk> {
    let chunk_len = range.end - range.start;
    let _tmp_charge = ctx.charge((chunk_len as u64).saturating_mul(2))?;
    let mut part_ids: Vec<u16> = Vec::new();
    part_ids
        .try_reserve_exact(chunk_len)
        .map_err(|_| alloc_err())?;
    let mut counts = vec![0u32; num_parts];

    match t.width() {
        1 => {
            let c0 = &t.cols[0];
            for (i, row) in range.clone().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(ctx.check().err().unwrap_or_else(alloc_err));
                    }
                    if let Err(e) = ctx.check() {
                        abort.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                let p = part_of(hash_1(c0[row]), part_mask);
                counts[p] += 1;
                part_ids.push(p as u16);
            }
        }
        2 => {
            let (c0, c1) = (&t.cols[0], &t.cols[1]);
            for (i, row) in range.clone().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(ctx.check().err().unwrap_or_else(alloc_err));
                    }
                    if let Err(e) = ctx.check() {
                        abort.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                let p = part_of(hash_2([c0[row], c1[row]]), part_mask);
                counts[p] += 1;
                part_ids.push(p as u16);
            }
        }
        3 => {
            let (c0, c1, c2) = (&t.cols[0], &t.cols[1], &t.cols[2]);
            for (i, row) in range.clone().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(ctx.check().err().unwrap_or_else(alloc_err));
                    }
                    if let Err(e) = ctx.check() {
                        abort.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                let p = part_of(hash_3([c0[row], c1[row], c2[row]]), part_mask);
                counts[p] += 1;
                part_ids.push(p as u16);
            }
        }
        4 => {
            let (c0, c1, c2, c3) = (&t.cols[0], &t.cols[1], &t.cols[2], &t.cols[3]);
            for (i, row) in range.clone().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(ctx.check().err().unwrap_or_else(alloc_err));
                    }
                    if let Err(e) = ctx.check() {
                        abort.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                let p = part_of(hash_4([c0[row], c1[row], c2[row], c3[row]]), part_mask);
                counts[p] += 1;
                part_ids.push(p as u16);
            }
        }
        _ => {
            for (i, row) in range.clone().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    if abort.load(Ordering::Relaxed) {
                        return Err(ctx.check().err().unwrap_or_else(alloc_err));
                    }
                    if let Err(e) = ctx.check() {
                        abort.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                let p = part_of(hash_wide_row(&t.cols, row), part_mask);
                counts[p] += 1;
                part_ids.push(p as u16);
            }
        }
    }

    let mut offsets = Vec::with_capacity(num_parts + 1);
    let mut sum = 0u32;
    offsets.push(0);
    for &c in &counts {
        sum += c;
        offsets.push(sum);
    }
    let mut cursors = offsets[..num_parts].to_vec();
    let mut buf = vec![0u32; chunk_len];
    for (i, &p) in part_ids.iter().enumerate() {
        let cursor = &mut cursors[p as usize];
        buf[*cursor as usize] = (range.start + i) as u32;
        *cursor += 1;
    }
    Ok(ScatteredChunk { buf, offsets })
}

fn dedup_partition(
    ctx: &Ctx,
    t: &Table,
    chunks: &[ScatteredChunk],
    part: usize,
    abort: &AtomicBool,
) -> Result<Vec<u32>> {
    let total_rows: usize = chunks
        .iter()
        .map(|c| (c.offsets[part + 1] - c.offsets[part]) as usize)
        .sum();
    if total_rows == 0 {
        return Ok(Vec::new());
    }
    match t.width() {
        1 => {
            let c0 = &t.cols[0];
            dedup_part_fixed(ctx, chunks, part, abort, |r| c0[r], hash_1)
        }
        2 => {
            let (c0, c1) = (&t.cols[0], &t.cols[1]);
            dedup_part_fixed(ctx, chunks, part, abort, |r| [c0[r], c1[r]], hash_2)
        }
        3 => {
            let (c0, c1, c2) = (&t.cols[0], &t.cols[1], &t.cols[2]);
            dedup_part_fixed(ctx, chunks, part, abort, |r| [c0[r], c1[r], c2[r]], hash_3)
        }
        4 => {
            let (c0, c1, c2, c3) = (&t.cols[0], &t.cols[1], &t.cols[2], &t.cols[3]);
            dedup_part_fixed(
                ctx,
                chunks,
                part,
                abort,
                |r| [c0[r], c1[r], c2[r], c3[r]],
                hash_4,
            )
        }
        _ => dedup_part_wide(ctx, &t.cols, chunks, part, abort),
    }
}

fn dedup_part_fixed<K: Copy + Eq>(
    ctx: &Ctx,
    chunks: &[ScatteredChunk],
    part: usize,
    abort: &AtomicBool,
    key_of: impl Fn(usize) -> K,
    hash_of: impl Fn(K) -> u64,
) -> Result<Vec<u32>> {
    let charge = ctx.charge(0)?;
    let mut table: HashTable<K> = HashTable::new();
    let mut kept: Vec<u32> = Vec::new();
    let mut seen_rows = 0usize;

    for chunk in chunks {
        let lo = chunk.offsets[part] as usize;
        let hi = chunk.offsets[part + 1] as usize;
        for &row_u32 in &chunk.buf[lo..hi] {
            if seen_rows.is_multiple_of(CHECK_STRIDE) {
                if abort.load(Ordering::Relaxed) {
                    return Err(ctx.check().err().unwrap_or_else(alloc_err));
                }
                if let Err(e) = ctx.check() {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            seen_rows += 1;
            let k = key_of(row_u32 as usize);
            let h = hash_of(k);
            if table.find(h, |&e| e == k).is_some() {
                continue;
            }
            if table.len() == table.capacity() {
                let kept_bytes = (kept.capacity() as u64).saturating_mul(4);
                if let Err(e) = grow_table(&mut table, &charge, kept_bytes, |&e| hash_of(e)) {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            table.insert_unique(h, k, |&e| hash_of(e));
            if kept.len() == kept.capacity() {
                let tbl_bytes = table.allocation_size() as u64;
                if let Err(e) = grow_vec(&mut kept, 1, &charge, tbl_bytes) {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            kept.push(row_u32);
        }
    }
    Ok(kept)
}

fn dedup_part_wide(
    ctx: &Ctx,
    cols: &[Vec<Id>],
    chunks: &[ScatteredChunk],
    part: usize,
    abort: &AtomicBool,
) -> Result<Vec<u32>> {
    let width = cols.len();
    let charge = ctx.charge(0)?;
    let mut table: HashTable<u32> = HashTable::new();
    let mut arena: Vec<Id> = Vec::new();
    let mut kept: Vec<u32> = Vec::new();
    let mut key_buf: Vec<Id> = vec![Id::UNDEF; width];
    let mut seen_rows = 0usize;

    for chunk in chunks {
        let lo = chunk.offsets[part] as usize;
        let hi = chunk.offsets[part + 1] as usize;
        for &row_u32 in &chunk.buf[lo..hi] {
            if seen_rows.is_multiple_of(CHECK_STRIDE) {
                if abort.load(Ordering::Relaxed) {
                    return Err(ctx.check().err().unwrap_or_else(alloc_err));
                }
                if let Err(e) = ctx.check() {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            seen_rows += 1;
            let row = row_u32 as usize;
            for (dst, col) in key_buf.iter_mut().zip(cols) {
                *dst = col[row];
            }
            let h = hash_slice(&key_buf);
            let found = table
                .find(h, |&slot| {
                    let off = slot as usize * width;
                    arena[off..off + width] == key_buf[..]
                })
                .is_some();
            if found {
                continue;
            }
            if table.len() == table.capacity() {
                let other = (arena.capacity() as u64) * 8 + (kept.capacity() as u64) * 4;
                if let Err(e) = grow_table(&mut table, &charge, other, |&slot| {
                    let off = slot as usize * width;
                    hash_slice(&arena[off..off + width])
                }) {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            if arena.capacity() - arena.len() < width {
                let other = table.allocation_size() as u64 + (kept.capacity() as u64) * 4;
                if let Err(e) = grow_vec(&mut arena, width, &charge, other) {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            let slot = u32::try_from(table.len()).map_err(|_| alloc_err())?;
            arena.extend_from_slice(&key_buf);
            table.insert_unique(h, slot, |&s| {
                let off = s as usize * width;
                hash_slice(&arena[off..off + width])
            });
            if kept.len() == kept.capacity() {
                let other = table.allocation_size() as u64 + (arena.capacity() as u64) * 8;
                if let Err(e) = grow_vec(&mut kept, 1, &charge, other) {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            kept.push(row_u32);
        }
    }
    Ok(kept)
}

/// In-place cancellable parallel binary MSD radix sort on unique `u32` row indices.
/// Allocates no heap memory and polls `ctx.check()` at least every 4,096 swaps.
fn msd_sort_u32(ctx: &Ctx, slice: &mut [u32], max_val: u32) -> Result<()> {
    ctx.check()?;
    if slice.len() <= CHECK_STRIDE {
        slice.sort_unstable();
        return ctx.check();
    }
    if max_val == 0 {
        return Ok(());
    }
    let top_bit = 31 - max_val.leading_zeros();
    let abort = AtomicBool::new(false);
    msd_sort_u32_rec(ctx, &abort, slice, top_bit)?;
    ctx.check()
}

fn msd_sort_u32_rec(ctx: &Ctx, abort: &AtomicBool, slice: &mut [u32], bit: u32) -> Result<()> {
    if abort.load(Ordering::Relaxed) {
        return Err(ctx.check().err().unwrap_or_else(alloc_err));
    }
    if let Err(e) = ctx.check() {
        abort.store(true, Ordering::Relaxed);
        return Err(e);
    }
    if slice.len() <= CHECK_STRIDE {
        slice.sort_unstable();
        return Ok(());
    }
    let mask = 1u32 << bit;
    let mut lo = 0usize;
    let mut hi = slice.len();
    let mut steps = 0usize;
    while lo < hi {
        if steps.is_multiple_of(CHECK_STRIDE) {
            if abort.load(Ordering::Relaxed) {
                return Err(ctx.check().err().unwrap_or_else(alloc_err));
            }
            if let Err(e) = ctx.check() {
                abort.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        steps += 1;
        if (slice[lo] & mask) == 0 {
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
    let next_bit = bit - 1;
    if left.len() >= PAR_THRESHOLD / 2 && right.len() >= PAR_THRESHOLD / 2 {
        let (r1, r2) = rayon::join(
            || msd_sort_u32_rec(ctx, abort, left, next_bit),
            || msd_sort_u32_rec(ctx, abort, right, next_bit),
        );
        r1?;
        r2?;
    } else {
        if !left.is_empty() {
            msd_sort_u32_rec(ctx, abort, left, next_bit)?;
        }
        if !right.is_empty() {
            msd_sort_u32_rec(ctx, abort, right, next_bit)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::plan::Kind;
    use crate::sparql::table::VarId;
    use crate::store::{Store, StoreOptions};
    use rustc_hash::FxHashSet;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn reference_distinct_rows(t: &Table) -> Vec<usize> {
        if t.width() == 0 {
            return (0..t.len().min(1)).collect();
        }
        let mut seen: FxHashSet<Vec<Id>> = FxHashSet::default();
        (0..t.len()).filter(|&i| seen.insert(t.row(i))).collect()
    }

    fn make_table(width: usize, rows: Vec<Vec<Id>>) -> Table {
        let vars: Vec<VarId> = (0..width as u32).collect();
        let mut cols = vec![Vec::with_capacity(rows.len()); width];
        for r in &rows {
            for (c, &v) in r.iter().enumerate() {
                cols[c].push(v);
            }
        }
        Table {
            vars,
            cols,
            len: rows.len(),
            sorted: Vec::new(),
        }
    }

    fn make_ctx(store: &Store) -> Ctx {
        Ctx::new(store.snapshot())
    }

    fn distinct_node(vars: Vec<VarId>) -> Node {
        Node::leaf(Kind::Distinct, vars, 0.0, String::new())
    }

    fn numbered_distinct_node(vars: Vec<VarId>, num_var: VarId) -> Node {
        let child = Node::leaf(Kind::Empty, vars.clone(), 0.0, String::new());
        let mut out_vars = vars;
        out_vars.push(num_var);
        let mut n = Node::leaf(Kind::Distinct, out_vars, 0.0, String::new());
        n.children = vec![child];
        n
    }

    #[test]
    fn distinct_matches_reference_across_widths_and_undef_slots() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = make_ctx(&store);
        let pool = [Id::UNDEF, Id(1), Id(2), Id(3), Id(42)];

        for width in [0usize, 1, 2, 3, 4, 5, 7] {
            let mut rows = Vec::new();
            let mut state = 0x1234_5678_9abc_def0u64 ^ (width as u64);
            for _ in 0..400 {
                let mut r = Vec::with_capacity(width);
                for _ in 0..width {
                    state = mix64(state);
                    r.push(pool[(state as usize) % pool.len()]);
                }
                rows.push(r);
            }
            let t = make_table(width, rows);
            let expected_idx = reference_distinct_rows(&t);
            let expected = if width == 0 {
                let mut e = t.clone();
                e.len = e.len.min(1);
                e
            } else {
                t.take_rows(&expected_idx)
            };

            let n = distinct_node(t.vars.clone());
            let mut note = None;
            let got = distinct_of(&ctx, &n, t.clone(), &mut note).unwrap();
            assert_eq!(got.len(), expected.len(), "width={width}");
            for i in 0..expected.len() {
                assert_eq!(got.row(i), expected.row(i), "width={width} row={i}");
            }

            // Also verify numbered DISTINCT keeps exact first-occurrence input row indices.
            let num_var = width as VarId;
            let nn = numbered_distinct_node(t.vars.clone(), num_var);
            let mut note2 = None;
            let got_num = distinct_of(&ctx, &nn, t, &mut note2).unwrap();
            assert_eq!(got_num.len(), expected_idx.len(), "numbered width={width}");
            assert_eq!(got_num.width(), width + 1);
            for (out_i, &src_i) in expected_idx.iter().enumerate() {
                assert_eq!(
                    got_num.cols[width][out_i],
                    Id::from_i64(src_i as i64).unwrap(),
                    "numbered index mismatch width={width} out_i={out_i}"
                );
            }
        }
    }

    #[test]
    fn distinct_parallel_radix_and_low_card_match_reference() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = make_ctx(&store);
        let n_rows = PAR_DISTINCT_THRESHOLD + 12_345;

        for (width, cardinality) in [
            (1usize, 10_000u64),
            (2, 25_000),
            (2, 16), // low-cardinality parallel chunk path
            (3, 40_000),
            (4, 30_000),
            (6, 20_000),            // wide flat arena + radix path
            (2, n_rows as u64 * 2), // all-unique zero-copy path
        ] {
            let mut cols = vec![Vec::with_capacity(n_rows); width];
            let mut state = 0xdead_beef_cafe_babeu64 ^ (width as u64) ^ cardinality;
            for i in 0..n_rows {
                state = mix64(state);
                let key_id = if cardinality > n_rows as u64 {
                    i as u64 + 1
                } else {
                    state % cardinality
                };
                for (c, col) in cols.iter_mut().enumerate() {
                    // Sprinkle Id::UNDEF in some slots.
                    let val = if (key_id + c as u64).is_multiple_of(13) {
                        Id::UNDEF
                    } else {
                        Id(key_id.wrapping_mul(31).wrapping_add(c as u64 + 1))
                    };
                    col.push(val);
                }
            }
            let t = Table {
                vars: (0..width as u32).collect(),
                cols,
                len: n_rows,
                sorted: Vec::new(),
            };
            let expected_idx = reference_distinct_rows(&t);
            let n = distinct_node(t.vars.clone());
            let mut note = None;
            let got = distinct_of(&ctx, &n, t.clone(), &mut note).unwrap();
            assert_eq!(
                got.len(),
                expected_idx.len(),
                "width={width} card={cardinality}"
            );
            // Spot-check first, middle, last and strided rows for exact order + values.
            for idx in (0..expected_idx.len()).step_by(97).chain(
                [0, expected_idx.len().saturating_sub(1)]
                    .into_iter()
                    .filter(|&i| i < expected_idx.len()),
            ) {
                assert_eq!(
                    got.row(idx),
                    t.row(expected_idx[idx]),
                    "mismatch at out_row={idx} width={width} card={cardinality}"
                );
            }
        }
    }

    #[test]
    fn distinct_sorted_and_segmented_fast_paths_match_reference() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = make_ctx(&store);
        let mut rows = Vec::new();
        for a in [Id::UNDEF, Id(1), Id(1), Id(2), Id(3), Id(3)] {
            for b in [Id::UNDEF, Id(10), Id(10), Id(20)] {
                rows.push(vec![a, b, Id(a.0 ^ b.0)]);
            }
        }

        // Fully sorted table -> adjacent dedup fast path.
        let mut sorted_t = make_table(3, rows.clone());
        sorted_t.sort_by_vars(&[0, 1, 2]);
        let expected_idx = reference_distinct_rows(&sorted_t);
        let n = distinct_node(sorted_t.vars.clone());
        let mut note = None;
        let got = distinct_of(&ctx, &n, sorted_t.clone(), &mut note).unwrap();
        assert_eq!(got.sorted, vec![0, 1, 2]);
        assert_eq!(got.len(), expected_idx.len());
        for (i, &src) in expected_idx.iter().enumerate() {
            assert_eq!(got.row(i), sorted_t.row(src));
        }

        // Segmented on col 0 only (col 1 unsorted within each col 0 run).
        let mut seg_rows = rows;
        seg_rows.sort_by_key(|r| r[0]);
        let mut seg_t = make_table(3, seg_rows);
        seg_t.sorted = vec![0];
        let expected_seg = reference_distinct_rows(&seg_t);
        let got_seg = distinct_of(&ctx, &n, seg_t.clone(), &mut note).unwrap();
        assert_eq!(got_seg.sorted, vec![0]);
        assert_eq!(got_seg.len(), expected_seg.len());
        for (i, &src) in expected_seg.iter().enumerate() {
            assert_eq!(got_seg.row(i), seg_t.row(src));
        }
    }

    #[test]
    fn distinct_enforces_memory_budget_and_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let rows: Vec<Vec<Id>> = (0..10_000u64)
            .map(|i| vec![Id(i + 1), Id(i * 3 + 7), Id(i * 5 + 11)])
            .collect();
        let t = make_table(3, rows);
        let n = distinct_node(t.vars.clone());

        // Tight memory limit must reject cleanly with BudgetExceeded.
        let mut ctx_mem = make_ctx(&store);
        ctx_mem.mem_limit = 8 * 1024;
        let mut note = None;
        let err = distinct_of(&ctx_mem, &n, t.clone(), &mut note).unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded, got {err:?}"
        );

        // Pre-cancelled context must reject cleanly with Cancelled.
        let cancel = Arc::new(AtomicBool::new(true));
        let mut ctx_cancel = make_ctx(&store);
        ctx_cancel.cancel = cancel;
        let err = distinct_of(&ctx_cancel, &n, t, &mut note).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
    }

    #[test]
    fn distinct_spills_when_in_memory_budget_exceeded() {
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        // 16,000 rows, 10,000 distinct 5-column rows (including Id::UNDEF).
        // Output table needs ~480 KiB; in-memory flat arena + table peak during growth
        // exceeds 700 KiB, forcing fallback to the spilling cursor DISTINCT operator.
        let mut rows = Vec::with_capacity(16_000);
        for i in 0..16_000u64 {
            let k = i % 10_000;
            rows.push(vec![
                Id(k + 1),
                if k % 5 == 0 { Id::UNDEF } else { Id(k * 7 + 2) },
                Id(k * 11 + 3),
                Id(k * 13 + 4),
                Id(k * 17 + 5),
            ]);
        }
        let t = make_table(5, rows);
        let expected_idx = reference_distinct_rows(&t);
        let expected_set: FxHashSet<Vec<Id>> = expected_idx.iter().map(|&i| t.row(i)).collect();

        let mut ctx = make_ctx(&store);
        for c in 0..5 {
            ctx.var(&format!("c{c}"));
        }
        ctx.mem_limit = 700 << 10;
        ctx.spill = Some(Arc::new(spill.query(None)));
        let shared = ctx.into_shared();
        let n = distinct_node(t.vars.clone());
        let mut note = None;
        let got = distinct_of(&shared, &n, t, &mut note).unwrap();
        assert!(
            note.as_deref()
                .is_some_and(|s| s.contains("partitioned to disk")),
            "expected spill fallback note, got {note:?}"
        );
        let got_set: FxHashSet<Vec<Id>> = (0..got.len()).map(|i| got.row(i)).collect();
        assert_eq!(got.len(), expected_set.len());
        assert_eq!(got_set, expected_set);
    }
}
