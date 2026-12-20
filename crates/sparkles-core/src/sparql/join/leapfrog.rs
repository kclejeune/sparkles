//! Worst-case optimal multiway join (Leapfrog Triejoin / Free Join) over sorted
//! permutation tries and delta overlays.
//!
//! Sparkles keeps all six `(S, P, O)` permutations (`SPO`, `SOP`, `PSO`, `POS`, `OSP`,
//! `OPS`) plus `GSPO`, each stored as sorted 4-column keys `[k0, k1, k2, k3]` in
//! compressed blocks of [`BLOCK_ROWS`] rows split into [`SEG_ROWS`] segments, overlaid
//! by persistent B+ tree delta sets (`delta.ins` / `delta.del`). Because every
//! permutation of `(S, P, O)` is physically indexed, any variable elimination order over
//! a cyclic BGP subgraph maps every triple pattern directly to a physical trie without
//! building auxiliary tries or materializing intermediate tuples.
//!
//! [`PermTrieCursor`] exposes monotone `seek(u64) -> Option<u64>` over a single atom's
//! active column by combining block-level galloping, segment-level adaptive decoding
//! through [`BlockCache`], in-segment galloping ([`super::gallop_to`]), and delta
//! insertion/deletion merging. [`LeapfrogJoin`] intersects `k >= 2` atom cursors per
//! variable elimination level with zero intermediate allocation and drives the iterative,
//! resumable multi-level triejoin for both eager execution and streaming cursors.

use super::{gallop_to, search};
use crate::error::Result;
use crate::id::Id;
use crate::index::{ALL_COLS, Block, ColMask, Key, Perm};
use crate::sparql::ctx::Ctx;
use crate::sparql::exec::PlanPattern;
use crate::sparql::plan::GraphFilter;
use crate::sparql::table::{Table, VarId};
use crate::store::Snapshot;
use std::sync::Arc;

/// Candidates or seeks between cancellation/timeout checks.
const POLL: usize = 4096;

/// How one key column `0..4` of a [`MultiwayAtom`] is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomCol {
    /// Fixed constant ID at the leading prefix of the permutation.
    Const(u64),
    /// Variable bound at elimination depth `d` (`MultiwayJoinSpec::vars[d]`).
    Var(u16),
    /// Graph column filtered existentially by [`MultiwayAtom::graph`] (no graph variable).
    GraphFilter,
}

/// One triple pattern participating in a [`MultiwayJoinSpec`].
#[derive(Clone, Debug)]
pub struct MultiwayAtom {
    /// Physical permutation chosen so constants lead and variables follow
    /// [`MultiwayJoinSpec::vars`] order.
    pub perm: Perm,
    /// Constant prefix IDs at columns `0..prefix.len()`.
    pub prefix: Vec<u64>,
    /// Role of each key column `0..4`.
    pub cols: [AtomCol; 4],
    /// Graph filter applied at [`Self::graph_col`].
    pub graph: GraphFilter,
    /// Key column holding the graph component (`perm.col_of(G)`).
    pub graph_col: usize,
    /// Original triple pattern, for EXPLAIN and `plan_patterns`.
    pub src: Option<Arc<PlanPattern>>,
}

impl MultiwayAtom {
    /// Columns required from base blocks for this atom (column 3 may be omitted only when
    /// it holds the graph column, `graph == GraphFilter::All`, no variable binds column 3,
    /// and `delta.del` is empty).
    #[inline]
    pub(crate) fn base_mask(&self, has_del: bool) -> ColMask {
        if has_del
            || self.graph_col != 3
            || !matches!(self.graph, GraphFilter::All)
            || !matches!(self.cols[3], AtomCol::GraphFilter)
        {
            ALL_COLS
        } else {
            0b0111
        }
    }

    /// Variables bound by this atom, in column order (deduplicated).
    pub(crate) fn vars(&self, spec_vars: &[VarId]) -> Vec<VarId> {
        let mut out = Vec::with_capacity(4);
        for c in self.cols {
            if let AtomCol::Var(d) = c {
                let v = spec_vars[d as usize];
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }
}

/// Physical specification of a worst-case optimal multiway join (`Kind::MultiwayJoin`).
#[derive(Clone, Debug)]
pub struct MultiwayJoinSpec {
    /// Variable elimination order (also the output column order and lexicographic sort order).
    pub vars: Vec<VarId>,
    /// Triple-pattern atoms participating in the join.
    pub atoms: Vec<MultiwayAtom>,
}

/// A monotone sorted `u64` iterator supporting `O(log d)` galloping seeks.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) trait SortedSeek {
    /// Current key, or `None` if exhausted.
    fn key(&self) -> Option<u64>;
    /// Advance monotonically to the smallest key `>= target`, returning it or `None`.
    fn seek(&mut self, target: u64, ctx: &Ctx) -> Result<Option<u64>>;
    /// Advance to the smallest key strictly greater than the current key.
    #[inline]
    fn next_key(&mut self, ctx: &Ctx) -> Result<Option<u64>> {
        let Some(k) = self.key() else {
            return Ok(None);
        };
        let Some(next) = k.checked_add(1) else {
            return Ok(None);
        };
        self.seek(next, ctx)
    }
}

/// Generic `k`-way Leapfrog intersection over `k >= 2` sorted seek iterators with zero
/// intermediate tuple materialization.
#[cfg(test)]
pub(crate) struct LeapfrogIter<I> {
    iters: Vec<I>,
    order: Vec<usize>,
    p: usize,
    current: Option<u64>,
    steps: usize,
}

#[cfg(test)]
#[allow(dead_code)]
impl<I: SortedSeek> LeapfrogIter<I> {
    /// Construct a leapfrog iterator over `iters` (`iters.len() >= 1`).
    pub(crate) fn new(iters: Vec<I>) -> Self {
        let k = iters.len();
        Self {
            iters,
            order: (0..k).collect(),
            p: 0,
            current: None,
            steps: 0,
        }
    }

    /// Position at the first common key across all iterators.
    pub(crate) fn init(&mut self, ctx: &Ctx) -> Result<Option<u64>> {
        let k = self.iters.len();
        self.current = None;
        if k == 0 {
            return Ok(None);
        }
        for i in 0..k {
            if self.iters[i].key().is_none() {
                return Ok(None);
            }
            self.order[i] = i;
        }
        if k == 1 {
            self.current = self.iters[0].key();
            return Ok(self.current);
        }
        // Insertion sort `order` by initial key (k is small, zero allocation).
        for i in 1..k {
            let idx = self.order[i];
            let key = self.iters[idx].key().unwrap();
            let mut j = i;
            while j > 0 && self.iters[self.order[j - 1]].key().unwrap() > key {
                self.order[j] = self.order[j - 1];
                j -= 1;
            }
            self.order[j] = idx;
        }
        self.p = 0;
        self.search(ctx)
    }

    /// Current matched key, or `None` if exhausted.
    #[inline]
    pub(crate) fn key(&self) -> Option<u64> {
        self.current
    }

    /// Advance to the next common key strictly greater than [`Self::key`].
    pub(crate) fn next_match(&mut self, ctx: &Ctx) -> Result<Option<u64>> {
        let Some(cur) = self.current else {
            return Ok(None);
        };
        let Some(target) = cur.checked_add(1) else {
            self.current = None;
            return Ok(None);
        };
        let k = self.iters.len();
        if k == 1 {
            self.current = self.iters[0].seek(target, ctx)?;
            return Ok(self.current);
        }
        let idx = self.order[self.p];
        if self.iters[idx].seek(target, ctx)?.is_none() {
            self.current = None;
            return Ok(None);
        }
        self.p = (self.p + 1) % k;
        self.search(ctx)
    }

    /// Advance monotonically to the first common key `>= target`.
    pub(crate) fn seek(&mut self, target: u64, ctx: &Ctx) -> Result<Option<u64>> {
        if let Some(cur) = self.current
            && cur >= target
        {
            return Ok(Some(cur));
        }
        let k = self.iters.len();
        if k == 0 {
            self.current = None;
            return Ok(None);
        }
        if k == 1 {
            self.current = self.iters[0].seek(target, ctx)?;
            return Ok(self.current);
        }
        let idx = self.order[self.p];
        if self.iters[idx].seek(target, ctx)?.is_none() {
            self.current = None;
            return Ok(None);
        }
        self.p = (self.p + 1) % k;
        self.search(ctx)
    }

    fn search(&mut self, ctx: &Ctx) -> Result<Option<u64>> {
        let k = self.iters.len();
        let mut max_key = self.iters[self.order[(self.p + k - 1) % k]].key().unwrap();
        loop {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let min_idx = self.order[self.p];
            let min_key = self.iters[min_idx].key().unwrap();
            if min_key == max_key {
                self.current = Some(max_key);
                return Ok(Some(max_key));
            }
            let Some(next) = self.iters[min_idx].seek(max_key, ctx)? else {
                self.current = None;
                return Ok(None);
            };
            max_key = next;
            self.p = (self.p + 1) % k;
        }
    }
}

/// Cached 64-key leaf window from `delta.ins`, allocated only when a delta exists.
struct DeltaBuf {
    keys: [Key; 64],
    len: usize,
    pos: usize,
    floor: Key,
}

impl DeltaBuf {
    fn new() -> Self {
        Self {
            keys: [[0; 4]; 64],
            len: 0,
            pos: 0,
            floor: [u64::MAX; 4],
        }
    }
}

/// Tracks decoded block/segment bytes pinned across all cursors of a [`LeapfrogJoin`]
/// and admits every block/segment decode or pin against the caller's query memory budget.
struct DecodeBudget<'a> {
    base_bytes: u64,
    pinned_bytes: &'a mut u64,
    account: &'a mut dyn FnMut(u64) -> Result<()>,
}

impl DecodeBudget<'_> {
    /// Admit `new_estimate` additional bytes BEFORE decoding a block or segment.
    #[inline]
    fn admit_new(&mut self, new_estimate: u64) -> Result<()> {
        let total = self
            .base_bytes
            .saturating_add(self.pinned_bytes.saturating_add(new_estimate));
        (self.account)(total)
    }

    /// Reconcile the caller's charge back to `base_bytes + *pinned_bytes` (e.g. after a
    /// skipped segment or decode error).
    #[inline]
    fn reconcile(&mut self) {
        let total = self.base_bytes.saturating_add(*self.pinned_bytes);
        let _ = (self.account)(total);
    }

    /// Release `old_pinned` bytes AFTER dropping the previously held `Block`.
    #[inline]
    fn release_pinned(&mut self, old_pinned: u64) {
        *self.pinned_bytes = self.pinned_bytes.saturating_sub(old_pinned);
        self.reconcile();
    }

    /// Admit and record `actual_pinned` bytes BEFORE pinning `Block` inside a cursor.
    #[inline]
    fn commit_pinned(&mut self, actual_pinned: u64) -> Result<()> {
        let next_pinned = self.pinned_bytes.saturating_add(actual_pinned);
        let total = self.base_bytes.saturating_add(next_pinned);
        (self.account)(total)?;
        *self.pinned_bytes = next_pinned;
        Ok(())
    }
}

/// Low-level monotone cursor over a single permutation of a [`Snapshot`] (base blocks +
/// decoded segments + delta insertions and deletions).
struct KeyCursor {
    perm: Perm,
    mask: ColMask,
    blk_lo: usize,
    blk_hi: usize,
    block_idx: usize,
    seg_idx: Option<usize>,
    block: Option<Block>,
    pinned_bytes: u64,
    row: usize,
    loaded_floor: Key,
    loaded_last: Key,
    has_ins: bool,
    has_del: bool,
    ins_buf: Option<Box<DeltaBuf>>,
    steps: usize,
}

impl KeyCursor {
    fn new(snap: &Snapshot, perm: Perm, prefix: &[u64], mask: ColMask) -> Self {
        let idx = snap.perm(perm);
        let (blk_lo, blk_hi) = if idx.rows == 0 {
            (0, 0)
        } else {
            idx.block_range(prefix)
        };
        let pi = perm.index();
        let has_ins = !snap.delta.ins[pi].is_empty();
        let has_del = !snap.delta.del[pi].is_empty();
        Self {
            perm,
            mask: if has_del { ALL_COLS } else { mask },
            blk_lo,
            blk_hi,
            block_idx: usize::MAX,
            seg_idx: None,
            block: None,
            pinned_bytes: 0,
            row: 0,
            loaded_floor: [u64::MAX; 4],
            loaded_last: [0; 4],
            has_ins,
            has_del,
            ins_buf: has_ins.then(|| Box::new(DeltaBuf::new())),
            steps: 0,
        }
    }

    fn clear_block(&mut self, budget: &mut DecodeBudget<'_>) {
        self.block = None;
        self.block_idx = usize::MAX;
        self.seg_idx = None;
        self.row = 0;
        self.loaded_floor = [u64::MAX; 4];
        self.loaded_last = [0; 4];
        let old = std::mem::replace(&mut self.pinned_bytes, 0);
        if old != 0 {
            budget.release_pinned(old);
        }
    }

    #[inline]
    fn block_bytes(idx: &crate::index::PermIndex, b: usize, mask: ColMask) -> u64 {
        (idx.blocks[b].rows as u64)
            .saturating_mul(mask.count_ones() as u64)
            .saturating_mul(8)
    }

    #[inline]
    fn segment_bytes(idx: &crate::index::PermIndex, b: usize, seg: usize, mask: ColMask) -> u64 {
        let (r0, r1) = idx.segment_rows(b, seg);
        (r1.saturating_sub(r0) as u64)
            .saturating_mul(mask.count_ones() as u64)
            .saturating_mul(8)
    }

    #[inline]
    fn key_at(&self, blk: &Block, r: usize) -> Key {
        if self.mask == ALL_COLS {
            [
                blk.cols[0][r],
                blk.cols[1][r],
                blk.cols[2][r],
                blk.cols[3][r],
            ]
        } else {
            [blk.cols[0][r], blk.cols[1][r], blk.cols[2][r], 0]
        }
    }

    /// Smallest active key `k` in `[target, upper]` from the merged base + delta view.
    fn seek_ge(
        &mut self,
        snap: &Snapshot,
        target: Key,
        upper: Key,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<Key>> {
        #[cfg(test)]
        crate::sparql::joinorder::physical::SEEKS.with(|n| n.set(n.get() + 1));
        self.steps = self.steps.wrapping_add(1);
        if self.steps.is_multiple_of(POLL) {
            ctx.check()?;
        }
        if target > upper {
            return Ok(None);
        }
        let base_k = if !self.has_del {
            self.seek_base(snap, target, upper, budget)?
        } else {
            self.seek_base_undeleted(snap, target, upper, ctx, budget)?
        };
        if !self.has_ins {
            return Ok(base_k);
        }
        // Tighten upper bound for delta search if base already gave a smaller key.
        let ins_upper = match base_k {
            Some(bk) => bk.min(upper),
            None => upper,
        };
        let ins_k = self.seek_ins(snap, target, ins_upper);
        Ok(match (base_k, ins_k) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        })
    }

