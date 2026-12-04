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
//! insertion/deletion merging. [`LeapfrogIter`] intersects `k >= 2` sorted seek
//! iterators simultaneously with zero intermediate allocation, and [`LeapfrogJoin`]
//! drives the iterative, resumable multi-level triejoin for both eager execution and
//! streaming cursors.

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
    /// Columns required from base blocks for this atom (column 3 may be omitted when
    /// `graph == GraphFilter::All`, no variable binds column 3, and `delta.del` is empty).
    #[inline]
    pub(crate) fn base_mask(&self, has_del: bool) -> ColMask {
        if has_del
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
#[allow(dead_code)]
pub(crate) struct LeapfrogIter<I> {
    iters: Vec<I>,
    order: Vec<usize>,
    p: usize,
    current: Option<u64>,
    steps: usize,
}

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
            row: 0,
            loaded_floor: [u64::MAX; 4],
            loaded_last: [0; 4],
            has_ins,
            has_del,
            ins_buf: has_ins.then(|| Box::new(DeltaBuf::new())),
            steps: 0,
        }
    }

    fn release(&mut self) {
        self.block = None;
        self.block_idx = usize::MAX;
        self.seg_idx = None;
        self.row = 0;
        self.loaded_floor = [u64::MAX; 4];
        self.loaded_last = [0; 4];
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
    ) -> Result<Option<Key>> {
        if target > upper {
            return Ok(None);
        }
        let base_k = if !self.has_del {
            self.seek_base(snap, target, upper)?
        } else {
            self.seek_base_undeleted(snap, target, upper, ctx)?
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
    ) -> Result<Option<Key>> {
        let del = &snap.delta.del[self.perm.index()];
        loop {
            let Some(k) = self.seek_base(snap, target, upper)? else {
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
    fn seek_base(&mut self, snap: &Snapshot, target: Key, upper: Key) -> Result<Option<Key>> {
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

        let cache = &snap.cache;
        // 1. Reuse whole block if already in cache (avoids cutting segment slices).
        if let Some(blk) = cache.get_cols_cached(idx, b, self.mask) {
            return Ok(self.install_and_seek(b, None, blk, target, upper));
        }

        // 2. Adaptive segment-level decode if segmented and sparse.
        if let Some(sc) = idx.segment_count(b)
            && sc > 1
            && let Some((mut s, _)) = idx.read_span(cache, b, &target, &target, self.mask)
        {
            let blk = cache.get_segment(idx, b, s, self.mask, true)?;
            if !blk.is_empty() {
                let last = self.key_at(&blk, blk.len() - 1);
                if target <= last {
                    return Ok(self.install_and_seek(b, Some(s), blk, target, upper));
                }
            }
            // `target` fell in the gap between segment `s` and segment `s + 1`.
            s += 1;
            if s < sc {
                if idx.segment_first(b, s) > upper {
                    return Ok(None);
                }
                let blk = cache.get_segment(idx, b, s, self.mask, true)?;
                return Ok(self.install_and_seek(b, Some(s), blk, target, upper));
            }
            return Ok(None);
        }

        // 3. Whole block decode (block is dense, unsegmented, or single-segment).
        let blk = cache.get_cols(idx, b, self.mask)?;
        Ok(self.install_and_seek(b, None, blk, target, upper))
    }

    fn install_and_seek(
        &mut self,
        b: usize,
        seg: Option<usize>,
        blk: Block,
        target: Key,
        upper: Key,
    ) -> Option<Key> {
        let len = blk.len();
        if len == 0 {
            self.block_idx = b;
            self.seg_idx = seg;
            self.block = Some(blk);
            self.row = 0;
            self.loaded_floor = [u64::MAX; 4];
            self.loaded_last = [0; 4];
            return None;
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
        out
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

/// Column-3 validation mode for a trie level whose active column reaches the graph slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Col3Check {
    None,
    /// Require `atom.graph.accepts(k[3])`.
    Filter,
    /// Require `k[3] == expected && atom.graph.accepts(k[3])` (graph variable echoed an earlier SPO var).
    EqAndFilter(u64),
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
    /// Column-3 graph validation applied at this level.
    col3: Col3Check,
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
            col3: Col3Check::None,
            current: None,
            steps: 0,
        }
    }

    /// Release any held block cache handles.
    pub(crate) fn release(&mut self) {
        self.cursor.release();
        self.current = None;
    }

    /// Configure this cursor's level metadata `(col, span, prefix, upper, col3)` without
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
        self.col3 = if col == 3 {
            if matches!(self.atom.graph, GraphFilter::All) {
                Col3Check::None
            } else {
                Col3Check::Filter
            }
        } else if col + span == 3 {
            match self.atom.cols[3] {
                AtomCol::GraphFilter => {
                    if matches!(self.atom.graph, GraphFilter::All) {
                        Col3Check::None
                    } else {
                        Col3Check::Filter
                    }
                }
                AtomCol::Var(d_g) => {
                    // If `d_g` was already bound at an earlier SPO column, enforce equality now.
                    let current_depth = match self.atom.cols[col] {
                        AtomCol::Var(d) => d,
                        _ => u16::MAX,
                    };
                    if d_g < current_depth {
                        Col3Check::EqAndFilter(bindings[d_g as usize])
                    } else {
                        Col3Check::None
                    }
                }
                AtomCol::Const(_) => Col3Check::None,
            }
        } else {
            Col3Check::None
        };
    }

    /// Open this cursor at `(col, span)` with columns `0..col` fixed from `bindings`, and
    /// position at its first valid value `>= 0`.
    pub(crate) fn open_level(
        &mut self,
        snap: &Snapshot,
        col: usize,
        span: usize,
        bindings: &[u64],
        ctx: &Ctx,
    ) -> Result<Option<u64>> {
        self.set_level(col, span, bindings);
        self.seek_val(snap, 0, ctx)
    }

    /// Current value at the opened column, or `None` if exhausted.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn key(&self) -> Option<u64> {
        self.current
    }

    /// Advance monotonically to the smallest valid value `>= target` at the opened column.
    pub(crate) fn seek_val(
        &mut self,
        snap: &Snapshot,
        target: u64,
        ctx: &Ctx,
    ) -> Result<Option<u64>> {
        let mut cand = target;
        let col = self.col;
        let span = self.span;
        loop {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            let mut lo = self.prefix;
            lo[col..col + span].fill(cand);
            if col == 3 {
                if let Col3Check::Filter = self.col3 {
                    let Some(min_g) = graph_next_ge(&self.atom.graph, cand) else {
                        self.current = None;
                        return Ok(None);
                    };
                    lo[3] = min_g;
                }
            } else if col + span == 3 {
                match self.col3 {
                    Col3Check::None => {}
                    Col3Check::Filter => {
                        let Some(min_g) = graph_next_ge(&self.atom.graph, 0) else {
                            self.current = None;
                            return Ok(None);
                        };
                        lo[3] = min_g;
                    }
                    Col3Check::EqAndFilter(eq_g) => {
                        if !self.atom.graph.accepts(eq_g) {
                            self.current = None;
                            return Ok(None);
                        }
                        lo[3] = eq_g;
                    }
                }
            }

            let Some(k) = self.cursor.seek_ge(snap, lo, self.upper, ctx)? else {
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

            // Enforce column-3 graph filter / echoed graph variable.
            if col == 3 {
                if let Col3Check::Filter = self.col3
                    && !self.atom.graph.accepts(v)
                {
                    let Some(next_g) = graph_next_ge(&self.atom.graph, v) else {
                        self.current = None;
                        return Ok(None);
                    };
                    cand = next_g;
                    continue;
                }
            } else if col + span == 3 {
                match self.col3 {
                    Col3Check::None => {}
                    Col3Check::Filter => {
                        if !self.atom.graph.accepts(k[3])
                            && !self.has_accepted_graph(snap, [k[0], k[1], k[2]], k[3], ctx)?
                        {
                            let Some(next) = v.checked_add(1) else {
                                self.current = None;
                                return Ok(None);
                            };
                            cand = next;
                            continue;
                        }
                    }
                    Col3Check::EqAndFilter(eq_g) => {
                        let ok = if k[3] == eq_g {
                            true
                        } else if k[3] < eq_g {
                            let probe = [k[0], k[1], k[2], eq_g];
                            self.cursor.seek_ge(snap, probe, probe, ctx)?.is_some()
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
    ) -> Result<bool> {
        let Some(mut g) = seen_g.checked_add(1) else {
            return Ok(false);
        };
        let hi3 = [prefix3[0], prefix3[1], prefix3[2], u64::MAX];
        loop {
            let Some(next_g) = graph_next_ge(&self.atom.graph, g) else {
                return Ok(false);
            };
            let lo = [prefix3[0], prefix3[1], prefix3[2], next_g];
            let Some(k) = self.cursor.seek_ge(snap, lo, hi3, ctx)? else {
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

/// Adapter binding a [`PermTrieCursor`] to a `&Snapshot` so it implements [`SortedSeek`]
/// for direct use with [`LeapfrogIter`].
#[allow(dead_code)]
pub(crate) struct BoundTrieCursor<'a> {
    pub(crate) snap: &'a Snapshot,
    pub(crate) cursor: PermTrieCursor,
}

impl SortedSeek for BoundTrieCursor<'_> {
    #[inline]
    fn key(&self) -> Option<u64> {
        self.cursor.key()
    }

    #[inline]
    fn seek(&mut self, target: u64, ctx: &Ctx) -> Result<Option<u64>> {
        self.cursor.seek_val(self.snap, target, ctx)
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
    /// Current active depth in `0..levels.len()`.
    depth: usize,
    /// Whether the current level needs `advance` before descending/emitting.
    need_advance: bool,
    started: bool,
    done: bool,
    steps: usize,
}

impl LeapfrogJoin {
    /// Prepare a resumable multiway join over `snap` for `spec`.
    pub(crate) fn new(snap: &Snapshot, spec: &MultiwayJoinSpec) -> Self {
        let num_vars = spec.vars.len();
        let mut level_atoms: Vec<Vec<LevelAtom>> = vec![Vec::new(); num_vars];
        for (ai, atom) in spec.atoms.iter().enumerate() {
            let mut c = atom.prefix.len();
            while c < 4 {
                match atom.cols[c] {
                    AtomCol::Var(d) => {
                        let d_usize = d as usize;
                        // Skip column 3 if it echoes a variable already bound at an earlier SPO column.
                        let echoed = c == 3 && atom.cols[..3].contains(&AtomCol::Var(d));
                        if echoed {
                            c += 1;
                            continue;
                        }
                        let mut span = 1;
                        while c + span < 3 && atom.cols[c + span] == AtomCol::Var(d) {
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
        let cursors: Vec<PermTrieCursor> = spec
            .atoms
            .iter()
            .cloned()
            .map(|atom| PermTrieCursor::new(snap, atom))
            .collect();
        let levels: Vec<LevelState> = level_atoms.into_iter().map(LevelState::new).collect();
        let done = num_vars == 0 || levels.iter().any(|l| l.atoms.is_empty());
        Self {
            cursors,
            levels,
            bindings: vec![0; num_vars],
            depth: 0,
            need_advance: false,
            started: false,
            done,
            steps: 0,
        }
    }

    /// Estimated heap bytes held by this operator's state (excluding shared `BlockCache`).
    pub(crate) fn state_bytes(&self) -> u64 {
        let cursors = self.cursors.capacity() * std::mem::size_of::<PermTrieCursor>();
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
        (cursors + ins_bufs + levels + bindings) as u64
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// Release held decoded blocks once execution ends or stops early.
    pub(crate) fn release(&mut self) {
        for c in &mut self.cursors {
            c.release();
        }
    }

    /// Fill up to `cap` rows into `out` (whose columns match `spec.vars`), returning
    /// `Ok(true)` once the join is completely exhausted.
    ///
    /// `out` must already have capacity for `out.len + cap` rows (or the caller uses
    /// [`Self::fill_eager`] which grows `Materialized` with budget charging).
    pub(crate) fn fill_batch(&mut self, ctx: &Ctx, out: &mut Table, cap: usize) -> Result<bool> {
        if self.done {
            return Ok(true);
        }
        if cap == 0 {
            return Ok(false);
        }
        let target_len = out.len.saturating_add(cap);
        self.run_into(ctx, target_len, |bindings| {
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
                self.advance_level(snap, d, ctx)?
            } else {
                self.open_level(snap, d, ctx)?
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
                            match self.advance_level(snap, last_depth, ctx)? {
                                Some(next_val) => {
                                    self.bindings[last_depth] = next_val;
                                    emit(&self.bindings)?;
                                    emitted += 1;
                                }
                                None => {
                                    if last_depth == 0 {
                                        self.done = true;
                                        self.release();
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
                        self.release();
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

    /// Restore each participating cursor's level metadata after backtracking from `d + 1` to `d`.
    #[inline]
    fn restore_level(&mut self, d: usize) {
        let level = &self.levels[d];
        for la in &level.atoms {
            self.cursors[la.atom].set_level(la.col, la.span, &self.bindings);
        }
    }

    /// Open level `d` under `self.bindings[0..d]` and find its first common value.
    fn open_level(&mut self, snap: &Snapshot, d: usize, ctx: &Ctx) -> Result<Option<u64>> {
        let level = &mut self.levels[d];
        let k = level.atoms.len();
        if k == 1 {
            let la = level.atoms[0];
            let v = self.cursors[la.atom].open_level(snap, la.col, la.span, &self.bindings, ctx)?;
            if let Some(val) = v {
                level.keys[0] = val;
            }
            return Ok(v);
        }
        if k == 2 {
            let la0 = level.atoms[0];
            let la1 = level.atoms[1];
            let Some(k0) =
                self.cursors[la0.atom].open_level(snap, la0.col, la0.span, &self.bindings, ctx)?
            else {
                return Ok(None);
            };
            let Some(k1) =
                self.cursors[la1.atom].open_level(snap, la1.col, la1.span, &self.bindings, ctx)?
            else {
                return Ok(None);
            };
            return self.leapfrog_two(snap, d, k0, k1, ctx);
        }
        for i in 0..k {
            let la = level.atoms[i];
            let Some(v) =
                self.cursors[la.atom].open_level(snap, la.col, la.span, &self.bindings, ctx)?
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
        self.leapfrog_k(snap, d, ctx)
    }

    /// Advance level `d` past `self.bindings[d]` to the next common value.
    fn advance_level(&mut self, snap: &Snapshot, d: usize, ctx: &Ctx) -> Result<Option<u64>> {
        let Some(target) = self.bindings[d].checked_add(1) else {
            return Ok(None);
        };
        let level = &mut self.levels[d];
        let k = level.atoms.len();
        if k == 1 {
            let la = level.atoms[0];
            let v = self.cursors[la.atom].seek_val(snap, target, ctx)?;
            if let Some(val) = v {
                level.keys[0] = val;
            }
            return Ok(v);
        }
        if k == 2 {
            let la0 = level.atoms[0];
            let Some(k0) = self.cursors[la0.atom].seek_val(snap, target, ctx)? else {
                return Ok(None);
            };
            let k1 = level.keys[1];
            return self.leapfrog_two(snap, d, k0, k1, ctx);
        }
        let idx = level.order[level.p];
        let la = level.atoms[idx];
        let Some(next) = self.cursors[la.atom].seek_val(snap, target, ctx)? else {
            return Ok(None);
        };
        level.keys[idx] = next;
        level.p = (level.p + 1) % k;
        self.leapfrog_k(snap, d, ctx)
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
    ) -> Result<Option<u64>> {
        let a0 = self.levels[d].atoms[0].atom;
        let a1 = self.levels[d].atoms[1].atom;
        while k0 != k1 {
            self.steps = self.steps.wrapping_add(1);
            if self.steps.is_multiple_of(POLL) {
                ctx.check()?;
            }
            if k0 < k1 {
                let Some(next) = self.cursors[a0].seek_val(snap, k1, ctx)? else {
                    return Ok(None);
                };
                k0 = next;
            } else {
                let Some(next) = self.cursors[a1].seek_val(snap, k0, ctx)? else {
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
    fn leapfrog_k(&mut self, snap: &Snapshot, d: usize, ctx: &Ctx) -> Result<Option<u64>> {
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
            let Some(next) = self.cursors[atom_idx].seek_val(snap, max_key, ctx)? else {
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
    let mut prefix = Vec::new();
    let mut cols = [AtomCol::GraphFilter; 4];
    for (kc, &comp) in order.iter().enumerate() {
        let slot = if comp == G
            && slots[G].is_none()
            && let Some(gid) = gspo_gid
        {
            Some(AtomSlot::Const(gid))
        } else {
            slots[comp]
        };
        match slot {
            Some(AtomSlot::Const(id)) => {
                if kc != prefix.len() {
                    // A constant appeared after a variable column — invalid permutation.
                    return None;
                }
                prefix.push(id);
                cols[kc] = AtomCol::Const(id);
            }
            Some(AtomSlot::Var(v)) => {
                cols[kc] = AtomCol::Var(depth_of(v)?);
            }
            None => {
                debug_assert_eq!(comp, G);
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

/// Extract `(slots: [S, P, O, G], effective_graph)` from any `ScanSpec`.
pub(crate) fn extract_atom_slots(
    spec: &crate::sparql::plan::ScanSpec,
) -> ([Option<AtomSlot>; 4], GraphFilter) {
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
        GraphFilter::One(gid)
    } else {
        spec.graph.clone()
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

        let s_found = cur.open_level(&snap, 1, 1, &[], &ctx).unwrap();
        assert!(s_found.is_some());
        let s_n10 = cur.seek_val(&snap, n10, &ctx).unwrap();
        assert_eq!(s_n10, Some(n10));

        // Open object level under s = n10
        let mut objs = Vec::new();
        let mut o_cur = cur.open_level(&snap, 2, 1, &[n10], &ctx).unwrap();
        while let Some(o) = o_cur {
            objs.push(o);
            o_cur = match o.checked_add(1) {
                Some(next) => cur.seek_val(&snap, next, &ctx).unwrap(),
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
            cur_g1.open_level(&snap, 2, 1, &[n10], &ctx).unwrap(),
            Some(n12)
        );
        assert_eq!(cur_g1.seek_val(&snap, n12 + 1, &ctx).unwrap(), None);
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
            let mut join = LeapfrogJoin::new(&snap, &spec);
            let mut rows = Vec::new();
            loop {
                let mut t = Table::new(vars.clone());
                for col in &mut t.cols {
                    col.reserve(cap);
                }
                let done = join.fill_batch(&ctx, &mut t, cap).unwrap();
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
        let mut join = LeapfrogJoin::new(&snap, &spec);
        let mut t = Table::new(vec![0]);
        assert!(join.fill_batch(&ctx, &mut t, 1000).unwrap());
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
        let mut join_set = LeapfrogJoin::new(&snap, &spec_set);
        let mut t_set = Table::new(vec![0, 1]);
        assert!(join_set.fill_batch(&ctx, &mut t_set, 1000).unwrap());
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
        let mut join_gv = LeapfrogJoin::new(&snap, &spec_gv);
        let mut t_gv = Table::new(vec![0, 1, 2]);
        assert!(join_gv.fill_batch(&ctx, &mut t_gv, 1000).unwrap());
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
        let mut join = LeapfrogJoin::new(&snap, &spec);
        let mut t = Table::new(vars);
        let err = join.fill_batch(&ctx, &mut t, 100);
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

        // 22-step chain (> 16, planned by DPccp)
        let mut chain_q = String::from("PREFIX ex: <http://ex/> SELECT ?x0 ?x22 WHERE { ");
        for step in 0..22 {
            chain_q.push_str(&format!("?x{step} ex:cp{step} ?x{} . ", step + 1));
        }
        chain_q.push('}');
        let (rows, _) = run_eager(&snap, &chain_q, crate::sparql::Optimizations::ALL);
        assert_eq!(rows.len(), 3);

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

    /// Reproducible local micro-benchmark showing asymptotic WCOJ speedup on a cyclic
    /// hub-star triangle where any binary join tree materializes O(N^2) open paths while
    /// Leapfrog Triejoin runs in O(N log N) with zero intermediate materialization.
    #[test]
    fn cyclic_triangle_speedup_microbench() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let n = 1500usize;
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
        // Small 6-vertex clique (216 triangles) alongside the 1500-spoke hubs.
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
        store.compact().unwrap();
        let snap = store.snapshot();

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

        assert!(
            has_op(&mw_plan, "MultiwayJoin"),
            "planner should naturally admit MultiwayJoin on skewed cyclic triangle: {mw_plan:?}"
        );
        assert_eq!(mw_rows, bin_rows);
        assert_eq!(mw_rows, bin_rows2);
        let speedup = bin_ms / mw_ms.max(0.001);
        eprintln!(
            "cyclic_triangle_speedup_microbench (N={n}, rows={}): binary={bin_ms:.2}ms, multiway={mw_ms:.2}ms, speedup={speedup:.2}x",
            mw_rows.len()
        );
        assert!(
            speedup > 2.0,
            "expected MultiwayJoin to be significantly faster than binary join (binary={bin_ms:.2}ms, multiway={mw_ms:.2}ms, speedup={speedup:.2}x)"
        );
    }
}