    /// Smallest non-deleted key in `[target, upper]` from the base permutation.
    fn seek_base_undeleted(
        &mut self,
        snap: &Snapshot,
        mut target: Key,
        upper: Key,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<Key>> {
        let del = &snap.delta.del[self.perm.index()];
        loop {
            let Some(k) = self.seek_base(snap, target, upper, budget)? else {
                return Ok(None);
            };
            if !del.contains(&k) {
                return Ok(Some(k));
            }
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let Some(next) = next_key(k) else {
                return Ok(None);
            };
            if next > upper {
                return Ok(None);
            }
            target = next;
        }
    }

    /// Smallest key in `[target, upper]` from the base `PermIndex`.
    fn seek_base(
        &mut self,
        snap: &Snapshot,
        target: Key,
        upper: Key,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<Key>> {
        if self.blk_lo >= self.blk_hi {
            return Ok(None);
        }
        // Fast path: target lies inside the already-loaded block or segment.
        if let Some(blk) = &self.block
            && target >= self.loaded_floor
            && target <= self.loaded_last
        {
            let pos = if self.row < blk.len() && self.key_at(blk, self.row) <= target {
                gallop_to(self.row, blk.len(), |r| self.key_at(blk, r) < target)
            } else {
                search(0, self.row.min(blk.len()), |r| self.key_at(blk, r) < target)
            };
            self.row = pos;
            if pos < blk.len() {
                let k = self.key_at(blk, pos);
                return Ok((k <= upper).then_some(k));
            }
            return Ok(None);
        }

        let idx = snap.perm(self.perm);
        let blocks = &idx.blocks;
        // Locate the first block `b` in `[blk_lo, blk_hi)` with `blocks[b].last >= target`.
        let b = if self.block_idx >= self.blk_lo
            && self.block_idx < self.blk_hi
            && blocks[self.block_idx].last < target
        {
            gallop_to(self.block_idx + 1, self.blk_hi, |i| blocks[i].last < target)
        } else {
            search(self.blk_lo, self.blk_hi, |i| blocks[i].last < target)
        };
        if b >= self.blk_hi || blocks[b].first > upper {
            return Ok(None);
        }

        // If we already hold the whole block `b`, target < blocks[b].first means row 0.
        if self.block_idx == b
            && self.seg_idx.is_none()
            && let Some(blk) = &self.block
        {
            let pos = search(0, blk.len(), |r| self.key_at(blk, r) < target);
            self.row = pos;
            return Ok((pos < blk.len())
                .then(|| self.key_at(blk, pos))
                .filter(|k| *k <= upper));
        }

        // Drop the previously pinned block and release its credit before admitting the next.
        self.clear_block(budget);

        let cache = &snap.cache;
        // 1. Reuse whole block if already in cache (avoids cutting segment slices).
        if let Some(blk) = cache.get_cols_cached(idx, b, self.mask) {
            return self.install_and_seek(b, None, blk, target, upper, budget);
        }

        // 2. Adaptive segment-level decode if segmented and sparse.
        if let Some(sc) = idx.segment_count(b)
            && sc > 1
            && let Some((mut s, _)) = idx.read_span(cache, b, &target, &target, self.mask)
        {
            let est = Self::segment_bytes(idx, b, s, self.mask);
            budget.admit_new(est)?;
            let blk = match cache.get_segment(idx, b, s, self.mask, true) {
                Ok(blk) => blk,
                Err(err) => {
                    budget.reconcile();
                    return Err(err);
                }
            };
            if !blk.is_empty() {
                let last = self.key_at(&blk, blk.len() - 1);
                if target <= last {
                    return self.install_and_seek(b, Some(s), blk, target, upper, budget);
                }
            }
            drop(blk);
            budget.reconcile();
            // `target` fell in the gap between segment `s` and segment `s + 1`.
            s += 1;
            if s < sc {
                if idx.segment_first(b, s) > upper {
                    return Ok(None);
                }
                let est = Self::segment_bytes(idx, b, s, self.mask);
                budget.admit_new(est)?;
                let blk = match cache.get_segment(idx, b, s, self.mask, true) {
                    Ok(blk) => blk,
                    Err(err) => {
                        budget.reconcile();
                        return Err(err);
                    }
                };
                return self.install_and_seek(b, Some(s), blk, target, upper, budget);
            }
            return Ok(None);
        }

        // 3. Whole block decode (block is dense, unsegmented, or single-segment).
        let est = Self::block_bytes(idx, b, self.mask);
        budget.admit_new(est)?;
        let blk = match cache.get_cols(idx, b, self.mask) {
            Ok(blk) => blk,
            Err(err) => {
                budget.reconcile();
                return Err(err);
            }
        };
        self.install_and_seek(b, None, blk, target, upper, budget)
    }

    fn install_and_seek(
        &mut self,
        b: usize,
        seg: Option<usize>,
        blk: Block,
        target: Key,
        upper: Key,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<Key>> {
        let actual = blk.decoded_bytes();
        if let Err(err) = budget.commit_pinned(actual) {
            drop(blk);
            budget.reconcile();
            return Err(err);
        }
        let len = blk.len();
        if len == 0 {
            self.block_idx = b;
            self.seg_idx = seg;
            self.block = Some(blk);
            self.pinned_bytes = actual;
            self.row = 0;
            self.loaded_floor = [u64::MAX; 4];
            self.loaded_last = [0; 4];
            return Ok(None);
        }
        let first = self.key_at(&blk, 0);
        let last = self.key_at(&blk, len - 1);
        let pos = search(0, len, |r| self.key_at(&blk, r) < target);
        self.block_idx = b;
        self.seg_idx = seg;
        self.loaded_floor = if b == self.blk_lo && seg.unwrap_or(0) == 0 {
            [0; 4]
        } else {
            first
        };
        self.loaded_last = last;
        self.row = pos;
        let out = (pos < len)
            .then(|| self.key_at(&blk, pos))
            .filter(|k| *k <= upper);
        self.block = Some(blk);
        self.pinned_bytes = actual;
        Ok(out)
    }

    /// Smallest inserted key in `[target, upper]` from `delta.ins`.
    fn seek_ins(&mut self, snap: &Snapshot, target: Key, upper: Key) -> Option<Key> {
        let buf = self.ins_buf.as_deref_mut()?;
        if buf.len > 0 && target >= buf.floor && target <= buf.keys[buf.len - 1] {
            let slice = &buf.keys[..buf.len];
            let pos = if buf.pos < buf.len && slice[buf.pos] <= target {
                gallop_to(buf.pos, buf.len, |i| slice[i] < target)
            } else {
                search(0, buf.pos.min(buf.len), |i| slice[i] < target)
            };
            buf.pos = pos;
            if pos < buf.len {
                let k = slice[pos];
                return (k <= upper).then_some(k);
            }
            return None;
        }
        let ins = &snap.delta.ins[self.perm.index()];
        let mut it = ins.range(target..=upper);
        let run = it.next_run();
        if run.is_empty() {
            buf.len = 0;
            buf.pos = 0;
            buf.floor = [u64::MAX; 4];
            return None;
        }
        let n = run.len().min(buf.keys.len());
        buf.keys[..n].copy_from_slice(&run[..n]);
        buf.len = n;
        buf.pos = 0;
        buf.floor = target;
        Some(buf.keys[0])
    }
}

/// Graph-column validation mode for a trie level, derived from the atom's physical
/// permutation layout (`atom.graph_col`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphCheck {
    None,
    /// Active column IS `atom.graph_col`: require `atom.graph.accepts(v)`.
    FilterAtGraphCol,
    /// Trailing graph column (`atom.graph_col == 3 && col + span == 3`) with existential
    /// `AtomCol::GraphFilter`: require some `k[3]` accepted by `atom.graph`.
    ExistentialCol3,
    /// Trailing graph column (`atom.graph_col == 3 && col + span == 3`) echoing an
    /// earlier bound variable: require `k[3] == expected && atom.graph.accepts(expected)`.
    EqCol3(u64),
    /// Trailing graph column (`atom.graph_col == 3 && col + span == 3`) echoing the
    /// current level's variable `v`: require `k[3] == v && atom.graph.accepts(v)`.
    EqCurrentCol3,
}

/// Monotone trie cursor for one triple-pattern atom over its physical permutation + delta.
///
/// Supports opening at any variable column under a bound prefix, handling intra-atom
/// repeated variables (`?x :p ?x`), named-graph filters, union-default-graph
/// deduplication, and delta overlays with zero per-seek allocation.
pub(crate) struct PermTrieCursor {
    atom: MultiwayAtom,
    cursor: KeyCursor,
    /// Currently open column (`0..4`).
    col: usize,
    /// Number of adjacent columns bound to the current variable (`1..=3`).
    span: usize,
    /// Bound prefix (`prefix[0..col]`, zero-padded).
    prefix: Key,
    /// Inclusive upper bound (`prefix[0..col]`, `u64::MAX`-padded).
    upper: Key,
    /// Graph validation applied at this level.
    graph_check: GraphCheck,
    /// Current key value at `col`, or `None` if exhausted.
    current: Option<u64>,
    steps: usize,
}

impl PermTrieCursor {
    /// Create a cursor for `atom` over `snap`.
    pub(crate) fn new(snap: &Snapshot, atom: MultiwayAtom) -> Self {
        let has_del = !snap.delta.del[atom.perm.index()].is_empty();
        let mask = atom.base_mask(has_del);
        let cursor = KeyCursor::new(snap, atom.perm, &atom.prefix, mask);
        Self {
            atom,
            cursor,
            col: 0,
            span: 1,
            prefix: [0; 4],
            upper: [u64::MAX; 4],
            graph_check: GraphCheck::None,
            current: None,
            steps: 0,
        }
    }

    /// Configure this cursor's level metadata `(col, span, prefix, upper, graph_check)` without
    /// seeking (used both on `open_level` and when backtracking up to an outer level).
    #[inline]
    fn set_level(&mut self, col: usize, span: usize, bindings: &[u64]) {
        self.col = col;
        self.span = span;
        self.prefix = [0; 4];
        self.upper = [u64::MAX; 4];
        for c in 0..col {
            let val = match self.atom.cols[c] {
                AtomCol::Const(v) => v,
                AtomCol::Var(d) => bindings[d as usize],
                AtomCol::GraphFilter => {
                    unreachable!("graph filter never precedes a variable column")
                }
            };
            self.prefix[c] = val;
            self.upper[c] = val;
        }
        self.graph_check = if col == self.atom.graph_col {
            if matches!(self.atom.graph, GraphFilter::All) {
                GraphCheck::None
            } else {
                GraphCheck::FilterAtGraphCol
            }
        } else if self.atom.graph_col == 3 && col + span == 3 {
            match self.atom.cols[3] {
                AtomCol::GraphFilter => {
                    if matches!(self.atom.graph, GraphFilter::All) {
                        GraphCheck::None
                    } else {
                        GraphCheck::ExistentialCol3
                    }
                }
                AtomCol::Var(d_g) => {
                    // Enforce equality whenever `d_g` is bound at an earlier SPO column
                    // OR equals the variable opened at this final SPO column.
                    let current_depth = match self.atom.cols[col] {
                        AtomCol::Var(d) => d,
                        _ => u16::MAX,
                    };
                    match d_g.cmp(&current_depth) {
                        std::cmp::Ordering::Less => GraphCheck::EqCol3(bindings[d_g as usize]),
                        std::cmp::Ordering::Equal => GraphCheck::EqCurrentCol3,
                        std::cmp::Ordering::Greater => GraphCheck::None,
                    }
                }
                AtomCol::Const(_) => GraphCheck::None,
            }
        } else {
            GraphCheck::None
        };
    }

    /// Open this cursor at `(col, span)` with columns `0..col` fixed from `bindings`, and
    /// position at its first valid value `>= 0`.
    fn open_level(
        &mut self,
        snap: &Snapshot,
        col: usize,
        span: usize,
        bindings: &[u64],
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        self.set_level(col, span, bindings);
        self.seek_val(snap, 0, ctx, budget)
    }

    /// Current value at the opened column, or `None` if exhausted.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn key(&self) -> Option<u64> {
        self.current
    }

    /// Advance monotonically to the smallest valid value `>= target` at the opened column.
    fn seek_val(
        &mut self,
        snap: &Snapshot,
        target: u64,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        let mut cand = target;
        let col = self.col;
        let span = self.span;
        loop {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            match self.graph_check {
                GraphCheck::None | GraphCheck::ExistentialCol3 | GraphCheck::EqCol3(_) => {}
                GraphCheck::FilterAtGraphCol | GraphCheck::EqCurrentCol3 => {
                    let Some(min_g) = graph_next_ge(&self.atom.graph, cand) else {
                        self.current = None;
                        return Ok(None);
                    };
                    cand = min_g;
                }
            }
            let mut lo = self.prefix;
            lo[col..col + span].fill(cand);
            match self.graph_check {
                GraphCheck::None | GraphCheck::FilterAtGraphCol => {}
                GraphCheck::ExistentialCol3 => {
                    let Some(min_g) = graph_next_ge(&self.atom.graph, 0) else {
                        self.current = None;
                        return Ok(None);
                    };
                    lo[3] = min_g;
                }
                GraphCheck::EqCol3(eq_g) => {
                    if !self.atom.graph.accepts(eq_g) {
                        self.current = None;
                        return Ok(None);
                    }
                    lo[3] = eq_g;
                }
                GraphCheck::EqCurrentCol3 => {
                    lo[3] = cand;
                }
            }

            let Some(k) = self.cursor.seek_ge(snap, lo, self.upper, ctx, budget)? else {
                self.current = None;
                return Ok(None);
            };
            let v = k[col];

            // Enforce repeated-variable span `k[col] == k[col+1] == ...`
            if span > 1 {
                let mut smaller = false;
                let mut larger = false;
                for &kv in &k[(col + 1)..(col + span)] {
                    if kv < v {
                        smaller = true;
                        break;
                    } else if kv > v {
                        larger = true;
                        break;
                    }
                }
                if smaller {
                    cand = v;
                    continue;
                }
                if larger {
                    let Some(next) = v.checked_add(1) else {
                        self.current = None;
                        return Ok(None);
                    };
                    cand = next;
                    continue;
                }
            }

            // Enforce graph filter / echoed graph variable according to physical layout.
            match self.graph_check {
                GraphCheck::None => {}
                GraphCheck::FilterAtGraphCol => {
                    if !self.atom.graph.accepts(v) {
                        let Some(next_g) = graph_next_ge(&self.atom.graph, v) else {
                            self.current = None;
                            return Ok(None);
                        };
                        cand = next_g;
                        continue;
                    }
                }
                GraphCheck::ExistentialCol3 => {
                    if !self.atom.graph.accepts(k[3])
                        && !self.has_accepted_graph(snap, [k[0], k[1], k[2]], k[3], ctx, budget)?
                    {
                        let Some(next) = v.checked_add(1) else {
                            self.current = None;
                            return Ok(None);
                        };
                        cand = next;
                        continue;
                    }
                }
                GraphCheck::EqCol3(eq_g) => {
                    let ok = if k[3] == eq_g {
                        true
                    } else if k[3] < eq_g {
                        let probe = [k[0], k[1], k[2], eq_g];
                        self.cursor
                            .seek_ge(snap, probe, probe, ctx, budget)?
                            .is_some()
                    } else {
                        false
                    };
                    if !ok {
                        let Some(next) = v.checked_add(1) else {
                            self.current = None;
                            return Ok(None);
                        };
                        cand = next;
                        continue;
                    }
                }
                GraphCheck::EqCurrentCol3 => {
                    if !self.atom.graph.accepts(v) {
                        let Some(next_g) = graph_next_ge(&self.atom.graph, v) else {
                            self.current = None;
                            return Ok(None);
                        };
                        cand = next_g;
                        continue;
                    }
                    let ok = if k[3] == v {
                        true
                    } else if k[3] < v {
                        let probe = [k[0], k[1], k[2], v];
                        self.cursor
                            .seek_ge(snap, probe, probe, ctx, budget)?
                            .is_some()
                    } else {
                        false
                    };
                    if !ok {
                        let Some(next) = v.checked_add(1) else {
                            self.current = None;
                            return Ok(None);
                        };
                        cand = next;
                        continue;
                    }
                }
            }

            self.current = Some(v);
            return Ok(Some(v));
        }
    }

    /// Whether there exists an active quad with `[k0, k1, k2, g]` where `g > seen_g` and
    /// `self.atom.graph.accepts(g)`.
    fn has_accepted_graph(
        &mut self,
        snap: &Snapshot,
        prefix3: [u64; 3],
        seen_g: u64,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<bool> {
        let Some(mut g) = seen_g.checked_add(1) else {
            return Ok(false);
        };
        let hi3 = [prefix3[0], prefix3[1], prefix3[2], u64::MAX];
        loop {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let Some(next_g) = graph_next_ge(&self.atom.graph, g) else {
                return Ok(false);
            };
            let lo = [prefix3[0], prefix3[1], prefix3[2], next_g];
            let Some(k) = self.cursor.seek_ge(snap, lo, hi3, ctx, budget)? else {
                return Ok(false);
            };
            if self.atom.graph.accepts(k[3]) {
                return Ok(true);
            }
            let Some(g_plus) = k[3].checked_add(1) else {
                return Ok(false);
            };
            g = g_plus;
        }
    }
}

/// Smallest graph ID `>= target` accepted by `gf`, or `None` if no such ID exists.
#[inline]
fn graph_next_ge(gf: &GraphFilter, target: u64) -> Option<u64> {
    match gf {
        GraphFilter::All => Some(target),
        GraphFilter::Default => (target <= Id::DEFAULT_GRAPH.0).then_some(Id::DEFAULT_GRAPH.0),
        GraphFilter::One(gid) => (target <= *gid).then_some(*gid),
        GraphFilter::Named => {
            if target == Id::DEFAULT_GRAPH.0 {
                Id::DEFAULT_GRAPH.0.checked_add(1)
            } else {
                Some(target)
            }
        }
        GraphFilter::Set(ids) => {
            let i = ids.partition_point(|&g| g < target);
            ids.get(i).copied()
        }
        GraphFilter::PreparedSet(set) => {
            let ids = gf.set_ids().unwrap_or(&[]);
            let _ = set;
            let i = ids.partition_point(|&g| g < target);
            ids.get(i).copied()
        }
    }
}

/// Smallest 4-column key strictly greater than `k`, or `None` on `[u64::MAX; 4]`.
#[inline]
fn next_key(mut k: Key) -> Option<Key> {
    for c in (0..4).rev() {
        if k[c] < u64::MAX {
            k[c] += 1;
            return Some(k);
        }
        k[c] = 0;
    }
    None
}

/// One atom's participation at a given variable elimination level.
#[derive(Clone, Copy, Debug)]
struct LevelAtom {
    atom: usize,
    col: usize,
    span: usize,
}

/// Pre-allocated per-level leapfrog state inside [`LeapfrogJoin`].
struct LevelState {
    atoms: Vec<LevelAtom>,
    /// Cyclic index order of participating atoms (`0..atoms.len()`), sorted by key.
    order: Vec<usize>,
    /// Current keys parallel to `atoms`.
    keys: Vec<u64>,
    /// Index into `order` of the minimum-key cursor.
    p: usize,
}

impl LevelState {
    fn new(atoms: Vec<LevelAtom>) -> Self {
        let k = atoms.len();
        Self {
            atoms,
            order: (0..k).collect(),
            keys: vec![0; k],
            p: 0,
        }
    }
}

/// Resumable, zero-intermediate-materialization multiway Leapfrog Triejoin executor.
///
/// Emits rows in strict lexicographic `Id` order of [`MultiwayJoinSpec::vars`].
/// Completely `'static` and `Send` so it runs identically inside eager execution and
/// streaming cursors.
pub(crate) struct LeapfrogJoin {
    cursors: Vec<PermTrieCursor>,
    levels: Vec<LevelState>,
    bindings: Vec<u64>,
    /// Pre-admitted heap bytes of this operator's own state (excluding pinned decodes).
    base_bytes: u64,
    /// Sum of decoded bytes across all currently pinned `Block` handles in `cursors`.
    pinned_bytes: u64,
    /// Current active depth in `0..levels.len()`.
    depth: usize,
    /// Whether the current level needs `advance` before descending/emitting.
    need_advance: bool,
    started: bool,
    done: bool,
    steps: usize,
}

impl LeapfrogJoin {
    /// Estimate the heap bytes of a [`LeapfrogJoin`] BEFORE constructing it, covering the
    /// optional outer `Box<LeapfrogJoin>`, cursor array, owned atom prefixes, cloned
    /// `GraphFilter::Set` vectors, `DeltaBuf`s, per-level arrays, and bindings vector.
    pub(crate) fn estimated_state_bytes(
        snap: &Snapshot,
        spec: &MultiwayJoinSpec,
        boxed: bool,
    ) -> u64 {
        let mut bytes: u64 = if boxed {
            std::mem::size_of::<Self>() as u64
        } else {
            0
        };
        let num_vars = spec.vars.len() as u64;
        bytes = bytes.saturating_add(
            (spec.atoms.len() as u64).saturating_mul(std::mem::size_of::<PermTrieCursor>() as u64),
        );
        let mut level_entries = 0u64;
        for atom in &spec.atoms {
            bytes = bytes.saturating_add((atom.prefix.len() as u64).saturating_mul(8));
            if let GraphFilter::Set(ids) = &atom.graph {
                bytes = bytes.saturating_add((ids.len() as u64).saturating_mul(8));
            }
            if !snap.delta.ins[atom.perm.index()].is_empty() {
                bytes = bytes.saturating_add(std::mem::size_of::<DeltaBuf>() as u64);
            }
            let mut c = atom.prefix.len();
            while c < 4 {
                match atom.cols[c] {
                    AtomCol::Var(d) => {
                        let echoed =
                            c == atom.graph_col && atom.cols[..c].contains(&AtomCol::Var(d));
                        if echoed {
                            c += 1;
                            continue;
                        }
                        let mut span = 1;
                        while c + span < 4
                            && (c + span) != atom.graph_col
                            && atom.cols[c + span] == AtomCol::Var(d)
                        {
                            span += 1;
                        }
                        level_entries = level_entries.saturating_add(1);
                        c += span;
                    }
                    AtomCol::Const(_) | AtomCol::GraphFilter => c += 1,
                }
            }
        }
        let per_entry = (std::mem::size_of::<LevelAtom>()
            + std::mem::size_of::<usize>()
            + std::mem::size_of::<u64>()) as u64;
        bytes = bytes
            .saturating_add(num_vars.saturating_mul(std::mem::size_of::<LevelState>() as u64))
            .saturating_add(num_vars.saturating_mul(std::mem::size_of::<Vec<LevelAtom>>() as u64))
            .saturating_add(level_entries.saturating_mul(per_entry))
            .saturating_add(num_vars.saturating_mul(std::mem::size_of::<u64>() as u64));
        bytes
    }

    /// Prepare a resumable multiway join over `snap` for `spec`.
    /// Callers on budgeted paths must admit [`Self::estimated_state_bytes`] BEFORE calling `new`.
    pub(crate) fn new(snap: &Snapshot, spec: &MultiwayJoinSpec, base_bytes: u64) -> Self {
        let num_vars = spec.vars.len();
        // First pass: count exact participating atoms per level so `level_atoms[d]`
        // allocates exact capacity matching `estimated_state_bytes`.
        let mut counts = vec![0usize; num_vars];
        for atom in &spec.atoms {
            let mut c = atom.prefix.len();
            while c < 4 {
                match atom.cols[c] {
                    AtomCol::Var(d) => {
                        let echoed =
                            c == atom.graph_col && atom.cols[..c].contains(&AtomCol::Var(d));
                        if echoed {
                            c += 1;
                            continue;
                        }
                        let mut span = 1;
                        while c + span < 4
                            && (c + span) != atom.graph_col
                            && atom.cols[c + span] == AtomCol::Var(d)
                        {
                            span += 1;
                        }
                        counts[d as usize] += 1;
                        c += span;
                    }
                    AtomCol::Const(_) | AtomCol::GraphFilter => c += 1,
                }
            }
        }
        let mut level_atoms: Vec<Vec<LevelAtom>> =
            counts.into_iter().map(Vec::with_capacity).collect();
        for (ai, atom) in spec.atoms.iter().enumerate() {
            let mut c = atom.prefix.len();
            while c < 4 {
                match atom.cols[c] {
                    AtomCol::Var(d) => {
                        let d_usize = d as usize;
                        // Skip the graph column if it echoes a variable already bound at an earlier column.
                        let echoed =
                            c == atom.graph_col && atom.cols[..c].contains(&AtomCol::Var(d));
                        if echoed {
                            c += 1;
                            continue;
                        }
                        let mut span = 1;
                        while c + span < 4
                            && (c + span) != atom.graph_col
                            && atom.cols[c + span] == AtomCol::Var(d)
                        {
                            span += 1;
                        }
                        level_atoms[d_usize].push(LevelAtom {
                            atom: ai,
                            col: c,
                            span,
                        });
                        c += span;
                    }
                    AtomCol::Const(_) | AtomCol::GraphFilter => {
                        c += 1;
                    }
                }
            }
        }
        let mut cursors = Vec::with_capacity(spec.atoms.len());
        for atom in &spec.atoms {
            cursors.push(PermTrieCursor::new(snap, atom.clone()));
        }
        let levels: Vec<LevelState> = level_atoms.into_iter().map(LevelState::new).collect();
        let done = num_vars == 0 || levels.iter().any(|l| l.atoms.is_empty());
        Self {
            cursors,
            levels,
            bindings: vec![0; num_vars],
            base_bytes,
            pinned_bytes: 0,
            depth: 0,
            need_advance: false,
            started: false,
            done,
            steps: 0,
        }
    }

    /// Current total heap bytes held by this operator's state plus pinned decoded blocks.
    #[allow(dead_code)]
    pub(crate) fn state_bytes(&self) -> u64 {
        let cursors = self.cursors.capacity() * std::mem::size_of::<PermTrieCursor>();
        let atom_payloads: usize = self
            .cursors
            .iter()
            .map(|c| {
                let pref = c.atom.prefix.capacity() * std::mem::size_of::<u64>();
                let gf = match &c.atom.graph {
                    GraphFilter::Set(v) => v.capacity() * std::mem::size_of::<u64>(),
                    _ => 0,
                };
                pref + gf
            })
            .sum();
        let ins_bufs = self
            .cursors
            .iter()
            .filter(|c| c.cursor.ins_buf.is_some())
            .count()
            * std::mem::size_of::<DeltaBuf>();
        let levels: usize = self
            .levels
            .iter()
            .map(|l| {
                std::mem::size_of::<LevelState>()
                    + l.atoms.capacity() * std::mem::size_of::<LevelAtom>()
                    + l.order.capacity() * std::mem::size_of::<usize>()
                    + l.keys.capacity() * std::mem::size_of::<u64>()
            })
            .sum();
        let bindings = self.bindings.capacity() * std::mem::size_of::<u64>();
        ((cursors + atom_payloads + ins_bufs + levels + bindings) as u64)
            .max(self.base_bytes)
            .saturating_add(self.pinned_bytes)
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// Append up to `cap` additional rows into `out` (whose columns match `spec.vars`),
    /// returning `Ok(true)` once the join is completely exhausted.
    ///
    /// `out` must already have capacity for `out.len + cap` rows, and `account` charges
    /// `base_bytes + pinned_bytes` whenever decoded blocks or segments are admitted or
    /// released.
    pub(crate) fn fill_batch(
        &mut self,
        ctx: &Ctx,
        out: &mut Table,
        cap: usize,
        account: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<bool> {
        if self.done {
            return Ok(true);
        }
        if cap == 0 {
            return Ok(false);
        }
        self.run_into(ctx, cap, account, |bindings| {
            for (c, &v) in bindings.iter().enumerate() {
                out.cols[c].push(Id(v));
            }
            out.len += 1;
            Ok(())
        })
    }

    /// Core resumable leapfrog state machine. Calls `emit(&bindings)` for each matching
    /// tuple until either `emitted` reaches `limit_rows` or the join finishes.
    pub(crate) fn run_into(
        &mut self,
        ctx: &Ctx,
        limit_rows: usize,
        account: &mut dyn FnMut(u64) -> Result<()>,
        emit: impl FnMut(&[u64]) -> Result<()>,
    ) -> Result<bool> {
        let mut pinned = self.pinned_bytes;
        let base_bytes = self.base_bytes;
        let res = {
            let mut budget = DecodeBudget {
                base_bytes,
                pinned_bytes: &mut pinned,
                account,
            };
            self.run_into_inner(ctx, limit_rows, &mut budget, emit)
        };
        self.pinned_bytes = pinned;
        res
    }

    fn run_into_inner(
        &mut self,
        ctx: &Ctx,
        limit_rows: usize,
        budget: &mut DecodeBudget<'_>,
        mut emit: impl FnMut(&[u64]) -> Result<()>,
    ) -> Result<bool> {
        if self.done {
            return Ok(true);
        }
        ctx.check()?;
        let snap = &ctx.snap;
        let num_vars = self.levels.len();
        let last_depth = num_vars - 1;
        let mut emitted = 0usize;

        if !self.started {
            self.started = true;
            self.depth = 0;
            self.need_advance = false;
        }

        while emitted < limit_rows {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let d = self.depth;
            let matched = if self.need_advance {
                self.advance_level(snap, d, ctx, budget)?
            } else {
                self.open_level(snap, d, ctx, budget)?
            };
            match matched {
                Some(val) => {
                    self.bindings[d] = val;
                    if d == last_depth {
                        // Tight leaf-level loop: emit directly without bouncing the state machine.
                        emit(&self.bindings)?;
                        emitted += 1;
                        while emitted < limit_rows {
                            self.steps = self.steps.wrapping_add(1);
                            if self.steps.is_multiple_of(POLL) {
                                ctx.check()?;
                            }
                            match self.advance_level(snap, last_depth, ctx, budget)? {
                                Some(next_val) => {
                                    self.bindings[last_depth] = next_val;
                                    emit(&self.bindings)?;
                                    emitted += 1;
                                }
                                None => {
                                    if last_depth == 0 {
                                        self.done = true;
                                        self.release_blocks(budget);
                                        return Ok(true);
                                    }
                                    self.depth = last_depth - 1;
                                    self.restore_level(self.depth);
                                    self.need_advance = true;
                                    break;
                                }
                            }
                        }
                        if emitted >= limit_rows {
                            // Pause cleanly; resume by advancing `last_depth` next time.
                            self.depth = last_depth;
                            self.need_advance = true;
                            return Ok(false);
                        }
                    } else {
                        self.depth = d + 1;
                        self.need_advance = false;
                    }
                }
                None => {
                    if d == 0 {
                        self.done = true;
                        self.release_blocks(budget);
                        return Ok(true);
                    }
                    self.depth = d - 1;
                    self.restore_level(self.depth);
                    self.need_advance = true;
                }
            }
        }
        Ok(false)
    }

    fn release_blocks(&mut self, budget: &mut DecodeBudget<'_>) {
        for c in &mut self.cursors {
            c.cursor.clear_block(budget);
            c.current = None;
        }
    }

    /// Restore each participating cursor's level metadata after backtracking from `d + 1` to `d`.
    #[inline]
    fn restore_level(&mut self, d: usize) {
        let level = &self.levels[d];
        for la in &level.atoms {
            self.cursors[la.atom].set_level(la.col, la.span, &self.bindings);
        }
    }

    /// Open level `d` under `self.bindings[0..d]` and find its first common value.
    fn open_level(
        &mut self,
        snap: &Snapshot,
        d: usize,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        let level = &mut self.levels[d];
        let k = level.atoms.len();
        if k == 1 {
            let la = level.atoms[0];
            let v = self.cursors[la.atom].open_level(
                snap,
                la.col,
                la.span,
                &self.bindings,
                ctx,
                budget,
            )?;
            if let Some(val) = v {
                level.keys[0] = val;
            }
            return Ok(v);
        }
        if k == 2 {
            let la0 = level.atoms[0];
            let la1 = level.atoms[1];
            let Some(k0) = self.cursors[la0.atom].open_level(
                snap,
                la0.col,
                la0.span,
                &self.bindings,
                ctx,
                budget,
            )?
            else {
                return Ok(None);
            };
            let Some(k1) = self.cursors[la1.atom].open_level(
                snap,
                la1.col,
                la1.span,
                &self.bindings,
                ctx,
                budget,
            )?
            else {
                return Ok(None);
            };
            return self.leapfrog_two(snap, d, k0, k1, ctx, budget);
        }
        for i in 0..k {
            let la = level.atoms[i];
            let Some(v) = self.cursors[la.atom].open_level(
                snap,
                la.col,
                la.span,
                &self.bindings,
                ctx,
                budget,
            )?
            else {
                return Ok(None);
            };
            level.keys[i] = v;
            level.order[i] = i;
        }
        // Insertion sort `order` by initial keys.
        for i in 1..k {
            let idx = level.order[i];
            let key = level.keys[idx];
            let mut j = i;
            while j > 0 && level.keys[level.order[j - 1]] > key {
                level.order[j] = level.order[j - 1];
                j -= 1;
            }
            level.order[j] = idx;
        }
        level.p = 0;
        self.leapfrog_k(snap, d, ctx, budget)
    }

    /// Advance level `d` past `self.bindings[d]` to the next common value.
    fn advance_level(
        &mut self,
        snap: &Snapshot,
        d: usize,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        let Some(target) = self.bindings[d].checked_add(1) else {
            return Ok(None);
        };
        let level = &mut self.levels[d];
        let k = level.atoms.len();
        if k == 1 {
            let la = level.atoms[0];
            let v = self.cursors[la.atom].seek_val(snap, target, ctx, budget)?;
            if let Some(val) = v {
                level.keys[0] = val;
            }
            return Ok(v);
        }
        if k == 2 {
            let la0 = level.atoms[0];
            let Some(k0) = self.cursors[la0.atom].seek_val(snap, target, ctx, budget)? else {
                return Ok(None);
            };
            let k1 = level.keys[1];
            return self.leapfrog_two(snap, d, k0, k1, ctx, budget);
        }
        let idx = level.order[level.p];
        let la = level.atoms[idx];
        let Some(next) = self.cursors[la.atom].seek_val(snap, target, ctx, budget)? else {
            return Ok(None);
        };
        level.keys[idx] = next;
        level.p = (level.p + 1) % k;
        self.leapfrog_k(snap, d, ctx, budget)
    }

    /// Fast register-only 2-way leapfrog search (the common case for triangles, 4-cycles,
    /// bowties, and most levels of cliques).
    #[inline]
    fn leapfrog_two(
        &mut self,
        snap: &Snapshot,
        d: usize,
        mut k0: u64,
        mut k1: u64,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        let a0 = self.levels[d].atoms[0].atom;
        let a1 = self.levels[d].atoms[1].atom;
        while k0 != k1 {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            if k0 < k1 {
                let Some(next) = self.cursors[a0].seek_val(snap, k1, ctx, budget)? else {
                    return Ok(None);
                };
                k0 = next;
            } else {
                let Some(next) = self.cursors[a1].seek_val(snap, k0, ctx, budget)? else {
                    return Ok(None);
                };
                k1 = next;
            }
        }
        self.levels[d].keys[0] = k0;
        self.levels[d].keys[1] = k1;
        Ok(Some(k0))
    }

    /// General `k >= 3` leapfrog search over `self.levels[d]`.
    fn leapfrog_k(
        &mut self,
        snap: &Snapshot,
        d: usize,
        ctx: &Ctx,
        budget: &mut DecodeBudget<'_>,
    ) -> Result<Option<u64>> {
        let k = self.levels[d].atoms.len();
        let mut p = self.levels[d].p;
        let mut max_key = self.levels[d].keys[self.levels[d].order[(p + k - 1) % k]];
        loop {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let min_idx = self.levels[d].order[p];
            let min_key = self.levels[d].keys[min_idx];
            if min_key == max_key {
                self.levels[d].p = p;
                return Ok(Some(max_key));
            }
            let atom_idx = self.levels[d].atoms[min_idx].atom;
            let Some(next) = self.cursors[atom_idx].seek_val(snap, max_key, ctx, budget)? else {
                return Ok(None);
            };
            self.levels[d].keys[min_idx] = next;
            max_key = next;
            p = (p + 1) % k;
        }
    }
}

/// Build a [`MultiwayAtom`] for a triple pattern described by its quad slots `(S, P, O, G)`
/// and [`GraphFilter`] under the given variable elimination order `vars`.
///
/// Returns `None` only if a pure graph variable (not appearing in `S, P, O`) precedes an
/// `S/P/O` variable of the same atom in `vars` and `Gspo` cannot represent that order.
pub(crate) fn build_atom(
    slots: [Option<AtomSlot>; 4],
    graph: GraphFilter,
    vars: &[VarId],
    src: Option<Arc<PlanPattern>>,
) -> Option<MultiwayAtom> {
    use crate::index::{G, O, P, S};

    let depth_of =
        |v: VarId| -> Option<u16> { vars.iter().position(|&x| x == v).map(|i| i as u16) };

    // Sort `{S, P, O}` so constants come first, then variables in elimination order.
    let mut spo = [S, P, O];
    let mut keys = [(0u8, 0u16, 0usize); 3];
    for (i, &comp) in spo.iter().enumerate() {
        keys[i] = match slots[comp]? {
            AtomSlot::Const(_) => (0, 0, comp),
            AtomSlot::Var(v) => (1, depth_of(v)?, comp),
        };
    }
    // 3-element sort network
    if keys[0] > keys[1] {
        keys.swap(0, 1);
        spo.swap(0, 1);
    }
    if keys[1] > keys[2] {
        keys.swap(1, 2);
        spo.swap(1, 2);
    }
    if keys[0] > keys[1] {
        keys.swap(0, 1);
        spo.swap(0, 1);
    }

    let spo_perm = match spo {
        [S, P, O] => Perm::Spo,
        [S, O, P] => Perm::Sop,
        [P, S, O] => Perm::Pso,
        [P, O, S] => Perm::Pos,
        [O, S, P] => Perm::Osp,
        [O, P, S] => Perm::Ops,
        _ => unreachable!(),
    };

    let max_spo_depth = keys.iter().filter(|k| k.0 == 1).map(|k| k.1).max();
    let min_spo_depth = keys.iter().filter(|k| k.0 == 1).map(|k| k.1).min();

    // Check if `Gspo` applies (when `spo == [S, P, O]` and G is a constant or precedes all SPO vars).
    let (perm, effective_graph, gspo_gid) = match slots[G] {
        Some(AtomSlot::Const(gid)) => {
            if spo_perm == Perm::Spo {
                (Perm::Gspo, GraphFilter::All, Some(gid))
            } else {
                (spo_perm, GraphFilter::One(gid), None)
            }
        }
        None => {
            if spo_perm == Perm::Spo
                && let GraphFilter::One(gid) = graph
            {
                (Perm::Gspo, GraphFilter::All, Some(gid))
            } else {
                (spo_perm, graph, None)
            }
        }
        Some(AtomSlot::Var(gv)) => {
            let gd = depth_of(gv)?;
            let echoed_in_spo = [S, P, O]
                .iter()
                .any(|&c| slots[c] == Some(AtomSlot::Var(gv)));
            if echoed_in_spo || max_spo_depth.is_none_or(|md| gd > md) {
                (spo_perm, graph, None)
            } else if spo_perm == Perm::Spo
                && keys[0].0 == 1
                && min_spo_depth.is_none_or(|md| gd < md)
            {
                // All of S, P, O are variables and `gv` precedes all of them: Gspo works!
                (Perm::Gspo, graph, None)
            } else {
                return None;
            }
        }
    };

    let order = perm.order();
    let mut resolved = [None; 4];
    let mut prefix_len = 0usize;
    for (kc, &comp) in order.iter().enumerate() {
        let slot = if comp == G {
            if let Some(gid) = gspo_gid {
                Some(AtomSlot::Const(gid))
            } else if matches!(slots[G], Some(AtomSlot::Const(_))) {
                // Non-Gspo permutation carries the fixed graph in `effective_graph`.
                None
            } else {
                slots[G]
            }
        } else {
            slots[comp]
        };
        if matches!(slot, Some(AtomSlot::Const(_))) {
            if kc != prefix_len {
                // A constant appeared after a variable column — invalid permutation.
                return None;
            }
            prefix_len += 1;
        }
        resolved[kc] = slot;
    }

    let mut prefix = Vec::with_capacity(prefix_len);
    let mut cols = [AtomCol::GraphFilter; 4];
    for (kc, slot) in resolved.into_iter().enumerate() {
        match slot {
            Some(AtomSlot::Const(id)) => {
                prefix.push(id);
                cols[kc] = AtomCol::Const(id);
            }
            Some(AtomSlot::Var(v)) => {
                cols[kc] = AtomCol::Var(depth_of(v)?);
            }
            None => {
                debug_assert_eq!(order[kc], G);
                cols[kc] = AtomCol::GraphFilter;
            }
        }
    }

    Some(MultiwayAtom {
        perm,
        prefix,
        cols,
        graph: effective_graph,
        graph_col: perm.col_of(G),
        src,
    })
}

/// Abstract slot value of a quad component when extracting a triple pattern from a `ScanSpec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomSlot {
    Const(u64),
    Var(VarId),
}

/// Owned heap bytes allocated when cloning `gf` (nonzero only for `GraphFilter::Set`).
#[inline]
pub(crate) fn graph_filter_clone_bytes(gf: &GraphFilter) -> usize {
    match gf {
        GraphFilter::Set(ids) => ids.len().saturating_mul(std::mem::size_of::<u64>()),
        _ => 0,
    }
}

/// Extract `(slots: [S, P, O, G], effective_graph)` from any `ScanSpec` without cloning
/// owned graph-ID sets during slot inspection.
pub(crate) fn extract_atom_slots(
    spec: &crate::sparql::plan::ScanSpec,
) -> ([Option<AtomSlot>; 4], std::borrow::Cow<'_, GraphFilter>) {
    use crate::index::G;
    let order = spec.perm.order();
    let mut slots: [Option<AtomSlot>; 4] = [None; 4];
    for (kc, &val) in spec.prefix.iter().enumerate() {
        slots[order[kc]] = Some(AtomSlot::Const(val));
    }
    for &(kc, v) in &spec.cols {
        slots[order[kc]] = Some(AtomSlot::Var(v));
    }
    for &(k0, k1) in &spec.eqs {
        if let Some(&(_, v)) = spec.cols.iter().find(|&&(c, _)| c == k0) {
            slots[order[k1]] = Some(AtomSlot::Var(v));
        }
    }
    let graph = if let Some(AtomSlot::Const(gid)) = slots[G] {
        std::borrow::Cow::Owned(GraphFilter::One(gid))
    } else {
        std::borrow::Cow::Borrowed(&spec.graph)
    };
    (slots, graph)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{G, O, P, S};
    use crate::store::{Store, StoreOptions};
    use oxrdf::{NamedNode, Term};

    struct SliceSeek<'a> {
        data: &'a [u64],
        pos: usize,
    }

    impl<'a> SliceSeek<'a> {
        fn new(data: &'a [u64]) -> Self {
            Self { data, pos: 0 }
        }
    }

    impl SortedSeek for SliceSeek<'_> {
        fn key(&self) -> Option<u64> {
            self.data.get(self.pos).copied()
        }

        fn seek(&mut self, target: u64, _ctx: &Ctx) -> Result<Option<u64>> {
            self.pos = gallop_to(self.pos, self.data.len(), |i| self.data[i] < target);
            Ok(self.key())
        }
    }

    #[test]
    fn leapfrog_iter_intersects_k_sorted_slices_including_u64_max() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());

        let a = [1, 3, 5, 7, 10, 100, u64::MAX - 1, u64::MAX];
        let b = [0, 3, 6, 7, 10, 50, u64::MAX];
        let c = [2, 3, 7, 9, 10, 100, u64::MAX];
        let mut lf = LeapfrogIter::new(vec![
            SliceSeek::new(&a),
            SliceSeek::new(&b),
            SliceSeek::new(&c),
        ]);
        let mut got = Vec::new();
        let mut cur = lf.init(&ctx).unwrap();
        while let Some(v) = cur {
            got.push(v);
            cur = lf.next_match(&ctx).unwrap();
        }
        assert_eq!(got, vec![3, 7, 10, u64::MAX]);

        // Empty intersection
        let d = [1, 2, 4];
        let e = [3, 5, 6];
        let mut lf2 = LeapfrogIter::new(vec![SliceSeek::new(&d), SliceSeek::new(&e)]);
        assert_eq!(lf2.init(&ctx).unwrap(), None);
    }

    fn iri(s: &str) -> NamedNode {
        NamedNode::new(s).unwrap()
    }

    fn insert_strs(store: &Store, quads: &[(String, String, String, Option<String>)]) {
        let mut tx = store.write();
        for (s, p, o, g) in quads {
            let sid = tx.intern(&Term::NamedNode(iri(s))).unwrap();
            let pid = tx.intern(&Term::NamedNode(iri(p))).unwrap();
            let oid = tx.intern(&Term::NamedNode(iri(o))).unwrap();
            let gid = match g {
                Some(gn) => tx.intern(&Term::NamedNode(iri(gn))).unwrap(),
                None => Id::DEFAULT_GRAPH,
            };
            tx.insert([sid, pid, oid, gid]).unwrap();
        }
        tx.commit().unwrap();
    }

    fn delete_strs(store: &Store, quads: &[(String, String, String, Option<String>)]) {
        let mut tx = store.write();
        for (s, p, o, g) in quads {
            let sid = tx.intern(&Term::NamedNode(iri(s))).unwrap();
            let pid = tx.intern(&Term::NamedNode(iri(p))).unwrap();
            let oid = tx.intern(&Term::NamedNode(iri(o))).unwrap();
            let gid = match g {
                Some(gn) => tx.intern(&Term::NamedNode(iri(gn))).unwrap(),
                None => Id::DEFAULT_GRAPH,
            };
            tx.delete([sid, pid, oid, gid]).unwrap();
        }
        tx.commit().unwrap();
    }

    fn q(s: &str, p: &str, o: &str, g: Option<&str>) -> (String, String, String, Option<String>) {
        (s.into(), p.into(), o.into(), g.map(Into::into))
    }

    #[test]
    fn perm_trie_cursor_handles_base_delta_deletions_and_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut base_quads = Vec::new();
        for i in 0..50 {
            base_quads.push(q(
                &format!("http://ex/n{i}"),
                "http://ex/p",
                &format!("http://ex/n{}", (i + 1) % 50),
                None,
            ));
            base_quads.push(q(
                &format!("http://ex/n{i}"),
                "http://ex/p",
                &format!("http://ex/n{}", (i + 2) % 50),
                Some("http://ex/g1"),
            ));
        }
        insert_strs(&store, &base_quads);
        store.compact().unwrap();

        // Now add delta insertions and deletions on top of compacted base
        delete_strs(
            &store,
            &[q("http://ex/n10", "http://ex/p", "http://ex/n11", None)],
        );
        insert_strs(
            &store,
            &[q("http://ex/n10", "http://ex/p", "http://ex/n25", None)],
        );

        let snap = store.snapshot();
        let ctx = Ctx::new(snap.clone());
        let p_id = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p")))
            .unwrap()
            .0;
        let g1_id = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/g1")))
            .unwrap()
            .0;

        // Default graph scan via PermTrieCursor: n10 -> only n25 (n11 deleted)
        let atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_id)),
                Some(AtomSlot::Var(1)),
                None,
            ],
            GraphFilter::Default,
            &[0, 1],
            None,
        )
        .unwrap();
        let mut cur = PermTrieCursor::new(&snap, atom);
        let n10 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/n10")))
            .unwrap()
            .0;
        let n11 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/n11")))
            .unwrap()
            .0;
        let n25 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/n25")))
            .unwrap()
            .0;

        let mut pinned = 0u64;
        let mut noop = |_: u64| Ok(());
        let mut budget = DecodeBudget {
            base_bytes: 0,
            pinned_bytes: &mut pinned,
            account: &mut noop,
        };
        let s_found = cur.open_level(&snap, 1, 1, &[], &ctx, &mut budget).unwrap();
        assert!(s_found.is_some());
        let s_n10 = cur.seek_val(&snap, n10, &ctx, &mut budget).unwrap();
        assert_eq!(s_n10, Some(n10));

        // Open object level under s = n10
        let mut objs = Vec::new();
        let mut o_cur = cur
            .open_level(&snap, 2, 1, &[n10], &ctx, &mut budget)
            .unwrap();
        while let Some(o) = o_cur {
            objs.push(o);
            o_cur = match o.checked_add(1) {
                Some(next) => cur.seek_val(&snap, next, &ctx, &mut budget).unwrap(),
                None => None,
            };
        }
        assert_eq!(
            objs,
            vec![n25],
            "deleted n11 must be absent and inserted n25 present"
        );
        assert!(!objs.contains(&n11));

        // Named graph g1 scan via PermTrieCursor: n10 -> n12
        let atom_g1 = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_id)),
                Some(AtomSlot::Var(1)),
                None,
            ],
            GraphFilter::One(g1_id),
            &[0, 1],
            None,
        )
        .unwrap();
        let mut cur_g1 = PermTrieCursor::new(&snap, atom_g1);
        let n12 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/n12")))
            .unwrap()
            .0;
        assert_eq!(
            cur_g1
                .open_level(&snap, 2, 1, &[n10], &ctx, &mut budget)
                .unwrap(),
            Some(n12)
        );
        assert_eq!(
            cur_g1.seek_val(&snap, n12 + 1, &ctx, &mut budget).unwrap(),
            None
        );
    }

    #[test]
    fn leapfrog_join_triangle_resumes_across_batch_sizes() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        // Plant 15 triangles (i, i+1, i+2) plus noise edges
        for i in 0..15 {
            let a = format!("http://ex/a{i}");
            let b = format!("http://ex/b{i}");
            let c = format!("http://ex/c{i}");
            quads.push(q(&a, "http://ex/p1", &b, None));
            quads.push(q(&b, "http://ex/p2", &c, None));
            quads.push(q(&c, "http://ex/p3", &a, None));
            // Noise open paths that don't close
            quads.push(q(&a, "http://ex/p1", &format!("http://ex/nb{i}"), None));
            quads.push(q(
                &format!("http://ex/nb{i}"),
                "http://ex/p2",
                &format!("http://ex/nc{i}"),
                None,
            ));
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();
        let ctx = Ctx::new(snap.clone());
        let p1 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p1")))
            .unwrap()
            .0;
        let p2 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p2")))
            .unwrap()
            .0;
        let p3 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p3")))
            .unwrap()
            .0;

        let vars = vec![0, 1, 2];
        let atoms = vec![
            build_atom(
                [
                    Some(AtomSlot::Var(0)),
                    Some(AtomSlot::Const(p1)),
                    Some(AtomSlot::Var(1)),
                    None,
                ],
                GraphFilter::Default,
                &vars,
                None,
            )
            .unwrap(),
            build_atom(
                [
                    Some(AtomSlot::Var(1)),
                    Some(AtomSlot::Const(p2)),
                    Some(AtomSlot::Var(2)),
                    None,
                ],
                GraphFilter::Default,
                &vars,
                None,
            )
            .unwrap(),
            build_atom(
                [
                    Some(AtomSlot::Var(2)),
                    Some(AtomSlot::Const(p3)),
                    Some(AtomSlot::Var(0)),
                    None,
                ],
                GraphFilter::Default,
                &vars,
                None,
            )
            .unwrap(),
        ];
        let spec = MultiwayJoinSpec {
            vars: vars.clone(),
            atoms,
        };

        // Run with batch cap 1, 2, 7, 100 and verify identical sorted output of 15 triangles
        let mut baseline: Option<Vec<[Id; 3]>> = None;
        for cap in [1, 2, 7, 100] {
            let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
            let mut join = LeapfrogJoin::new(&snap, &spec, base);
            let mut rows = Vec::new();
            loop {
                let mut t = Table::new(vars.clone());
                for col in &mut t.cols {
                    col.reserve(cap);
                }
                let done = join.fill_batch(&ctx, &mut t, cap, &mut |_| Ok(())).unwrap();
                for r in 0..t.len {
                    rows.push([t.cols[0][r], t.cols[1][r], t.cols[2][r]]);
                }
                if done {
                    break;
                }
            }
            assert_eq!(rows.len(), 15, "cap {cap}");
            assert!(
                rows.is_sorted(),
                "output must be lexicographically sorted for cap {cap}"
            );
            match &baseline {
                Some(b) => assert_eq!(&rows, b, "cap {cap} differs from baseline"),
                None => baseline = Some(rows),
            }
        }
        // Verify P3: pulling twice into the SAME nonempty Table appends at most `cap` rows per call.
        {
            let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
            let mut join = LeapfrogJoin::new(&snap, &spec, base);
            let mut t = Table::new(vars.clone());
            for col in &mut t.cols {
                col.reserve(15);
            }
            assert!(!join.fill_batch(&ctx, &mut t, 3, &mut |_| Ok(())).unwrap());
            assert_eq!(t.len, 3, "first pull should append 3 rows");
            assert!(!join.fill_batch(&ctx, &mut t, 4, &mut |_| Ok(())).unwrap());
            assert_eq!(
                t.len, 7,
                "second pull into nonempty table must append 4 additional rows (not 3 + 4)"
            );
            assert!(join.fill_batch(&ctx, &mut t, 100, &mut |_| Ok(())).unwrap());
            assert_eq!(t.len, 15, "final pull completes all 15 rows");
        }
        let _ = (S, P, O, G);
    }

    #[test]
    fn perm_trie_cursor_spans_multiple_segments_and_handles_repeated_vars_and_graph_sets() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        // Insert > 6,000 triples so compacted base spans >= 3 segments of 2048 rows
        let mut quads = Vec::new();
        for i in 0..3500 {
            let s = format!("http://ex/v{i:04}");
            let o = format!("http://ex/v{:04}", (i + 1) % 3500);
            quads.push(q(&s, "http://ex/e", &o, None));
            if i % 100 == 0 {
                // Self-loop in default graph
                quads.push(q(&s, "http://ex/e", &s, None));
            }
            if i % 500 == 0 {
                // Multi-graph duplicate across g1, g2, g3
                quads.push(q(&s, "http://ex/e", &o, Some("http://ex/g1")));
                quads.push(q(&s, "http://ex/e", &o, Some("http://ex/g2")));
                quads.push(q(&s, "http://ex/e", &o, Some("http://ex/g3")));
            }
        }
        insert_strs(&store, &quads);
        store.compact().unwrap();

        // Delta delete self-loop on v0500, delta insert self-loop on v0501
        delete_strs(
            &store,
            &[q("http://ex/v0500", "http://ex/e", "http://ex/v0500", None)],
        );
        insert_strs(
            &store,
            &[q("http://ex/v0501", "http://ex/e", "http://ex/v0501", None)],
        );

        let snap = store.snapshot();
        let ctx = Ctx::new(snap.clone());
        let p_e = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/e")))
            .unwrap()
            .0;
        let g1 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/g1")))
            .unwrap()
            .0;
        let g3 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/g3")))
            .unwrap()
            .0;

        // 1. Repeated variable atom `?x :e ?x` in Default graph -> 35 - 1 + 1 = 35 self-loops
        let self_atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_e)),
                Some(AtomSlot::Var(0)),
                None,
            ],
            GraphFilter::Default,
            &[0],
            None,
        )
        .unwrap();
        let spec = MultiwayJoinSpec {
            vars: vec![0],
            atoms: vec![self_atom],
        };
        let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
        let mut join = LeapfrogJoin::new(&snap, &spec, base);
        let mut t = Table::new(vec![0]);
        assert!(
            join.fill_batch(&ctx, &mut t, 1000, &mut |_| Ok(()))
                .unwrap()
        );
        assert_eq!(t.len, 35);
        let v0500 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/v0500")))
            .unwrap();
        let v0501 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/v0501")))
            .unwrap();
        assert!(!t.cols[0].contains(&v0500));
        assert!(t.cols[0].contains(&v0501));

        // 2. GraphFilter::Set([g1, g3]) deduplicates across g1 & g3 (7 edges total)
        let mut gset = vec![g1, g3];
        gset.sort_unstable();
        let set_atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_e)),
                Some(AtomSlot::Var(1)),
                None,
            ],
            GraphFilter::Set(gset.clone()),
            &[0, 1],
            None,
        )
        .unwrap();
        let spec_set = MultiwayJoinSpec {
            vars: vec![0, 1],
            atoms: vec![set_atom],
        };
        let base_set = LeapfrogJoin::estimated_state_bytes(&snap, &spec_set, false);
        let mut join_set = LeapfrogJoin::new(&snap, &spec_set, base_set);
        let mut t_set = Table::new(vec![0, 1]);
        assert!(
            join_set
                .fill_batch(&ctx, &mut t_set, 1000, &mut |_| Ok(()))
                .unwrap()
        );
        assert_eq!(t_set.len, 7, "multi-graph set must dedup identical (s,p,o)");

        // 3. Named graph variable `GRAPH ?g { ?x :e ?y }` with Set([g1, g3]) -> 14 rows (7 * 2 graphs)
        let gvar_atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_e)),
                Some(AtomSlot::Var(1)),
                Some(AtomSlot::Var(2)),
            ],
            GraphFilter::Set(gset),
            &[0, 1, 2],
            None,
        )
        .unwrap();
        let spec_gv = MultiwayJoinSpec {
            vars: vec![0, 1, 2],
            atoms: vec![gvar_atom],
        };
        let base_gv = LeapfrogJoin::estimated_state_bytes(&snap, &spec_gv, false);
        let mut join_gv = LeapfrogJoin::new(&snap, &spec_gv, base_gv);
        let mut t_gv = Table::new(vec![0, 1, 2]);
        assert!(
            join_gv
                .fill_batch(&ctx, &mut t_gv, 1000, &mut |_| Ok(()))
                .unwrap()
        );
        assert_eq!(t_gv.len, 14, "GRAPH ?g over 2 graphs must emit both");
    }

    #[test]
    fn leapfrog_join_respects_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        for i in 0..200 {
            let a = format!("http://ex/a{i}");
            let b = format!("http://ex/b{i}");
            let c = format!("http://ex/c{i}");
            quads.push(q(&a, "http://ex/p1", &b, None));
            quads.push(q(&b, "http://ex/p2", &c, None));
            quads.push(q(&c, "http://ex/p3", &a, None));
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();
        let ctx = Ctx::new(snap.clone());
        let p1 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p1")))
            .unwrap()
            .0;
        let p2 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p2")))
            .unwrap()
            .0;
        let p3 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p3")))
            .unwrap()
            .0;

        let vars = vec![0, 1, 2];
        let spec = MultiwayJoinSpec {
            vars: vars.clone(),
            atoms: vec![
                build_atom(
                    [
                        Some(AtomSlot::Var(0)),
                        Some(AtomSlot::Const(p1)),
                        Some(AtomSlot::Var(1)),
                        None,
                    ],
                    GraphFilter::Default,
                    &vars,
                    None,
                )
                .unwrap(),
                build_atom(
                    [
                        Some(AtomSlot::Var(1)),
                        Some(AtomSlot::Const(p2)),
                        Some(AtomSlot::Var(2)),
                        None,
                    ],
                    GraphFilter::Default,
                    &vars,
                    None,
                )
                .unwrap(),
                build_atom(
                    [
                        Some(AtomSlot::Var(2)),
                        Some(AtomSlot::Const(p3)),
                        Some(AtomSlot::Var(0)),
                        None,
                    ],
                    GraphFilter::Default,
                    &vars,
                    None,
                )
                .unwrap(),
            ],
        };
        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
        let mut join = LeapfrogJoin::new(&snap, &spec, base);
        let mut t = Table::new(vars);
        let err = join.fill_batch(&ctx, &mut t, 100, &mut |_| Ok(()));
        assert!(
            matches!(err, Err(crate::error::Error::Cancelled)),
            "{err:?}"
        );
    }

    fn run_eager(
        snap: &Arc<Snapshot>,
        query: &str,
        opt: crate::sparql::Optimizations,
    ) -> (Vec<Vec<String>>, crate::sparql::PlanInfo) {
        let opts = crate::sparql::QueryOptions {
            optimizations: Some(opt),
            no_cache: true,
            ..Default::default()
        };
        let res = crate::sparql::query(snap.clone(), query, &opts)
            .unwrap_or_else(|e| panic!("eager query failed: {e}\n{query}"));
        let plan = res.plan().clone();
        let mut rows: Vec<Vec<String>> = res
            .test_application_rows()
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|c| c.map_or_else(|| "UNDEF".into(), |t| t.to_string()))
                    .collect()
            })
            .collect();
        rows.sort();
        (rows, plan)
    }

    fn run_streaming_strict(
        snap: &Arc<Snapshot>,
        query: &str,
        opt: crate::sparql::Optimizations,
        batch_rows: usize,
    ) -> (Vec<Vec<String>>, crate::sparql::CursorPlan) {
        let opts = crate::sparql::QueryOptions {
            optimizations: Some(opt),
            no_cache: true,
            ..Default::default()
        };
        let copts = crate::sparql::CursorOptions {
            batch_rows,
            fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let exec = crate::sparql::query_cursor(snap.clone(), query, &opts, &copts)
            .unwrap_or_else(|e| panic!("strict cursor open failed: {e}\n{query}"));
        let crate::sparql::QueryExecution::Select(mut cur) = exec else {
            panic!("expected Select cursor");
        };
        let mut rows = Vec::new();
        while let Some(batch) = cur
            .next_batch()
            .unwrap_or_else(|e| panic!("strict cursor pull failed: {e}\n{query}"))
        {
            for r in 0..batch.len() {
                let mut row = Vec::with_capacity(batch.width());
                for c in 0..batch.width() {
                    let term = batch.term(r, c).unwrap();
                    row.push(term.map_or_else(|| "UNDEF".into(), |t| t.as_term().to_string()));
                }
                rows.push(row);
            }
        }
        rows.sort();
        let cplan = cur.plan().clone();
        assert!(
            !cplan.has_materialization(),
            "strict cursor plan must not materialize: {cplan:?}"
        );
        (rows, cplan)
    }

    fn has_op(info: &crate::sparql::PlanInfo, name: &str) -> bool {
        info.operator == name || info.children.iter().any(|c| has_op(c, name))
    }

    fn cursor_has_op(info: &crate::sparql::CursorPlan, name: &str) -> bool {
        info.operator.operator == name || info.children.iter().any(|c| cursor_has_op(c, name))
    }

    #[test]
    fn multiway_join_matches_binary_across_cyclic_shapes() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        // 4-cliques on nodes 0..4 and 10..14
        for base in [0, 10] {
            for i in 0..4 {
                for j in 0..4 {
                    if i != j {
                        quads.push(q(
                            &format!("http://ex/n{}", base + i),
                            "http://ex/e",
                            &format!("http://ex/n{}", base + j),
                            None,
                        ));
                    }
                }
            }
        }
        // Bowtie triangles sharing hub n20
        for (a, b, c) in [
            ("n20", "n21", "n22"),
            ("n20", "n23", "n24"),
            ("n20", "n25", "n26"),
        ] {
            quads.push(q(
                &format!("http://ex/{a}"),
                "http://ex/p1",
                &format!("http://ex/{b}"),
                None,
            ));
            quads.push(q(
                &format!("http://ex/{b}"),
                "http://ex/p2",
                &format!("http://ex/{c}"),
                None,
            ));
            quads.push(q(
                &format!("http://ex/{c}"),
                "http://ex/p3",
                &format!("http://ex/{a}"),
                None,
            ));
            quads.push(q(
                &format!("http://ex/{a}"),
                "http://ex/q1",
                &format!("http://ex/{b}"),
                None,
            ));
            quads.push(q(
                &format!("http://ex/{b}"),
                "http://ex/q2",
                &format!("http://ex/{c}"),
                None,
            ));
            quads.push(q(
                &format!("http://ex/{c}"),
                "http://ex/q3",
                &format!("http://ex/{a}"),
                None,
            ));
        }
        // LUBM q2/q9 typed triangle + extra star properties
        for i in 0..8 {
            let x = format!("http://ex/s{i}");
            let y = format!("http://ex/u{}", i % 3);
            let z = format!("http://ex/d{}", i % 4);
            quads.push(q(
                &x,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://ex/Student",
                None,
            ));
            quads.push(q(
                &y,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://ex/University",
                None,
            ));
            quads.push(q(
                &z,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://ex/Department",
                None,
            ));
            quads.push(q(&x, "http://ex/memberOf", &z, None));
            quads.push(q(&z, "http://ex/subOrgOf", &y, None));
            if i % 2 == 0 {
                quads.push(q(&x, "http://ex/degreeFrom", &y, None));
                quads.push(q(
                    &x,
                    "http://ex/caption",
                    &format!("http://ex/cap{i}"),
                    None,
                ));
            }
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();

        let queries = [
            // Triangle
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }",
            // 4-clique
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c ?d WHERE { \
                ?a ex:e ?b . ?b ex:e ?c . ?c ex:e ?d . ?d ex:e ?a . ?a ex:e ?c . ?b ex:e ?d }",
            // Bowtie sharing ?hub
            "PREFIX ex: <http://ex/> SELECT ?hub ?b1 ?c1 ?b2 ?c2 WHERE { \
                ?hub ex:p1 ?b1 . ?b1 ex:p2 ?c1 . ?c1 ex:p3 ?hub . \
                ?hub ex:q1 ?b2 . ?b2 ex:q2 ?c2 . ?c2 ex:q3 ?hub }",
            // LUBM q2 shape (triangle + 3 unary rdf:type constraints)
            "PREFIX ex: <http://ex/> SELECT ?x ?y ?z WHERE { \
                ?x a ex:Student . ?y a ex:University . ?z a ex:Department . \
                ?x ex:memberOf ?z . ?z ex:subOrgOf ?y . ?x ex:degreeFrom ?y }",
            // WatDiv C-like shape: cyclic core + dangling star leaf + OPTIONAL
            "PREFIX ex: <http://ex/> SELECT ?x ?y ?z ?cap WHERE { \
                ?x ex:memberOf ?z . ?z ex:subOrgOf ?y . ?x ex:degreeFrom ?y . \
                OPTIONAL { ?x ex:caption ?cap } }",
        ];

        let no_mw = crate::sparql::Optimizations::ALL
            .disable("multiway_join")
            .unwrap();
        for query in queries {
            let (expected, bin_plan) = run_eager(&snap, query, no_mw);
            assert!(
                !has_op(&bin_plan, "MultiwayJoin"),
                "disabled switch must not use MultiwayJoin"
            );
            assert!(
                !expected.is_empty(),
                "fixture should produce answers: {query}"
            );

            crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
            let (eager_rows, eager_plan) =
                run_eager(&snap, query, crate::sparql::Optimizations::ALL);
            let (stream_rows, stream_plan) =
                run_streaming_strict(&snap, query, crate::sparql::Optimizations::ALL, 3);
            crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));

            assert!(
                has_op(&eager_plan, "MultiwayJoin"),
                "expected MultiwayJoin in eager plan for {query}: {eager_plan:?}"
            );
            assert!(
                cursor_has_op(&stream_plan, "MultiwayJoin"),
                "expected MultiwayJoin in strict streaming plan for {query}: {stream_plan:?}"
            );
            assert_eq!(eager_rows, expected, "eager mismatch for: {query}");
            assert_eq!(stream_rows, expected, "streaming mismatch for: {query}");
        }
    }

    #[test]
    fn multiway_join_delta_overlay_deletions_named_graphs_and_multiset_duplication() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut base = Vec::new();
        for i in 0..10 {
            let a = format!("http://ex/a{i}");
            let b = format!("http://ex/b{i}");
            let c = format!("http://ex/c{i}");
            base.push(q(&a, "http://ex/p1", &b, None));
            base.push(q(&b, "http://ex/p2", &c, None));
            base.push(q(&c, "http://ex/p3", &a, None));
            if i < 5 {
                for gn in ["http://ex/g1", "http://ex/g2"] {
                    base.push(q(&a, "http://ex/p1", &b, Some(gn)));
                    base.push(q(&b, "http://ex/p2", &c, Some(gn)));
                    base.push(q(&c, "http://ex/p3", &a, Some(gn)));
                }
            }
        }
        insert_strs(&store, &base);
        store.compact().unwrap();

        // Delta delete breaks triangle 3 in default graph and triangle 2 in g1;
        // Delta insert creates new triangle 99 in default graph and g2!
        delete_strs(
            &store,
            &[
                q("http://ex/b3", "http://ex/p2", "http://ex/c3", None),
                q(
                    "http://ex/b2",
                    "http://ex/p2",
                    "http://ex/c2",
                    Some("http://ex/g1"),
                ),
            ],
        );
        insert_strs(
            &store,
            &[
                q("http://ex/a99", "http://ex/p1", "http://ex/b99", None),
                q("http://ex/b99", "http://ex/p2", "http://ex/c99", None),
                q("http://ex/c99", "http://ex/p3", "http://ex/a99", None),
                q(
                    "http://ex/a99",
                    "http://ex/p1",
                    "http://ex/b99",
                    Some("http://ex/g2"),
                ),
                q(
                    "http://ex/b99",
                    "http://ex/p2",
                    "http://ex/c99",
                    Some("http://ex/g2"),
                ),
                q(
                    "http://ex/c99",
                    "http://ex/p3",
                    "http://ex/a99",
                    Some("http://ex/g2"),
                ),
            ],
        );
        let snap = store.snapshot();

        let queries = [
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }",
            // GRAPH ?g projecting away ?g -> must preserve duplicate multiplicity (2x for triangles in both g1 & g2)!
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { GRAPH ?g { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a } }",
            "PREFIX ex: <http://ex/> SELECT ?g ?a ?b ?c WHERE { GRAPH ?g { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a } }",
            // FROM <g1> FROM <g2> merged default graph -> must dedup identical triples across g1 & g2!
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c FROM <http://ex/g1> FROM <http://ex/g2> WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }",
            // VALUES with duplicate rows joined onto triangle -> must preserve duplicate multiplicity!
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { VALUES ?a { ex:a0 ex:a0 ex:a99 } ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }",
        ];

        let no_mw = crate::sparql::Optimizations::ALL
            .disable("multiway_join")
            .unwrap();
        for query in queries {
            let (expected, _) = run_eager(&snap, query, no_mw);
            crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
            let (eager_rows, eager_plan) =
                run_eager(&snap, query, crate::sparql::Optimizations::ALL);
            let (stream_rows, _) =
                run_streaming_strict(&snap, query, crate::sparql::Optimizations::ALL, 5);
            crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));

            assert!(has_op(&eager_plan, "MultiwayJoin"), "{query}");
            assert_eq!(eager_rows, expected, "eager mismatch for: {query}");
            assert_eq!(stream_rows, expected, "streaming mismatch for: {query}");
        }
    }

    #[test]
    fn multiway_join_limit_count_memory_budget_and_cancellation() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        for i in 0..80 {
            let a = format!("http://ex/a{i:03}");
            let b = format!("http://ex/b{i:03}");
            let c = format!("http://ex/c{i:03}");
            quads.push(q(&a, "http://ex/p1", &b, None));
            quads.push(q(&b, "http://ex/p2", &c, None));
            quads.push(q(&c, "http://ex/p3", &a, None));
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();

        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
        let lim_q = "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a } LIMIT 7";
        let (lim_eager, lim_plan) = run_eager(&snap, lim_q, crate::sparql::Optimizations::ALL);
        let (lim_stream, _) =
            run_streaming_strict(&snap, lim_q, crate::sparql::Optimizations::ALL, 3);
        assert!(has_op(&lim_plan, "MultiwayJoin"));
        assert_eq!(lim_eager.len(), 7);
        assert_eq!(lim_stream.len(), 7);

        let cnt_q = "PREFIX ex: <http://ex/> SELECT (COUNT(*) AS ?n) WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }";
        let (cnt_eager, cnt_plan) = run_eager(&snap, cnt_q, crate::sparql::Optimizations::ALL);
        let (cnt_stream, _) =
            run_streaming_strict(&snap, cnt_q, crate::sparql::Optimizations::ALL, 11);
        assert!(has_op(&cnt_plan, "MultiwayJoin"));
        let want_cnt = vec![vec![
            "\"80\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string(),
        ]];
        assert_eq!(cnt_eager, want_cnt);
        assert_eq!(cnt_stream, want_cnt);

        // Tight memory budget refuses cleanly without panic.
        let tight = crate::sparql::QueryOptions {
            max_memory_bytes: Some(256),
            no_cache: true,
            ..Default::default()
        };
        let res = crate::sparql::query(
            snap.clone(),
            "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }",
            &tight,
        );
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));
        assert!(
            matches!(res, Err(crate::error::Error::BudgetExceeded(_))),
            "expected memory budget error, got {:?}",
            res.err()
        );
    }

    #[test]
    fn dpccp_and_star_collapsing_plan_large_bgps_optimally() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        for step in 0..22 {
            for k in 0..3 {
                quads.push(q(
                    &format!("http://ex/c{step}_{k}"),
                    &format!("http://ex/cp{step}"),
                    &format!("http://ex/c{}_{k}", step + 1),
                    None,
                ));
            }
        }
        for h in 0..3 {
            let hub = format!("http://ex/h{h}");
            for sp in 0..8 {
                quads.push(q(
                    &hub,
                    &format!("http://ex/sp{h}_{sp}"),
                    &format!("http://ex/v{h}_{sp}"),
                    None,
                ));
            }
            if h < 2 {
                quads.push(q(
                    &hub,
                    &format!("http://ex/link{h}"),
                    &format!("http://ex/h{}", h + 1),
                    None,
                ));
            }
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();

        // 22-step chain (> 16, planned by DPccp, NOT greedy fallback)
        let mut chain_q = String::from("PREFIX ex: <http://ex/> SELECT ?x0 ?x22 WHERE { ");
        for step in 0..22 {
            chain_q.push_str(&format!("?x{step} ex:cp{step} ?x{} . ", step + 1));
        }
        chain_q.push('}');
        crate::sparql::joinorder::DPCCP_PLANS.with(|n| n.set(0));
        let (rows, _) = run_eager(&snap, &chain_q, crate::sparql::Optimizations::ALL);
        let dpccp_built = crate::sparql::joinorder::DPCCP_PLANS.with(std::cell::Cell::get);
        assert_eq!(rows.len(), 3);
        assert!(
            dpccp_built > 0,
            "22-step chain must be planned by DPccp rather than greedy fallback"
        );

        // 26-pattern multi-star BGP (star-collapsing + DP)
        let mut star_q = String::from("PREFIX ex: <http://ex/> SELECT ?h0 ?h1 ?h2 WHERE { ");
        for h in 0..3 {
            for sp in 0..8 {
                star_q.push_str(&format!("?h{h} ex:sp{h}_{sp} ?v{h}_{sp} . "));
            }
            if h < 2 {
                star_q.push_str(&format!("?h{h} ex:link{h} ?h{} . ", h + 1));
            }
        }
        star_q.push('}');
        let (star_rows, _) = run_eager(&snap, &star_q, crate::sparql::Optimizations::ALL);
        assert_eq!(star_rows.len(), 1);
    }

    fn find_op<'a>(
        info: &'a crate::sparql::PlanInfo,
        name: &str,
    ) -> Option<&'a crate::sparql::PlanInfo> {
        if info.operator == name {
            return Some(info);
        }
        info.children.iter().find_map(|c| find_op(c, name))
    }

    fn find_cursor_op<'a>(
        info: &'a crate::sparql::CursorPlan,
        name: &str,
    ) -> Option<&'a crate::sparql::PlanInfo> {
        if info.operator.operator == name {
            return Some(&info.operator);
        }
        info.children.iter().find_map(|c| find_cursor_op(c, name))
    }

    /// Regression for P1 #1: GSPO physical layout is `[G, S, P, O]`, so column 3 is `O`
    /// (not `G`) and repeated SPO variables spanning `(P, O)` must be enforced; also covers
    /// SPO-permutation atoms where column 3 (`G`) echoes the final SPO variable.
    #[test]
    fn gspo_repeated_spo_variable_and_spo_perm_graph_echo() {
        let store = Store::in_memory(StoreOptions::default());
        let g = Some("urn:g");
        // Exact fixture from Sol Review r1: no triple in <urn:g> has P == O, so the
        // query must return empty (previously GSPO skipped enforcing col 3 == col 2).
        insert_strs(
            &store,
            &[
                q("http://ex/a", "http://ex/u", "http://ex/b", g),
                q("http://ex/u", "urn:p", "http://ex/c", g),
                q("http://ex/u", "urn:p", "http://ex/d", g),
                q("http://ex/c", "urn:q", "http://ex/a", g),
                q("http://ex/d", "urn:q", "http://ex/a", g),
            ],
        );
        let snap = store.snapshot();
        let query =
            "SELECT ?x ?y ?z WHERE { GRAPH <urn:g> { ?x ?y ?y . ?y <urn:p> ?z . ?z <urn:q> ?x } }";

        // 1. Query-level eager + strict streaming cursor with MultiwayJoin forced.
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
        let (eager_rows, eager_plan) = run_eager(&snap, query, crate::sparql::Optimizations::ALL);
        let (stream_rows, stream_plan) =
            run_streaming_strict(&snap, query, crate::sparql::Optimizations::ALL, 2);
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));

        let mw_eager = find_op(&eager_plan, "MultiwayJoin")
            .unwrap_or_else(|| panic!("expected MultiwayJoin in eager plan: {eager_plan:?}"));
        let mw_stream = find_cursor_op(&stream_plan, "MultiwayJoin")
            .unwrap_or_else(|| panic!("expected MultiwayJoin in cursor plan: {stream_plan:?}"));
        assert_eq!(mw_eager.columns, vec!["x", "y", "z"]);
        assert_eq!(mw_stream.columns, vec!["x", "y", "z"]);
        assert!(
            eager_rows.is_empty(),
            "GSPO repeated SPO var must return empty, got {eager_rows:?}"
        );
        assert!(
            stream_rows.is_empty(),
            "streaming GSPO repeated SPO var must return empty, got {stream_rows:?}"
        );

        // 2. Direct kernel check pinning order `[?x, ?y, ?z]` on `Perm::Gspo`.
        let g_id = snap.lookup_term(&Term::NamedNode(iri("urn:g"))).unwrap().0;
        let p_id = snap.lookup_term(&Term::NamedNode(iri("urn:p"))).unwrap().0;
        let q_id = snap.lookup_term(&Term::NamedNode(iri("urn:q"))).unwrap().0;
        let vars = vec![0, 1, 2]; // [?x, ?y, ?z]
        let a0 = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Var(1)),
                Some(AtomSlot::Var(1)),
                Some(AtomSlot::Const(g_id)),
            ],
            GraphFilter::One(g_id),
            &vars,
            None,
        )
        .unwrap();
        assert_eq!(a0.perm, Perm::Gspo);
        assert_eq!(a0.graph_col, 0);
        let a1 = build_atom(
            [
                Some(AtomSlot::Var(1)),
                Some(AtomSlot::Const(p_id)),
                Some(AtomSlot::Var(2)),
                Some(AtomSlot::Const(g_id)),
            ],
            GraphFilter::One(g_id),
            &vars,
            None,
        )
        .unwrap();
        let a2 = build_atom(
            [
                Some(AtomSlot::Var(2)),
                Some(AtomSlot::Const(q_id)),
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(g_id)),
            ],
            GraphFilter::One(g_id),
            &vars,
            None,
        )
        .unwrap();
        let spec = MultiwayJoinSpec {
            vars: vars.clone(),
            atoms: vec![a0, a1, a2],
        };
        let ctx = Ctx::new(snap.clone());
        let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
        let mut join = LeapfrogJoin::new(&snap, &spec, base);
        let mut t = Table::new(vars);
        assert!(join.fill_batch(&ctx, &mut t, 64, &mut |_| Ok(())).unwrap());
        assert_eq!(t.len, 0, "pinned GSPO [?x, ?y, ?z] kernel must emit 0 rows");

        // 3. Add a genuine matching cycle (:a2, :u2, :u2) + (:u2, urn:p, :c2) + (:c2, urn:q, :a2)
        // and verify both eager and streaming emit exactly that 1 match.
        insert_strs(
            &store,
            &[
                q("http://ex/a2", "http://ex/u2", "http://ex/u2", g),
                q("http://ex/u2", "urn:p", "http://ex/c2", g),
                q("http://ex/c2", "urn:q", "http://ex/a2", g),
            ],
        );
        let snap2 = store.snapshot();
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
        let (eager2, _) = run_eager(&snap2, query, crate::sparql::Optimizations::ALL);
        let (stream2, _) =
            run_streaming_strict(&snap2, query, crate::sparql::Optimizations::ALL, 2);
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));
        let want = vec![vec![
            "<http://ex/a2>".to_string(),
            "<http://ex/u2>".to_string(),
            "<http://ex/c2>".to_string(),
        ]];
        assert_eq!(eager2, want);
        assert_eq!(stream2, want);

        // 4. Direct kernel check for SPO-perm where G (col 3) echoes the final SPO var (`d_g == current_depth`):
        // `GRAPH ?y { ?x <urn:p> ?y }` with order `[?x, ?y]`.
        let store_echo = Store::in_memory(StoreOptions::default());
        insert_strs(
            &store_echo,
            &[
                q("http://ex/s1", "urn:p", "urn:g1", Some("urn:g2")), // mismatch: O != G
                q("http://ex/s1", "urn:p", "urn:g1", Some("urn:g1")), // match: O == G
                q("http://ex/s1", "urn:p", "urn:g2", Some("urn:g3")), // mismatch: O != G
                q("http://ex/s2", "urn:p", "urn:g2", Some("urn:g1")), // mismatch: O != G (k[3] < v)
                q("http://ex/s2", "urn:p", "urn:g2", Some("urn:g2")), // match: O == G after earlier graph
            ],
        );
        let snap_echo = store_echo.snapshot();
        let p_echo = snap_echo
            .lookup_term(&Term::NamedNode(iri("urn:p")))
            .unwrap()
            .0;
        let s1 = snap_echo
            .lookup_term(&Term::NamedNode(iri("http://ex/s1")))
            .unwrap();
        let s2 = snap_echo
            .lookup_term(&Term::NamedNode(iri("http://ex/s2")))
            .unwrap();
        let g1 = snap_echo
            .lookup_term(&Term::NamedNode(iri("urn:g1")))
            .unwrap();
        let g2 = snap_echo
            .lookup_term(&Term::NamedNode(iri("urn:g2")))
            .unwrap();
        let echo_vars = vec![0, 1]; // [?x, ?y]
        let echo_atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_echo)),
                Some(AtomSlot::Var(1)),
                Some(AtomSlot::Var(1)),
            ],
            GraphFilter::Named,
            &echo_vars,
            None,
        )
        .unwrap();
        assert_eq!(echo_atom.graph_col, 3);
        let echo_spec = MultiwayJoinSpec {
            vars: echo_vars.clone(),
            atoms: vec![echo_atom],
        };
        let ctx_echo = Ctx::new(snap_echo.clone());
        let base_echo = LeapfrogJoin::estimated_state_bytes(&snap_echo, &echo_spec, false);
        let mut join_echo = LeapfrogJoin::new(&snap_echo, &echo_spec, base_echo);
        let mut t_echo = Table::new(echo_vars);
        assert!(
            join_echo
                .fill_batch(&ctx_echo, &mut t_echo, 64, &mut |_| Ok(()))
                .unwrap()
        );
        let mut got: Vec<(Id, Id)> = (0..t_echo.len)
            .map(|r| (t_echo.cols[0][r], t_echo.cols[1][r]))
            .collect();
        got.sort();
        let mut expected = vec![(s1, g1), (s2, g2)];
        expected.sort();
        assert_eq!(
            got, expected,
            "SPO-perm echoed graph variable at final SPO depth must enforce k[3] == v"
        );
    }

    /// Regression for P1 #2 & P3: DPccp admits CSG lists, complement-pair buckets,
    /// current-union alternatives, finalized entry/distinct arrays, and finalized subset
    /// tables against planner reservations, targeting each distinct growth site explicitly
    /// and returning all credit to baseline on refusal.
    #[test]
    fn dpccp_budget_refusals_at_pair_and_state_growth() {
        use crate::access::{GraphAccess, Preparation};
        use crate::sparql::joinorder::{
            DPCCP_CSG_PHASE, DPCCP_CUR_PHASE, DPCCP_PAIRS_PHASE, DPCCP_STATE_PHASE,
            DPCCP_TABLE_PHASE,
        };
        use crate::task::Control;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::new();
        for gname in ["urn:g1", "urn:g2"] {
            for step in 0..20 {
                quads.push(q(
                    &format!("http://ex/n{step}"),
                    &format!("http://ex/p{step}"),
                    &format!("http://ex/n{}", step + 1),
                    Some(gname),
                ));
            }
        }
        insert_strs(&store, &quads);

        // `BIND(?x0 AS ?first)` makes the GRAPH group non-simple so checked branch planning
        // runs with per-branch `Preparation` reservations.
        let mut query =
            String::from("PREFIX ex: <http://ex/> SELECT ?g ?x0 ?x20 WHERE { GRAPH ?g { ");
        for step in 0..20 {
            query.push_str(&format!("?x{step} ex:p{step} ?x{} . ", step + 1));
        }
        query.push_str("BIND(?x0 AS ?first) } }");

        // Each phase is emitted EXCLUSIVELY at its corresponding growth site (never on
        // zero-byte setup or unrelated headers):
        // - `DPCCP_CSG_PHASE` @ hit 3: 4th `csgs` reallocation.
        // - `DPCCP_PAIRS_PHASE` @ hit 20: strictly past all 19 initial size-bucket
        //   allocations (`sz in 2..=20`), guaranteeing an existing pair bucket doubles.
        // - `DPCCP_CUR_PHASE` @ hit 2: `cur_map` / `Vec<Best>` growth.
        // - `DPCCP_STATE_PHASE` @ hit 1: 2nd finalized `ents`/`dval`/`ddom` reallocation
        //   beyond `DpCcp::prepare`'s initial capacity.
        // - `DPCCP_TABLE_PHASE` @ hit 4: finalized subset `ids` / `table` map growth.
        for (phase, trigger_hit) in [
            (DPCCP_CSG_PHASE, 3usize),
            (DPCCP_PAIRS_PHASE, 20),
            (DPCCP_CUR_PHASE, 2),
            (DPCCP_STATE_PHASE, 1),
            (DPCCP_TABLE_PHASE, 4),
        ] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let hits = Arc::new(AtomicUsize::new(0));
            let account = Arc::new(parking_lot::Mutex::new(
                None::<(Preparation, Option<crate::access::Reservation>)>,
            ));
            let mut control = Control::with_cancel(cancelled);
            control.progress = crate::task::Progress::new({
                let (hits, account) = (hits.clone(), account.clone());
                move |_, name| {
                    if name == phase && hits.fetch_add(1, Ordering::Relaxed) == trigger_hit {
                        let mut guard = account.lock();
                        if let Some((prep, filler)) = guard.as_mut() {
                            *filler = Some(prep.reserve(prep.room()).unwrap());
                        }
                    }
                }
            });
            let prep = Preparation::new(control, 64 << 20).unwrap();
            let view = GraphAccess::all()
                .masked_controlled(&store.snapshot(), &prep)
                .unwrap();
            let before = prep.inner_used();
            *account.lock() = Some((prep.clone(), None));
            let res = crate::sparql::query_prepared_source(
                view.read_source(),
                &query,
                &crate::sparql::QueryOptions {
                    no_cache: true,
                    ..Default::default()
                },
            );
            drop(account.lock().take());
            assert!(
                hits.load(Ordering::Relaxed) > trigger_hit,
                "{phase}: expected growth hit > {trigger_hit}, got {}",
                hits.load(Ordering::Relaxed)
            );
            assert!(
                matches!(
                    res,
                    Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        ..
                    }))
                ),
                "{phase}: expected Memory BudgetExceeded, got {:?}",
                res.err()
            );
            assert_eq!(
                prep.inner_used(),
                before,
                "{phase}: preparation credit must return to baseline after refusal"
            );
        }
    }

    /// Regression for P1 #3 & P3: MultiwayJoin admits reader state and pinned decoded blocks
    /// against the runtime query memory budget, cursor open succeeds before pull-time decode
    /// refusal, direct reader refusal sits strictly above output-only cost, and streaming
    /// early release returns reader + decode credit while the cursor still exists.
    #[test]
    fn multiway_join_budget_refuses_at_reader_and_decode_admission() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        // Insert enough compacted rows (~12,000 triples) so each decoded base block is > 64 KiB.
        let mut quads = Vec::new();
        for i in 0..4000 {
            let a = format!("http://ex/a{i:04}");
            let b = format!("http://ex/b{i:04}");
            let c = format!("http://ex/c{i:04}");
            quads.push(q(&a, "http://ex/p1", &b, None));
            quads.push(q(&b, "http://ex/p2", &c, None));
            quads.push(q(&c, "http://ex/p3", &a, None));
        }
        insert_strs(&store, &quads);
        store.compact().unwrap();
        let snap = store.snapshot();

        let query = "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { \
            ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a } LIMIT 2";

        // Confirm planning succeeds cleanly with a moderate budget (96 KiB) while pinning
        // decoded base blocks exceeds that budget inside execution.
        let opts_decode_tight = crate::sparql::QueryOptions {
            max_memory_bytes: Some(96 * 1024),
            no_cache: true,
            ..Default::default()
        };

        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
        let explain_res = crate::sparql::explain(snap.clone(), query, &opts_decode_tight);
        let (_, plan_info) = explain_res
            .unwrap_or_else(|e| panic!("planning should succeed at 96 KiB budget, got {e}"));
        assert!(
            has_op(&plan_info, "MultiwayJoin"),
            "expected MultiwayJoin in plan: {plan_info:?}"
        );

        // Eager execution must refuse inside MultiwayJoin decode admission (not planning).
        let eager_err = crate::sparql::query(snap.clone(), query, &opts_decode_tight);
        assert!(
            matches!(
                eager_err,
                Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::Memory,
                    ..
                }))
            ),
            "expected eager MultiwayJoin decode Memory BudgetExceeded, got {:?}",
            eager_err.err()
        );

        // Strict streaming cursor: assert cursor OPEN succeeds at 96 KiB (planning + small
        // reader state), and PULL specifically refuses when MultiwayJoin admits decoded blocks.
        let copts = crate::sparql::CursorOptions {
            batch_rows: 2,
            fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let exec = crate::sparql::query_cursor(snap.clone(), query, &opts_decode_tight, &copts)
            .unwrap_or_else(|e| panic!("cursor open must succeed before decode pull, got {e}"));
        let crate::sparql::QueryExecution::Select(mut cur_tight) = exec else {
            panic!("expected Select cursor");
        };
        let pull_err = cur_tight.next_batch();
        assert!(
            matches!(
                pull_err,
                Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::Memory,
                    ..
                }))
            ),
            "expected streaming pull-time decode Memory BudgetExceeded, got {:?}",
            pull_err.err()
        );
        drop(cur_tight);

        // Direct reader-state admission refusal sized strictly ABOVE the output-only cost
        // (`Materialized::empty_fast`) so output creation succeeds and reader admission refuses.
        let p1 = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p1")))
            .unwrap()
            .0;
        let vars = vec![0, 1];
        let spec = MultiwayJoinSpec {
            vars: vars.clone(),
            atoms: vec![
                build_atom(
                    [
                        Some(AtomSlot::Var(0)),
                        Some(AtomSlot::Const(p1)),
                        Some(AtomSlot::Var(1)),
                        None,
                    ],
                    GraphFilter::Default,
                    &vars,
                    None,
                )
                .unwrap(),
            ],
        };
        let base_est = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
        assert!(base_est > 0);
        let probe_ctx = Ctx::new(snap.clone());
        let output_only =
            crate::sparql::table::Materialized::empty_fast(&probe_ctx, &vars, &vars).unwrap();
        let output_bytes = probe_ctx.live_bytes();
        drop(output_only);
        assert_eq!(probe_ctx.live_bytes(), 0);

        let mut tight_ctx = Ctx::new(snap.clone());
        tight_ctx.mem_limit = output_bytes.saturating_add(base_est.saturating_sub(1));
        {
            let check_out =
                crate::sparql::table::Materialized::empty_fast(&tight_ctx, &vars, &vars)
                    .expect("budget must allow output-only allocation");
            drop(check_out);
        }
        assert_eq!(tight_ctx.live_bytes(), 0);
        let res =
            crate::sparql::exec::multiway_join_limited(&tight_ctx, &spec, &vars, &vars, Some(10));
        assert!(
            matches!(
                res,
                Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::Memory,
                    ..
                }))
            ),
            "reader admission must refuse when budget fits output but is < output + reader"
        );
        assert_eq!(
            tight_ctx.live_bytes(),
            0,
            "failed reader admission must leak 0 bytes"
        );

        // Verify live credit on a budgeted streaming cursor BEFORE and AFTER early LIMIT
        // release WHILE the `QueryCursor` still exists.
        let opts_ok = crate::sparql::QueryOptions {
            max_memory_bytes: Some(8 << 20),
            no_cache: true,
            ..Default::default()
        };
        let copts_one = crate::sparql::CursorOptions {
            batch_rows: 1,
            fallback: crate::sparql::FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let exec_ok = crate::sparql::query_cursor(snap.clone(), query, &opts_ok, &copts_one)
            .unwrap_or_else(|e| panic!("budgeted cursor open failed: {e}"));
        let crate::sparql::QueryExecution::Select(mut cur_ok) = exec_ok else {
            panic!("expected Select cursor");
        };
        let b1 = cur_ok
            .next_batch()
            .unwrap()
            .expect("first batch of LIMIT 2");
        assert_eq!(b1.len(), 1);
        drop(b1);
        let live_mid = cur_ok.memory_meter().live_bytes();
        let b2 = cur_ok
            .next_batch()
            .unwrap()
            .expect("second batch of LIMIT 2");
        assert_eq!(b2.len(), 1);
        drop(b2);
        assert!(cur_ok.next_batch().unwrap().is_none());
        let live_after = cur_ok.memory_meter().live_bytes();
        assert!(
            live_mid > live_after && live_mid - live_after >= base_est,
            "streaming early release must drop reader + decoded block credit while cursor stays alive (mid={live_mid}, after={live_after}, base_est={base_est})"
        );
        drop(cur_ok);

        let res_ok = crate::sparql::query(snap, query, &opts_ok).unwrap();
        assert_eq!(res_ok.test_application_rows().len(), 2);
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));
    }

    /// Regression for r2 P1 #1: cyclic planning borrows `ScanSpec.graph` during inspection
    /// and admits large owned `FROM` `GraphFilter::Set` clones BEFORE building candidates.
    #[test]
    fn collapse_pass_admits_large_owned_from_graph_set_before_cloning() {
        let store = Store::in_memory(StoreOptions::default());
        let mut quads = Vec::with_capacity(1600);
        // Put one triangle in g0000 and populate 1,500 named graphs so `FROM` clauses build
        // a real owned `GraphFilter::Set` of 1,500 IDs (~12 KiB per scan).
        let g0 = "http://ex/g0000";
        quads.push(q("http://ex/a", "http://ex/p1", "http://ex/b", Some(g0)));
        quads.push(q("http://ex/b", "http://ex/p2", "http://ex/c", Some(g0)));
        quads.push(q("http://ex/c", "http://ex/p3", "http://ex/a", Some(g0)));
        for i in 1..1500 {
            quads.push(q(
                "http://ex/d",
                "http://ex/pd",
                "http://ex/e",
                Some(&format!("http://ex/g{i:04}")),
            ));
        }
        insert_strs(&store, &quads);
        let snap = store.snapshot();

        let mut query = String::from("PREFIX ex: <http://ex/> SELECT ?a ?b ?c ");
        for i in 0..1500 {
            query.push_str(&format!("FROM <http://ex/g{i:04}> "));
        }
        query.push_str("WHERE { ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }");

        // Binary plan (multiway_join disabled) succeeds cleanly under a budget that covers
        // the base ScanSpecs + binary DP, but has no spare room for cloning 3 * 12 KiB graph
        // sets + candidate MultiwayJoin spec inside `collapse_cyclic_multiway`.
        let no_mw = crate::sparql::Optimizations::ALL
            .disable("multiway_join")
            .unwrap();

        // Find the smallest 4 KiB-aligned budget where planning without multiway_join
        // succeeds, proving the refusal below happens inside `collapse_cyclic_multiway`
        // (and not during query parsing or initial scan planning).
        let mut bin_limit = 4 * 1024u64;
        loop {
            let opts = crate::sparql::QueryOptions {
                optimizations: Some(no_mw),
                max_memory_bytes: Some(bin_limit),
                no_cache: true,
                ..Default::default()
            };
            if crate::sparql::explain(snap.clone(), &query, &opts).is_ok() {
                break;
            }
            bin_limit += 4 * 1024;
            assert!(bin_limit <= 8 << 20, "binary explain never succeeded");
        }

        // With `max_memory_bytes = bin_limit + 8 KiB`, all pre-clone metadata passes (proving
        // `ScanSpec.graph` was borrowed during inspection), and the exact pre-clone
        // `graph_clone_bytes` admission (~36 KiB) refuses with ZERO graph sets cloned.
        use crate::sparql::joinorder::{MULTIWAY_GRAPH_CLONE_REFUSALS, MULTIWAY_GRAPH_CLONES};
        MULTIWAY_GRAPH_CLONE_REFUSALS.with(|n| n.set(0));
        MULTIWAY_GRAPH_CLONES.with(|n| n.set(0));
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(true));
        let tight_mw_opts = crate::sparql::QueryOptions {
            optimizations: Some(crate::sparql::Optimizations::ALL),
            max_memory_bytes: Some(bin_limit + 8 * 1024),
            no_cache: true,
            ..Default::default()
        };
        let mw_refused = crate::sparql::explain(snap.clone(), &query, &tight_mw_opts);
        let refusals = MULTIWAY_GRAPH_CLONE_REFUSALS.with(|n| n.get());
        let clones_on_refusal = MULTIWAY_GRAPH_CLONES.with(|n| n.get());
        assert!(
            matches!(
                mw_refused,
                Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                    kind: crate::error::BudgetKind::Memory,
                    ..
                }))
            ),
            "expected Memory BudgetExceeded when cloning large FROM graph sets in cyclic collapse (bin_limit={bin_limit}), got {:?}",
            mw_refused.err()
        );
        assert_eq!(
            refusals, 1,
            "refusal must occur at the pre-clone GraphFilter::Set admission boundary"
        );
        assert_eq!(
            clones_on_refusal, 0,
            "zero owned GraphFilter::Set clones may run when pre-clone admission refuses"
        );

        // With generous budget, the same large-FROM cyclic query plans MultiwayJoin, clones
        // the 3 graph sets after admission, and produces the exact triangle match.
        MULTIWAY_GRAPH_CLONE_REFUSALS.with(|n| n.set(0));
        MULTIWAY_GRAPH_CLONES.with(|n| n.set(0));
        let generous_opts = crate::sparql::QueryOptions {
            optimizations: Some(crate::sparql::Optimizations::ALL),
            max_memory_bytes: Some(bin_limit + (2 << 20)),
            no_cache: true,
            ..Default::default()
        };
        let res = crate::sparql::query(snap, &query, &generous_opts).unwrap();
        crate::sparql::joinorder::FORCE_MULTIWAY_JOIN.with(|f| f.set(false));
        assert_eq!(MULTIWAY_GRAPH_CLONE_REFUSALS.with(|n| n.get()), 0);
        assert_eq!(MULTIWAY_GRAPH_CLONES.with(|n| n.get()), 3);
        assert!(has_op(res.plan(), "MultiwayJoin"));
        assert_eq!(res.test_application_rows().len(), 1);
    }

    /// Regression for r3 P1: `build_atom` allocates exact-capacity `prefix` vectors
    /// (zero spare slots on 0-, 1-, 2-, and 3-constant prefixes).
    #[test]
    fn build_atom_prefix_has_exact_capacity() {
        let vars = vec![0, 1, 2];
        let cases: &[([Option<AtomSlot>; 4], GraphFilter, usize)] = &[
            // 0 constants (S, P, O all vars)
            (
                [
                    Some(AtomSlot::Var(0)),
                    Some(AtomSlot::Var(1)),
                    Some(AtomSlot::Var(2)),
                    None,
                ],
                GraphFilter::Default,
                0,
            ),
            // 1 constant (P const)
            (
                [
                    Some(AtomSlot::Var(0)),
                    Some(AtomSlot::Const(10)),
                    Some(AtomSlot::Var(1)),
                    None,
                ],
                GraphFilter::Default,
                1,
            ),
            // 2 constants (P, O const)
            (
                [
                    Some(AtomSlot::Var(0)),
                    Some(AtomSlot::Const(10)),
                    Some(AtomSlot::Const(20)),
                    None,
                ],
                GraphFilter::Default,
                2,
            ),
            // 3 constants (S, P, O const — 3-slot prefix)
            (
                [
                    Some(AtomSlot::Const(10)),
                    Some(AtomSlot::Const(20)),
                    Some(AtomSlot::Const(30)),
                    None,
                ],
                GraphFilter::Default,
                3,
            ),
            // Fixed named graph on GSPO (1-slot prefix `[G]`)
            (
                [
                    Some(AtomSlot::Var(0)),
                    Some(AtomSlot::Var(1)),
                    Some(AtomSlot::Var(2)),
                    Some(AtomSlot::Const(99)),
                ],
                GraphFilter::One(99),
                1,
            ),
        ];
        for (slots, gf, expected_len) in cases {
            let ma = build_atom(*slots, gf.clone(), &vars, None).unwrap();
            assert_eq!(ma.prefix.len(), *expected_len);
            assert_eq!(
                ma.prefix.capacity(),
                ma.prefix.len(),
                "prefix must carry zero spare capacity (len={}, cap={})",
                ma.prefix.len(),
                ma.prefix.capacity()
            );
        }
    }

    /// Rewrite one compacted permutation on disk with a custom supported `seg_rows` width
    /// (512..=4096) so tests exercise `idx.segment_rows(b, s)` on non-default widths.
    fn rewrite_perm_seg_rows(root: &std::path::Path, perm: Perm, seg_rows: usize) {
        use std::io::Write;
        fn find_perm_dir(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            for entry in std::fs::read_dir(dir).ok()? {
                let entry = entry.ok()?;
                let path = entry.path();
                if path.is_dir() {
                    if let Some(found) = find_perm_dir(&path, name) {
                        return Some(found);
                    }
                } else if entry.file_name().to_str() == Some(name) {
                    return Some(dir.to_path_buf());
                }
            }
            None
        }
        let seg_name = format!("{}.seg", perm.name());
        let gen_dir = find_perm_dir(root, &seg_name)
            .unwrap_or_else(|| panic!("could not locate {seg_name} under {root:?}"));
        let idx = crate::index::PermIndex::open(&gen_dir, perm).unwrap();
        let cache = crate::index::BlockCache::new(64 << 20);

        let mut dat = Vec::new();
        let mut meta = Vec::new();
        let mut seg = Vec::new();
        seg.extend_from_slice(b"SPKSEG01");
        seg.extend_from_slice(&(seg_rows as u32).to_le_bytes());
        seg.extend_from_slice(&[0u8; 4]);

        let mut scratch = Vec::new();
        let mut row_start = 0u64;
        for b in 0..idx.blocks.len() {
            let blk = cache.get_cols(&idx, b, ALL_COLS).unwrap();
            let n = blk.len();
            let first = blk.key(0);
            let last = blk.key(n - 1);
            let offset = dat.len() as u64;
            let mut col_len = [0u32; 4];
            let mut lens: [Vec<u32>; 4] = Default::default();
            for c in 0..4 {
                let mut enc = Vec::new();
                crate::index::encode_segmented(
                    &blk.cols[c],
                    seg_rows,
                    &mut scratch,
                    &mut enc,
                    &mut lens[c],
                );
                dat.write_all(&enc).unwrap();
                col_len[c] = enc.len() as u32;
            }
            for (s, _) in (0..n.div_ceil(seg_rows)).enumerate() {
                let mut entry = [0u8; 48];
                for c in 0..4 {
                    entry[c * 8..c * 8 + 8]
                        .copy_from_slice(&blk.cols[c][s * seg_rows].to_le_bytes());
                    entry[32 + c * 4..36 + c * 4].copy_from_slice(&lens[c][s].to_le_bytes());
                }
                seg.write_all(&entry).unwrap();
            }
            // Write BlockMeta (100 bytes: first[4], last[4], offset, col_len[4], rows, row_start).
            for v in first.iter().chain(last.iter()) {
                meta.extend_from_slice(&v.to_le_bytes());
            }
            meta.extend_from_slice(&offset.to_le_bytes());
            for l in col_len {
                meta.extend_from_slice(&l.to_le_bytes());
            }
            meta.extend_from_slice(&(n as u32).to_le_bytes());
            meta.extend_from_slice(&row_start.to_le_bytes());
            row_start += n as u64;
        }
        drop(idx);
        std::fs::write(gen_dir.join(format!("{}.dat", perm.name())), &dat).unwrap();
        std::fs::write(gen_dir.join(format!("{}.meta", perm.name())), &meta).unwrap();
        std::fs::write(gen_dir.join(format!("{}.seg", perm.name())), &seg).unwrap();
    }

    /// Regression for r2 P1 #2: segment decode admission uses `idx.segment_rows(b, s)`
    /// (not the writer's constant `SEG_ROWS = 2048`), refusing strictly BEFORE decoding on
    /// both wider (4096-row) and narrower (1024-row) on-disk segment widths.
    #[test]
    fn segment_admission_uses_on_disk_segment_width_before_decode() {
        // Build a 12,000-row single-block compacted store under predicate `http://ex/p`.
        let make_store = |seg_rows: usize| {
            let dir = tempfile::tempdir().unwrap();
            {
                let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
                let mut quads = Vec::with_capacity(12_000);
                for i in 0..12_000 {
                    quads.push(q(
                        &format!("http://ex/s{i:05}"),
                        "http://ex/p",
                        &format!("http://ex/o{i:05}"),
                        None,
                    ));
                }
                insert_strs(&store, &quads);
                store.compact().unwrap();
            }
            rewrite_perm_seg_rows(dir.path(), Perm::Spo, seg_rows);
            let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
            (dir, store)
        };

        // Case 1: seg_rows = 4096 -> full 4-col segment is 131,072 bytes (old bug admitted 65,536).
        // A budget allowing `base + 96 KiB` must refuse BEFORE decoding (0 cache misses, 0 decoded bytes).
        {
            let (_dir, store) = make_store(4096);
            let snap = store.snapshot();
            let idx = snap.perm(Perm::Spo);
            assert_eq!(idx.segs.seg_rows, 4096);
            assert_eq!(idx.segment_rows(0, 0), (0, 4096));
            let p_id = snap
                .lookup_term(&Term::NamedNode(iri("http://ex/p")))
                .unwrap()
                .0;
            let s_mid = snap
                .lookup_term(&Term::NamedNode(iri("http://ex/s05000")))
                .unwrap()
                .0;
            let atom = build_atom(
                [
                    Some(AtomSlot::Const(s_mid)),
                    Some(AtomSlot::Const(p_id)),
                    Some(AtomSlot::Var(0)),
                    None,
                ],
                GraphFilter::Default,
                &[0],
                None,
            )
            .unwrap();
            assert_eq!(atom.perm, Perm::Spo);
            let spec = MultiwayJoinSpec {
                vars: vec![0],
                atoms: vec![atom],
            };
            let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
            let ctx = Ctx::new(snap.clone());
            let mut join = LeapfrogJoin::new(&snap, &spec, base);
            let mut t = Table::new(vec![0]);
            let misses_before = snap.cache.misses();
            let decoded_before = ctx.io_stats().decoded_bytes;

            let limit = base + 96 * 1024;
            let res = join.fill_batch(&ctx, &mut t, 10, &mut |bytes| {
                if bytes > limit {
                    Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        limit,
                        requested: bytes,
                    }))
                } else {
                    Ok(())
                }
            });
            assert!(
                matches!(
                    res,
                    Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        requested,
                        ..
                    })) if requested >= base + 131_072
                ),
                "4096-row segment must request >= base + 131072 bytes before decode, got {res:?}"
            );
            assert_eq!(
                snap.cache.misses(),
                misses_before,
                "4096-row refusal must happen before BlockCache::get_segment runs"
            );
            assert_eq!(
                ctx.io_stats().decoded_bytes,
                decoded_before,
                "4096-row refusal must decode 0 bytes"
            );

            // With room for the true 131,072-byte segment, the same lookup succeeds.
            let mut join_ok = LeapfrogJoin::new(&snap, &spec, base);
            let mut t_ok = Table::new(vec![0]);
            assert!(
                join_ok
                    .fill_batch(&ctx, &mut t_ok, 10, &mut |bytes| {
                        assert!(bytes <= base + 131_072);
                        Ok(())
                    })
                    .unwrap()
            );
            assert_eq!(t_ok.len, 1);
        }

        // Case 2: seg_rows = 1024 in a 12,000-row block, seeking into segment 6 (rows 6144..7168).
        // True 4-col segment is 32,768 bytes (old bug computed `12000 - 6*2048 = 0` bytes).
        // A budget allowing `base + 16 KiB` must refuse BEFORE decoding.
        {
            let (_dir, store) = make_store(1024);
            let snap = store.snapshot();
            let idx = snap.perm(Perm::Spo);
            assert_eq!(idx.segs.seg_rows, 1024);
            assert_eq!(idx.segment_rows(0, 6), (6144, 7168));
            let p_id = snap
                .lookup_term(&Term::NamedNode(iri("http://ex/p")))
                .unwrap()
                .0;
            let s_seg6 = snap
                .lookup_term(&Term::NamedNode(iri("http://ex/s06500")))
                .unwrap()
                .0;
            let atom = build_atom(
                [
                    Some(AtomSlot::Const(s_seg6)),
                    Some(AtomSlot::Const(p_id)),
                    Some(AtomSlot::Var(0)),
                    None,
                ],
                GraphFilter::Default,
                &[0],
                None,
            )
            .unwrap();
            assert_eq!(atom.perm, Perm::Spo);
            let spec = MultiwayJoinSpec {
                vars: vec![0],
                atoms: vec![atom],
            };
            let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
            let ctx = Ctx::new(snap.clone());
            let mut join = LeapfrogJoin::new(&snap, &spec, base);
            let mut t = Table::new(vec![0]);
            let misses_before = snap.cache.misses();
            let decoded_before = ctx.io_stats().decoded_bytes;

            let limit = base + 16 * 1024;
            let res = join.fill_batch(&ctx, &mut t, 10, &mut |bytes| {
                if bytes > limit {
                    Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        limit,
                        requested: bytes,
                    }))
                } else {
                    Ok(())
                }
            });
            assert!(
                matches!(
                    res,
                    Err(crate::error::Error::BudgetExceeded(crate::error::Budget {
                        kind: crate::error::BudgetKind::Memory,
                        requested,
                        ..
                    })) if requested >= base + 32_768
                ),
                "1024-row segment 6 must request >= base + 32768 bytes before decode, got {res:?}"
            );
            assert_eq!(
                snap.cache.misses(),
                misses_before,
                "1024-row segment 6 refusal must happen before BlockCache::get_segment runs"
            );
            assert_eq!(
                ctx.io_stats().decoded_bytes,
                decoded_before,
                "1024-row segment 6 refusal must decode 0 bytes"
            );

            // With room for 32,768 bytes, the lookup succeeds and emits the exact row.
            let mut join_ok = LeapfrogJoin::new(&snap, &spec, base);
            let mut t_ok = Table::new(vec![0]);
            assert!(
                join_ok
                    .fill_batch(&ctx, &mut t_ok, 10, &mut |bytes| {
                        assert!(bytes <= base + 32_768);
                        Ok(())
                    })
                    .unwrap()
            );
            assert_eq!(t_ok.len, 1);
        }
    }

    /// Regression for P2 #4: cancellation tripping AFTER entering inner graph-seek and
    /// no-deletion `seek_ge` loops must abort within bounded work (not pre-set before pull).
    #[test]
    fn leapfrog_join_cancels_mid_inner_loop() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        // Intern 10,000 graph IRIs in lexicographic order: even graphs hold `(s0, p, o0)`
        // (disallowed), odd graphs hold a dummy triple and are listed in `GraphFilter::Set`
        // (absent for `(s0, p, o0)`). Their sorted vocabulary IDs strictly alternate, forcing
        // `has_accepted_graph` to execute > POLL (4096) inner seeks on one SPO key.
        let mut quads = Vec::with_capacity(10_000);
        for i in 0..5000 {
            quads.push(q(
                "http://ex/s0",
                "http://ex/p",
                "http://ex/o0",
                Some(&format!("http://ex/g_{:05}", i * 2)),
            ));
            quads.push(q(
                "http://ex/dummy_s",
                "http://ex/dummy_p",
                "http://ex/dummy_o",
                Some(&format!("http://ex/g_{:05}", i * 2 + 1)),
            ));
        }
        insert_strs(&store, &quads);
        store.compact().unwrap();
        let snap = store.snapshot();

        let mut allowed: Vec<u64> = (0..5000)
            .map(|i| {
                snap.lookup_term(&Term::NamedNode(iri(&format!(
                    "http://ex/g_{:05}",
                    i * 2 + 1
                ))))
                .unwrap()
                .0
            })
            .collect();
        allowed.sort_unstable();
        let p_id = snap
            .lookup_term(&Term::NamedNode(iri("http://ex/p")))
            .unwrap()
            .0;
        let vars = vec![0, 1];
        let atom = build_atom(
            [
                Some(AtomSlot::Var(0)),
                Some(AtomSlot::Const(p_id)),
                Some(AtomSlot::Var(1)),
                None,
            ],
            GraphFilter::Set(allowed),
            &vars,
            None,
        )
        .unwrap();
        let spec = MultiwayJoinSpec {
            vars: vars.clone(),
            atoms: vec![atom],
        };
        let ctx = Ctx::new(snap.clone());
        let base = LeapfrogJoin::estimated_state_bytes(&snap, &spec, false);
        let mut join = LeapfrogJoin::new(&snap, &spec, base);
        let mut t = Table::new(vars);

        // `ctx.cancel` is FALSE at entry; flip it inside the block-admission callback AFTER
        // execution has entered `seek_ge` / `has_accepted_graph`.
        let cancel_flag = ctx.cancel.clone();
        let mut flipped = false;
        let err = join.fill_batch(&ctx, &mut t, 100, &mut |bytes| {
            if !flipped && bytes > base {
                flipped = true;
                cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(())
        });
        assert!(
            flipped,
            "cancellation must have tripped inside the inner seek"
        );
        assert!(
            matches!(err, Err(crate::error::Error::Cancelled)),
            "expected mid-loop cancellation inside has_accepted_graph/seek_ge, got {err:?}"
        );
    }

    fn build_skewed_triangle_fixture(n: usize) -> (tempfile::TempDir, Arc<Snapshot>) {
        triangle_fixture(n, false)
    }
    fn triangle_fixture(n: usize, format6: bool) -> (tempfile::TempDir, Arc<Snapshot>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut quads = Vec::with_capacity(6 * n + 150);
        let h = "http://ex/hub".to_string();
        for i in 0..n {
            let xi = format!("http://ex/x{i:04}");
            let yi = format!("http://ex/y{i:04}");
            let zi = format!("http://ex/z{i:04}");
            quads.push(q(&h, "http://ex/p1", &xi, None));
            quads.push(q(&xi, "http://ex/p1", &h, None));
            quads.push(q(&xi, "http://ex/p2", &h, None));
            quads.push(q(&h, "http://ex/p2", &yi, None));
            quads.push(q(&yi, "http://ex/p3", &h, None));
            quads.push(q(&h, "http://ex/p3", &zi, None));
        }
        // Small 6-vertex clique (216 triangles) alongside the N-spoke hubs.
        for i in 0..6 {
            for j in 0..6 {
                let u = format!("http://ex/k{i:02}");
                let v = format!("http://ex/k{j:02}");
                quads.push(q(&u, "http://ex/p1", &v, None));
                quads.push(q(&u, "http://ex/p2", &v, None));
                quads.push(q(&u, "http://ex/p3", &v, None));
            }
        }
        insert_strs(&store, &quads);
        store
            .compact_with(&crate::store::CompactOptions {
                format6,
                ..Default::default()
            })
            .unwrap();
        (dir, store.snapshot())
    }

    /// Verify natural `MultiwayJoin` admission and exact multiset equivalence against
    /// binary join on a skewed cyclic hub-star triangle (no wall-clock timing assertion).
    #[test]
    fn cyclic_triangle_natural_multiway_matches_binary() {
        compare_triangle(false);
    }

    #[test]
    fn format6_leapfrog_triangle_matches_binary() {
        compare_triangle(true);
    }

    fn compare_triangle(format6: bool) {
        let (_dir, snap) = triangle_fixture(600, format6);
        let query = "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { \
            ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }";

        let no_mw = crate::sparql::Optimizations::ALL
            .disable("multiway_join")
            .unwrap();
        let (bin_rows, bin_plan) = run_eager(&snap, query, no_mw);
        assert!(!has_op(&bin_plan, "MultiwayJoin"));

        let (mw_rows, mw_plan) = run_eager(&snap, query, crate::sparql::Optimizations::ALL);
        let (stream_rows, stream_plan) =
            run_streaming_strict(&snap, query, crate::sparql::Optimizations::ALL, 32);

        assert!(
            has_op(&mw_plan, "MultiwayJoin"),
            "planner should naturally admit MultiwayJoin on skewed cyclic triangle: {mw_plan:?}"
        );
        assert!(
            cursor_has_op(&stream_plan, "MultiwayJoin"),
            "streaming cursor should naturally admit MultiwayJoin: {stream_plan:?}"
        );
        assert_eq!(mw_rows, bin_rows);
        assert_eq!(stream_rows, bin_rows);
    }

    #[test]
    fn physical_costs_reordered_held_out_cycles_match_binary() {
        use crate::sparql::joinorder::physical::{PRICES, SEEKS, THRESHOLD};
        use crate::sparql::{Optimizations, QueryOptions, query};

        let (_dir, snap) = build_skewed_triangle_fixture(113);
        for tail in ["", " . ?a ex:p1 ?d"] {
            let mut reference = None;
            for pattern in [
                "?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a",
                "?c ex:p3 ?a . ?a ex:p1 ?b . ?b ex:p2 ?c",
            ] {
                let text =
                    format!("PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE {{ {pattern}{tail} }}");
                let (binary, _) = run_eager(
                    &snap,
                    &text,
                    Optimizations::ALL.disable("multiway_join").unwrap(),
                );
                assert!(!binary.is_empty());
                assert_eq!(&binary, reference.get_or_insert_with(|| binary.clone()));
                let opts = QueryOptions {
                    no_cache: true,
                    ..Default::default()
                };
                let mut crossover = 1.0;
                for factor in [1.0, 0.99, 1.01] {
                    PRICES.set(None);
                    SEEKS.set(0);
                    let threshold = crossover * factor;
                    THRESHOLD.set(Some(threshold));
                    let result = query(snap.clone(), &text, &opts);
                    THRESHOLD.set(None);
                    let result = result.unwrap();
                    let (b, h) = PRICES.get().expect("compared complete alternatives");
                    crossover = h / b;
                    assert!(crossover.is_finite() && crossover > 0.0);
                    let multiway = has_op(result.plan(), "MultiwayJoin");
                    assert_eq!(multiway, h < b * threshold);
                    let est = result.plan().estimated_rows.max(1.0);
                    let actual = result.len() as f64;
                    let error = (actual / est).max(est / actual);
                    eprintln!(
                        "physical tail={tail:?} threshold={threshold:.5} multiway={multiway} estimated={est:.1} actual={actual} qerror={error:.2} rows_produced={} trie_seeks={} planning_ms={:.3}",
                        result.rows_produced,
                        SEEKS.get(),
                        result.timing.plan_ms
                    );
                    let mut rows: Vec<Vec<String>> = result
                        .test_application_rows()
                        .into_iter()
                        .map(|row| row.into_iter().map(|t| t.unwrap().to_string()).collect())
                        .collect();
                    rows.sort();
                    assert_eq!(rows, binary);
                }
            }
        }
    }

    /// Manual timing micro-benchmark (ignored in ordinary test runs to avoid host-load
    /// wall-clock flakiness; run with `-- --ignored` or the repository's paired benchmark
    /// workflow).
    #[test]
    #[ignore]
    fn cyclic_triangle_speedup_microbench() {
        let (_dir, snap) = build_skewed_triangle_fixture(1500);
        let query = "PREFIX ex: <http://ex/> SELECT ?a ?b ?c WHERE { \
            ?a ex:p1 ?b . ?b ex:p2 ?c . ?c ex:p3 ?a }";

        let no_mw = crate::sparql::Optimizations::ALL
            .disable("multiway_join")
            .unwrap();
        let (bin_rows, bin_plan) = run_eager(&snap, query, no_mw);
        assert!(!has_op(&bin_plan, "MultiwayJoin"));

        let t_bin = std::time::Instant::now();
        let (bin_rows2, _) = run_eager(&snap, query, no_mw);
        let bin_ms = t_bin.elapsed().as_secs_f64() * 1000.0;

        let t_mw = std::time::Instant::now();
        let (mw_rows, mw_plan) = run_eager(&snap, query, crate::sparql::Optimizations::ALL);
        let mw_ms = t_mw.elapsed().as_secs_f64() * 1000.0;

        assert!(has_op(&mw_plan, "MultiwayJoin"));
        assert_eq!(mw_rows, bin_rows);
        assert_eq!(mw_rows, bin_rows2);
        let speedup = bin_ms / mw_ms.max(0.001);
        eprintln!(
            "cyclic_triangle_speedup_microbench (rows={}): binary={bin_ms:.2}ms, multiway={mw_ms:.2}ms, speedup={speedup:.2}x",
            mw_rows.len()
        );
    }
}
