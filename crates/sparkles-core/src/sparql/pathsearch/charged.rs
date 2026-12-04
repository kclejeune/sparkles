//! Pre-admitted containers, search tree, resumable DFS path iterator, and charged
//! index lane scanning for path search.

#[cfg(test)]
use super::test_hooks;
use super::{Cost, Count, Edge, Lane, Parent, PathSearchSpec, SWEEP_RATIO, Step, pareto_locate};
use crate::error::{Error, Result};
use crate::index::pad;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::table::{Table, VarId};
use crate::store::Chunk;
use rustc_hash::FxBuildHasher;
use sparkles_budget::sizes::vec_grown;
use std::cell::Cell;
use std::collections::BinaryHeap;

pub(super) type HbMap<K, V> = hashbrown::HashMap<K, V, FxBuildHasher>;
pub(super) type HbSet<T> = hashbrown::HashSet<T, FxBuildHasher>;
/// Pre-admitted `(order, parent)` result of `SearchContext::run_dijkstra_bounded`.
pub(super) type ChargedBoundedTree = (Vec<(u64, u32)>, HbMap<(u64, u32), Parent>);

#[inline]
pub(super) fn vec_bytes<T>(cap: usize) -> u64 {
    (cap as u64).saturating_mul(size_of::<T>() as u64)
}

#[inline]
pub(super) fn map_bytes<K: Eq + std::hash::Hash, V>(m: &HbMap<K, V>) -> u64 {
    m.allocation_size() as u64
}

#[inline]
pub(super) fn set_bytes<T: Eq + std::hash::Hash>(s: &HbSet<T>) -> u64 {
    s.allocation_size() as u64
}

/// Upper bound on the new allocation when inserting one non-present entry into a hashbrown
/// table with `len` live items, `cap` reported capacity (`len + growth_left`), and
/// `alloc_bytes` physical allocation bytes.
#[inline]
pub(super) fn hb_growth_for_one<E>(len: usize, cap: usize, alloc_bytes: u64) -> u64 {
    if len < cap {
        0
    } else if alloc_bytes == 0 {
        super::super::charged::table_bound(1, size_of::<E>())
    } else {
        // When `growth_left == 0` (`len == cap`), hashbrown either reuses a tombstone,
        // rehashes in place (0 bytes allocated), or doubles its bucket count. Doubling
        // buckets from `B` to `2*B` allocates strictly less than `2 * alloc_bytes` for
        // every `B >= 4` and entry layout, even when deletions dropped `cap` well below
        // the physical table's full capacity.
        alloc_bytes.saturating_mul(2)
    }
}

/// Sort `slice` by `key` with zero extra heap allocation and bounded `ctx.check()` polling.
pub(super) fn sort_checked_by_key<T, K: Ord>(
    slice: &mut [T],
    ctx: &Ctx,
    key: impl Fn(&T) -> K,
) -> Result<()> {
    ctx.check()?;
    let n = slice.len();
    if n <= 4096 {
        slice.sort_unstable_by_key(key);
        return Ok(());
    }
    // Zero-allocation in-place heapsort (O(n log n) worst case) with periodic polling.
    let mut ticks = 0usize;
    let sift_down = |s: &mut [T], mut root: usize, end: usize, ticks: &mut usize| -> Result<()> {
        loop {
            let left = 2 * root + 1;
            if left >= end {
                return Ok(());
            }
            *ticks += 1;
            if (*ticks).is_multiple_of(4096) {
                ctx.check()?;
            }
            let right = left + 1;
            let mut swap = root;
            if key(&s[swap]) < key(&s[left]) {
                swap = left;
            }
            if right < end && key(&s[swap]) < key(&s[right]) {
                swap = right;
            }
            if swap == root {
                return Ok(());
            }
            s.swap(root, swap);
            root = swap;
        }
    };
    let mut start = n / 2;
    while start > 0 {
        start -= 1;
        sift_down(slice, start, n, &mut ticks)?;
    }
    let mut end = n;
    while end > 1 {
        end -= 1;
        slice.swap(0, end);
        sift_down(slice, 0, end, &mut ticks)?;
    }
    ctx.check()
}

/// Sort and deduplicate a `Vec<u64>` with zero extra heap allocation and bounded `ctx.check()`.
pub(super) fn sort_dedup_u64_checked(v: &mut Vec<u64>, ctx: &Ctx) -> Result<()> {
    sort_checked_by_key(v.as_mut_slice(), ctx, |&x| x)?;
    if v.len() <= 1 {
        return Ok(());
    }
    let mut w = 1usize;
    for r in 1..v.len() {
        if r.is_multiple_of(4096) {
            ctx.check()?;
        }
        if v[r] != v[w - 1] {
            v[w] = v[r];
            w += 1;
        }
    }
    v.truncate(w);
    Ok(())
}

/// Resizable memory charge shared by streaming (`OwnedCharge`) and eager search-scoped
/// (`Charge<'_>`) pre-admission helpers.
pub(super) trait ByteCharge {
    const CHARGED: bool = true;
    fn resize(&mut self, bytes: u64) -> Result<()>;
}

/// Zero-cost no-op charge used when eager `Engine` paths run shared core algorithms
/// while accounting memory on their own call-wide `Charge`.
pub(super) struct NoopCharge;

impl ByteCharge for NoopCharge {
    const CHARGED: bool = false;
    #[inline]
    fn resize(&mut self, _bytes: u64) -> Result<()> {
        Ok(())
    }
}

impl ByteCharge for super::super::ctx::OwnedCharge {
    #[inline]
    fn resize(&mut self, bytes: u64) -> Result<()> {
        super::super::ctx::OwnedCharge::resize(self, bytes)
    }
}

impl ByteCharge for Charge<'_> {
    #[inline]
    fn resize(&mut self, bytes: u64) -> Result<()> {
        Charge::resize(self, bytes)
    }
}

pub(super) fn push_vec<T, C: ByteCharge>(
    v: &mut Vec<T>,
    item: T,
    charge: &mut C,
    base: u64,
) -> Result<u64> {
    if !C::CHARGED {
        v.push(item);
        return Ok(base);
    }
    if v.len() == v.capacity() {
        let old_bytes = vec_bytes::<T>(v.capacity());
        let new_cap = vec_grown(v.capacity(), v.len(), 1, size_of::<T>());
        let new_bytes = vec_bytes::<T>(new_cap);
        charge.resize(base.saturating_add(new_bytes))?;
        v.push(item);
        let actual = vec_bytes::<T>(v.capacity());
        let next = base.saturating_sub(old_bytes).saturating_add(actual);
        charge.resize(next)?;
        Ok(next)
    } else {
        v.push(item);
        Ok(base)
    }
}

pub(super) fn push_heap<T: Ord, C: ByteCharge>(
    h: &mut BinaryHeap<T>,
    item: T,
    charge: &mut C,
    base: u64,
) -> Result<u64> {
    if !C::CHARGED {
        h.push(item);
        return Ok(base);
    }
    if h.len() == h.capacity() {
        let old_bytes = vec_bytes::<T>(h.capacity());
        let new_cap = vec_grown(h.capacity(), h.len(), 1, size_of::<T>());
        let new_bytes = vec_bytes::<T>(new_cap);
        charge.resize(base.saturating_add(new_bytes))?;
        h.push(item);
        let actual = vec_bytes::<T>(h.capacity());
        let next = base.saturating_sub(old_bytes).saturating_add(actual);
        charge.resize(next)?;
        Ok(next)
    } else {
        h.push(item);
        Ok(base)
    }
}

pub(super) fn insert_hb_set<T: Eq + std::hash::Hash, C: ByteCharge>(
    s: &mut HbSet<T>,
    item: T,
    charge: &mut C,
    base: u64,
) -> Result<(bool, u64)> {
    if !C::CHARGED {
        return Ok((s.insert(item), base));
    }
    if s.contains(&item) {
        return Ok((false, base));
    }
    let old_bytes = set_bytes(s);
    let growth = hb_growth_for_one::<T>(s.len(), s.capacity(), old_bytes);
    if growth != 0 {
        charge.resize(base.saturating_add(growth))?;
        let inserted = s.insert(item);
        let actual = set_bytes(s);
        debug_assert!(
            actual <= old_bytes.max(growth),
            "hashbrown set grew to {actual} bytes beyond predicted {growth}"
        );
        let next = base.saturating_sub(old_bytes).saturating_add(actual);
        charge.resize(next)?;
        Ok((inserted, next))
    } else {
        let inserted = s.insert(item);
        debug_assert_eq!(set_bytes(s), old_bytes);
        Ok((inserted, base))
    }
}

pub(super) fn insert_hb_map<K: Eq + std::hash::Hash, V, C: ByteCharge>(
    m: &mut HbMap<K, V>,
    key: K,
    val: V,
    charge: &mut C,
    base: u64,
) -> Result<(Option<V>, u64)> {
    if !C::CHARGED {
        return Ok((m.insert(key, val), base));
    }
    if let Some(slot) = m.get_mut(&key) {
        return Ok((Some(std::mem::replace(slot, val)), base));
    }
    let old_bytes = map_bytes(m);
    let growth = hb_growth_for_one::<(K, V)>(m.len(), m.capacity(), old_bytes);
    if growth != 0 {
        charge.resize(base.saturating_add(growth))?;
        let prev = m.insert(key, val);
        let actual = map_bytes(m);
        debug_assert!(
            actual <= old_bytes.max(growth),
            "hashbrown map grew to {actual} bytes beyond predicted {growth}"
        );
        let next = base.saturating_sub(old_bytes).saturating_add(actual);
        charge.resize(next)?;
        Ok((prev, next))
    } else {
        let prev = m.insert(key, val);
        debug_assert_eq!(map_bytes(m), old_bytes);
        Ok((prev, base))
    }
}

pub(super) fn push_hb_map_vec<K: Eq + std::hash::Hash, V, C: ByteCharge>(
    m: &mut HbMap<K, Vec<V>>,
    vec_bytes_total: &mut u64,
    key: K,
    val: V,
    charge: &mut C,
    base: u64,
) -> Result<u64> {
    if !C::CHARGED {
        m.entry(key).or_default().push(val);
        return Ok(base);
    }
    if let Some(v) = m.get_mut(&key) {
        if v.len() == v.capacity() {
            let old_v = vec_bytes::<V>(v.capacity());
            let new_cap = vec_grown(v.capacity(), v.len(), 1, size_of::<V>());
            let new_v = vec_bytes::<V>(new_cap);
            charge.resize(base.saturating_add(new_v))?;
            v.push(val);
            let actual_v = vec_bytes::<V>(v.capacity());
            *vec_bytes_total = vec_bytes_total
                .saturating_sub(old_v)
                .saturating_add(actual_v);
            let next = base.saturating_sub(old_v).saturating_add(actual_v);
            charge.resize(next)?;
            Ok(next)
        } else {
            v.push(val);
            Ok(base)
        }
    } else {
        let old_m = map_bytes(m);
        let m_growth = hb_growth_for_one::<(K, Vec<V>)>(m.len(), m.capacity(), old_m);
        let v_cap = vec_grown(0, 0, 1, size_of::<V>());
        let new_v = vec_bytes::<V>(v_cap);
        charge.resize(base.saturating_add(m_growth).saturating_add(new_v))?;
        let mut v = Vec::with_capacity(v_cap);
        v.push(val);
        let actual_v = vec_bytes::<V>(v.capacity());
        m.insert(key, v);
        let actual_m = map_bytes(m);
        debug_assert!(
            actual_m <= old_m.max(m_growth),
            "hashbrown map<vec> grew to {actual_m} bytes beyond predicted {m_growth}"
        );
        *vec_bytes_total = vec_bytes_total.saturating_add(actual_v);
        let next = base
            .saturating_sub(old_m)
            .saturating_add(actual_m)
            .saturating_add(actual_v);
        charge.resize(next)?;
        Ok(next)
    }
}

pub(super) fn pareto_insert_charged<C: ByteCharge>(
    m: &mut HbMap<u64, Vec<(u32, Cost)>>,
    vec_bytes_total: &mut u64,
    key: u64,
    len: u32,
    cost: Cost,
    charge: &mut C,
    base: u64,
) -> Result<(bool, u64)> {
    if let Some(v) = m.get_mut(&key) {
        let Some((pos, replace)) = pareto_locate(v, len, cost) else {
            return Ok((false, base));
        };
        if replace {
            v[pos].1 = cost;
            let mut end = pos + 1;
            while end < v.len() && v[end].1 >= cost {
                end += 1;
            }
            if end > pos + 1 {
                v.drain(pos + 1..end);
            }
            return Ok((true, base));
        }
        let mut end = pos;
        while end < v.len() && v[end].1 >= cost {
            end += 1;
        }
        if end > pos {
            v[pos] = (len, cost);
            if end > pos + 1 {
                v.drain(pos + 1..end);
            }
            return Ok((true, base));
        }
        if v.len() == v.capacity() {
            let old_v = vec_bytes::<(u32, Cost)>(v.capacity());
            let new_cap = vec_grown(v.capacity(), v.len(), 1, size_of::<(u32, Cost)>());
            let new_v = vec_bytes::<(u32, Cost)>(new_cap);
            charge.resize(base.saturating_add(new_v))?;
            v.insert(pos, (len, cost));
            let actual_v = vec_bytes::<(u32, Cost)>(v.capacity());
            *vec_bytes_total = vec_bytes_total
                .saturating_sub(old_v)
                .saturating_add(actual_v);
            let next = base.saturating_sub(old_v).saturating_add(actual_v);
            charge.resize(next)?;
            Ok((true, next))
        } else {
            v.insert(pos, (len, cost));
            Ok((true, base))
        }
    } else {
        let old_m = map_bytes(m);
        let m_growth = hb_growth_for_one::<(u64, Vec<(u32, Cost)>)>(m.len(), m.capacity(), old_m);
        let v_cap = vec_grown(0, 0, 1, size_of::<(u32, Cost)>());
        let new_v = vec_bytes::<(u32, Cost)>(v_cap);
        charge.resize(base.saturating_add(m_growth).saturating_add(new_v))?;
        let mut v = Vec::with_capacity(v_cap);
        v.push((len, cost));
        let actual_v = vec_bytes::<(u32, Cost)>(v.capacity());
        m.insert(key, v);
        let actual_m = map_bytes(m);
        debug_assert!(
            actual_m <= old_m.max(m_growth),
            "hashbrown pareto map grew to {actual_m} bytes beyond predicted {m_growth}"
        );
        *vec_bytes_total = vec_bytes_total.saturating_add(actual_v);
        let next = base
            .saturating_sub(old_m)
            .saturating_add(actual_m)
            .saturating_add(actual_v);
        charge.resize(next)?;
        Ok((true, next))
    }
}

/// Pre-admitted edge maps built from a nested edge pattern child cursor (item 1123).
#[derive(Default)]
pub(crate) struct ChargedPatternEdges {
    pub(super) by_start: HbMap<u64, Vec<u64>>,
    pub(super) by_end: HbMap<u64, Vec<u64>>,
    pub(super) vec_bytes: u64,
}

impl ChargedPatternEdges {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn retained_bytes(&self) -> u64 {
        map_bytes(&self.by_start)
            .saturating_add(map_bytes(&self.by_end))
            .saturating_add(self.vec_bytes)
    }

    pub(crate) fn push_batch(
        &mut self,
        ctx: &Ctx,
        (s, e): (VarId, VarId),
        batch: &Table,
        charge: &mut super::super::ctx::OwnedCharge,
    ) -> Result<()> {
        let (Some(sc), Some(ec)) = (batch.col_of(s), batch.col_of(e)) else {
            return Ok(());
        };
        let mut base = self.retained_bytes();
        for i in 0..batch.len() {
            if i.is_multiple_of(4096) {
                ctx.check()?;
            }
            let (a, b) = (batch.cols[sc][i], batch.cols[ec][i]);
            if a.is_undef() || b.is_undef() {
                continue;
            }
            base = push_hb_map_vec(
                &mut self.by_start,
                &mut self.vec_bytes,
                a.0,
                b.0,
                charge,
                base,
            )?;
            base = push_hb_map_vec(
                &mut self.by_end,
                &mut self.vec_bytes,
                b.0,
                a.0,
                charge,
                base,
            )?;
        }
        charge.resize(self.retained_bytes())
    }

    pub(crate) fn finish(&mut self, ctx: &Ctx) -> Result<()> {
        let mut ticks = 0usize;
        for v in self.by_start.values_mut().chain(self.by_end.values_mut()) {
            ticks += v.len().max(1);
            if ticks >= 4096 {
                ticks = 0;
                ctx.check()?;
            }
            sort_dedup_u64_checked(v, ctx)?;
        }
        ctx.check()
    }
}

/// Prune an `HbMap` in place without extra heap allocation, polling `ctx.check()` every
/// 4096 visited entries and stopping immediately on cancellation or timeout.
pub(super) fn retain_hb_map_checked<K: Eq + std::hash::Hash, V>(
    map: &mut HbMap<K, V>,
    ctx: &Ctx,
    mut keep: impl FnMut(&K) -> bool,
) -> Result<()> {
    let mut visited = 0usize;
    let err: Cell<Option<Error>> = Cell::new(None);
    let mut iter = map.extract_if(|k, _| {
        let check_now = visited.is_multiple_of(4096);
        visited += 1;
        if check_now {
            #[cfg(test)]
            test_hooks::fire_prune_poll();
            if let Err(e) = ctx.check() {
                err.set(Some(e));
                return true;
            }
        }
        !keep(k)
    });
    for _ in iter.by_ref() {
        if let Some(e) = err.take() {
            return Err(e);
        }
    }
    if let Some(e) = err.into_inner() {
        return Err(e);
    }
    Ok(())
}

/// Pre-admitted search tree with exact physical byte accounting.
pub(super) struct ChargedTree {
    pub(super) root: u64,
    pub(super) forward: bool,
    pub(super) first: HbMap<u64, (Parent, u32)>,
    pub(super) extra: HbMap<u64, Vec<Parent>>,
    pub(super) extra_vec_bytes: u64,
    pub(super) order: Vec<(u64, u32)>,
}

impl ChargedTree {
    pub(super) fn new(root: u64, forward: bool) -> Self {
        Self {
            root,
            forward,
            first: HbMap::default(),
            extra: HbMap::default(),
            extra_vec_bytes: 0,
            order: Vec::new(),
        }
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        map_bytes(&self.first)
            .saturating_add(map_bytes(&self.extra))
            .saturating_add(self.extra_vec_bytes)
            .saturating_add(vec_bytes::<(u64, u32)>(self.order.capacity()))
    }

    pub(super) fn contains(&self, x: u64) -> bool {
        x == self.root || self.first.contains_key(&x)
    }

    pub(super) fn parent_at(&self, x: u64, i: usize, all: bool) -> Option<Parent> {
        match i {
            0 => self.first.get(&x).map(|e| e.0),
            _ if all => self.extra.get(&x).and_then(|v| v.get(i - 1)).copied(),
            _ => None,
        }
    }

    pub(super) fn insert_first<C: ByteCharge>(
        &mut self,
        y: u64,
        parent: Parent,
        level: u32,
        charge: &mut C,
        base: u64,
    ) -> Result<u64> {
        let (_, next) = insert_hb_map(&mut self.first, y, (parent, level), charge, base)?;
        Ok(next)
    }

    pub(super) fn push_extra<C: ByteCharge>(
        &mut self,
        y: u64,
        parent: Parent,
        charge: &mut C,
        base: u64,
    ) -> Result<u64> {
        push_hb_map_vec(
            &mut self.extra,
            &mut self.extra_vec_bytes,
            y,
            parent,
            charge,
            base,
        )
    }

    pub(super) fn remove_extra(&mut self, y: u64) -> u64 {
        if let Some(old) = self.extra.remove(&y) {
            let freed = vec_bytes::<Parent>(old.capacity());
            self.extra_vec_bytes = self.extra_vec_bytes.saturating_sub(freed);
            freed
        } else {
            0
        }
    }

    pub(super) fn push_order<C: ByteCharge>(
        &mut self,
        item: (u64, u32),
        charge: &mut C,
        base: u64,
    ) -> Result<u64> {
        push_vec(&mut self.order, item, charge, base)
    }

    pub(super) fn retain_settled(&mut self, ctx: &Ctx, settled: &HbSet<u64>) -> Result<()> {
        retain_hb_map_checked(&mut self.first, ctx, |k| settled.contains(k))
    }

    pub(super) fn build_ranks<C: ByteCharge>(
        &self,
        ctx: &Ctx,
        charge: &mut C,
        base: u64,
    ) -> Result<(HbMap<u64, u32>, u64)> {
        let bytes = super::super::charged::table_bound(self.order.len(), size_of::<(u64, u32)>());
        charge.resize(base.saturating_add(bytes))?;
        let mut rank = HbMap::with_capacity_and_hasher(self.order.len(), Default::default());
        for (i, &(n, _)) in self.order.iter().enumerate() {
            if i.is_multiple_of(4096) {
                ctx.check()?;
            }
            rank.insert(n, i as u32);
        }
        let actual = map_bytes(&rank);
        debug_assert!(actual <= bytes);
        let next = base.saturating_add(actual);
        charge.resize(next)?;
        Ok((rank, next))
    }

    pub(super) fn ranks(&self) -> HbMap<u64, u32> {
        self.order
            .iter()
            .enumerate()
            .map(|(i, &(n, _))| (n, i as u32))
            .collect()
    }

    pub(super) fn collect_paths(
        &self,
        ctx: &Ctx,
        m: u64,
        all: bool,
        cap: usize,
        cost: Option<&HbMap<u64, Cost>>,
        rank: Option<&HbMap<u64, u32>>,
    ) -> Result<Vec<Vec<Edge>>> {
        let mut out = Vec::new();
        if cap == 0 {
            return Ok(out);
        }
        let mut noop = NoopCharge;
        let Some(mut it) = TreePathIter::open(self, m, all, rank, &mut noop, 0)? else {
            return Ok(out);
        };
        while out.len() < cap {
            let Some(p) = it.next_path(ctx, self, cost, rank, &|_| false, &mut noop, 0)? else {
                break;
            };
            out.push(p);
        }
        Ok(out)
    }
}

/// Resumable DFS path enumerator over a [`ChargedTree`], yielding one path at a time.
pub(super) struct TreePathIter {
    all: bool,
    forward: bool,
    root: u64,
    stack: Vec<(u64, usize)>,
    low: Vec<u32>,
    links: Vec<(u64, Parent)>,
    on: HbSet<u64>,
    steps: u64,
}

impl TreePathIter {
    pub(super) fn open<C: ByteCharge>(
        tree: &ChargedTree,
        m: u64,
        all: bool,
        rank: Option<&HbMap<u64, u32>>,
        charge: &mut C,
        base: u64,
    ) -> Result<Option<Self>> {
        if !tree.contains(m) {
            return Ok(None);
        }
        let init_rank = rank
            .filter(|_| all)
            .and_then(|r| r.get(&m).copied())
            .unwrap_or(0);
        let init_bytes = vec_bytes::<(u64, usize)>(4)
            .saturating_add(vec_bytes::<u32>(4))
            .saturating_add(super::super::charged::table_bound(1, size_of::<u64>()));
        charge.resize(base.saturating_add(init_bytes))?;
        let mut stack = Vec::with_capacity(4);
        stack.push((m, 0));
        let mut low = Vec::with_capacity(4);
        low.push(init_rank);
        let mut on = HbSet::with_capacity_and_hasher(1, Default::default());
        on.insert(m);
        let iter = Self {
            all,
            forward: tree.forward,
            root: tree.root,
            stack,
            low,
            links: Vec::new(),
            on,
            steps: 0,
        };
        charge.resize(base.saturating_add(iter.retained_bytes()))?;
        Ok(Some(iter))
    }

    /// Reconstruct a single path from `tree.root` to `m` (when reachable) and drop the
    /// iterator immediately.
    pub(super) fn single_path<C: ByteCharge>(
        ctx: &Ctx,
        tree: &ChargedTree,
        m: u64,
        charge: &mut C,
        base: u64,
    ) -> Result<Option<Vec<Edge>>> {
        match Self::open(tree, m, false, None, charge, base)? {
            Some(mut it) => {
                let p = it.next_path(ctx, tree, None, None, &|_| false, charge, base)?;
                drop(it);
                Ok(p)
            }
            None => Ok(None),
        }
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        vec_bytes::<(u64, usize)>(self.stack.capacity())
            .saturating_add(vec_bytes::<u32>(self.low.capacity()))
            .saturating_add(vec_bytes::<(u64, Parent)>(self.links.capacity()))
            .saturating_add(set_bytes(&self.on))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn next_path<C: ByteCharge>(
        &mut self,
        ctx: &Ctx,
        tree: &ChargedTree,
        cost: Option<&HbMap<u64, Cost>>,
        rank: Option<&HbMap<u64, u32>>,
        forbid: &dyn Fn(u64) -> bool,
        charge: &mut C,
        outer_bytes: u64,
    ) -> Result<Option<Vec<Edge>>> {
        let prune_pair = if self.all { cost.zip(rank) } else { None };
        let rank_of = |n: u64| {
            prune_pair
                .and_then(|(_, r)| r.get(&n).copied())
                .unwrap_or(0)
        };
        while let Some(top) = self.stack.last_mut() {
            self.steps += 1;
            if self.steps.is_multiple_of(4096) {
                ctx.check()?;
            }
            let x = top.0;
            if x == self.root {
                let edge_bytes = vec_bytes::<Edge>(self.links.len());
                charge.resize(
                    outer_bytes
                        .saturating_add(self.retained_bytes())
                        .saturating_add(edge_bytes),
                )?;
                let mut edges = Vec::with_capacity(self.links.len());
                if self.forward {
                    for (idx, (node, q)) in self.links.iter().rev().enumerate() {
                        if C::CHARGED && idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        edges.push(Edge {
                            from: q.node,
                            to: *node,
                            p: q.p,
                            rev: q.rev,
                        });
                    }
                } else {
                    for (idx, (node, q)) in self.links.iter().enumerate() {
                        if C::CHARGED && idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        edges.push(Edge {
                            from: *node,
                            to: q.node,
                            p: q.p,
                            rev: q.rev,
                        });
                    }
                }
                self.stack.pop();
                self.low.pop();
                self.links.pop();
                self.on.remove(&x);
                return Ok(Some(edges));
            }
            let i = top.1;
            top.1 += 1;
            match tree.parent_at(x, i, self.all) {
                Some(q) if self.on.contains(&q.node) && q.node != self.root => {}
                Some(q) if forbid(q.node) => {}
                Some(q) => {
                    let low_top = self.low.last().copied().unwrap_or(0);
                    if let Some((c_map, r_map)) = prune_pair
                        && !self.escapes(
                            ctx,
                            tree,
                            x,
                            q.node,
                            low_top,
                            c_map,
                            r_map,
                            charge,
                            outer_bytes,
                        )?
                    {
                        continue;
                    }
                    let mut base = outer_bytes.saturating_add(self.retained_bytes());
                    base = push_vec(&mut self.links, (x, q), charge, base)?;
                    base = push_vec(&mut self.stack, (q.node, 0), charge, base)?;
                    base = push_vec(&mut self.low, low_top.min(rank_of(q.node)), charge, base)?;
                    let _ = insert_hb_set(&mut self.on, q.node, charge, base)?;
                }
                None => {
                    self.stack.pop();
                    self.low.pop();
                    self.links.pop();
                    self.on.remove(&x);
                }
            }
        }
        charge.resize(outer_bytes.saturating_add(self.retained_bytes()))?;
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn escapes<C: ByteCharge>(
        &mut self,
        ctx: &Ctx,
        tree: &ChargedTree,
        x: u64,
        q: u64,
        low: u32,
        cost: &HbMap<u64, Cost>,
        rank: &HbMap<u64, u32>,
        charge: &mut C,
        outer_bytes: u64,
    ) -> Result<bool> {
        if q == tree.root {
            return Ok(true);
        }
        if rank.get(&q).is_some_and(|&r| r < low) {
            return Ok(true);
        }
        let (Some(&c), Some(&cq)) = (cost.get(&x), cost.get(&q)) else {
            return Ok(true);
        };
        if cq < c {
            return Ok(true);
        }
        let base_fixed = outer_bytes.saturating_add(self.retained_bytes());
        let mut seen: HbSet<u64> = HbSet::default();
        let mut todo: Vec<u64> = Vec::new();
        let mut base = base_fixed;
        (_, base) = insert_hb_set(&mut seen, q, charge, base)?;
        base = push_vec(&mut todo, q, charge, base)?;
        let mut found = false;
        'search: while let Some(z) = todo.pop() {
            let mut i = 0;
            while let Some(p) = tree.parent_at(z, i, true) {
                i += 1;
                self.steps += 1;
                if self.steps.is_multiple_of(4096) {
                    ctx.check()?;
                }
                let y = p.node;
                if y == tree.root {
                    found = true;
                    break 'search;
                }
                if self.on.contains(&y) {
                    continue;
                }
                match cost.get(&y) {
                    Some(&cy) if cy < c => {
                        found = true;
                        break 'search;
                    }
                    None => {
                        found = true;
                        break 'search;
                    }
                    _ => {}
                }
                let (inserted, next_base) = insert_hb_set(&mut seen, y, charge, base)?;
                base = next_base;
                if inserted {
                    base = push_vec(&mut todo, y, charge, base)?;
                }
            }
        }
        drop(seen);
        drop(todo);
        charge.resize(base_fixed)?;
        Ok(found)
    }
}

/// Pre-admitted `without_loops` cutting out zero-weight cycles from joined halves.
pub(super) fn without_loops_charged<C: ByteCharge>(
    ctx: &Ctx,
    s: u64,
    edges: Vec<Edge>,
    charge: &mut C,
    base_excluding_edges: u64,
) -> Result<Vec<Edge>> {
    let edges_bytes = vec_bytes::<Edge>(edges.capacity());
    let out_bytes = vec_bytes::<Edge>(edges.len());
    let at_bytes = super::super::charged::table_bound(
        edges.len().saturating_add(1),
        size_of::<(u64, usize)>(),
    );
    charge.resize(
        base_excluding_edges
            .saturating_add(edges_bytes)
            .saturating_add(out_bytes)
            .saturating_add(at_bytes),
    )?;
    let mut out: Vec<Edge> = Vec::with_capacity(edges.len());
    let mut at: HbMap<u64, usize> =
        HbMap::with_capacity_and_hasher(edges.len().saturating_add(1), Default::default());
    let actual_at = map_bytes(&at);
    debug_assert!(actual_at <= at_bytes);
    charge.resize(
        base_excluding_edges
            .saturating_add(edges_bytes)
            .saturating_add(vec_bytes::<Edge>(out.capacity()))
            .saturating_add(actual_at),
    )?;
    at.insert(s, 0);
    let mut ticks = 0usize;
    for e in edges {
        ticks += 1;
        if ticks.is_multiple_of(4096) {
            ctx.check()?;
        }
        if let Some(&i) = at.get(&e.to) {
            for d in out.drain(i..) {
                ticks += 1;
                if ticks.is_multiple_of(4096) {
                    ctx.check()?;
                }
                at.remove(&d.to);
            }
            at.insert(e.to, i);
            continue;
        }
        out.push(e);
        at.insert(e.to, out.len());
    }
    drop(at);
    let final_bytes = vec_bytes::<Edge>(out.capacity());
    charge.resize(base_excluding_edges.saturating_add(final_bytes))?;
    Ok(out)
}

pub(super) trait ChargedSink {
    const CHECKS: bool;
    fn put<C: ByteCharge>(
        &mut self,
        x: u64,
        step: Step,
        charge: Option<(&mut C, u64)>,
    ) -> Result<()>;
    fn len(&self) -> usize;
}

impl ChargedSink for Vec<(u64, Step)> {
    const CHECKS: bool = false;
    #[inline]
    fn put<C: ByteCharge>(
        &mut self,
        x: u64,
        step: Step,
        charge: Option<(&mut C, u64)>,
    ) -> Result<()> {
        if let Some((charge, base_excluding_out)) = charge {
            let base = base_excluding_out.saturating_add(vec_bytes::<(u64, Step)>(self.capacity()));
            let _ = push_vec(self, (x, step), charge, base)?;
        } else {
            self.push((x, step));
        }
        Ok(())
    }
    #[inline]
    fn len(&self) -> usize {
        Vec::len(self)
    }
}

impl ChargedSink for Count {
    const CHECKS: bool = true;
    #[inline]
    fn put<C: ByteCharge>(&mut self, _: u64, _: Step, _: Option<(&mut C, u64)>) -> Result<()> {
        self.0 += 1;
        Ok(())
    }
    #[inline]
    fn len(&self) -> usize {
        self.0
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_lane_charged<O: ChargedSink, C: ByteCharge>(
    dedup: bool,
    sweeps: &mut u64,
    ctx: &Ctx,
    spec: &PathSearchSpec,
    lane: &Lane,
    frontier: &[u64],
    rev: bool,
    skip_self: bool,
    out: &mut O,
    cap: usize,
    charge: Option<(&mut C, u64)>,
) -> Result<()> {
    scan_lane_impl::<O, C, true>(
        dedup, sweeps, ctx, spec, lane, frontier, rev, skip_self, out, cap, charge,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_lane_eager<O: ChargedSink>(
    dedup: bool,
    sweeps: &mut u64,
    ctx: &Ctx,
    spec: &PathSearchSpec,
    lane: &Lane,
    frontier: &[u64],
    rev: bool,
    skip_self: bool,
    out: &mut O,
    cap: usize,
) -> Result<()> {
    scan_lane_impl::<O, NoopCharge, false>(
        dedup, sweeps, ctx, spec, lane, frontier, rev, skip_self, out, cap, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_lane_impl<O: ChargedSink, C: ByteCharge, const POLL: bool>(
    dedup: bool,
    sweeps: &mut u64,
    ctx: &Ctx,
    spec: &PathSearchSpec,
    lane: &Lane,
    frontier: &[u64],
    rev: bool,
    skip_self: bool,
    out: &mut O,
    cap: usize,
    mut charge: Option<(&mut C, u64)>,
) -> Result<()> {
    let snap = &ctx.snap;
    let (kc, nc, pc) = lane.cols();
    let gc = lane.perm.col_of(crate::index::G);
    let mask = (1 << kc) | (1 << nc) | (1 << gc) | pc.map_or(0, |c| 1 << c);
    let graph = &spec.graph;
    let fixed_p = lane.p.unwrap_or(0);
    let excl: &[u64] = if lane.p.is_none() { &spec.exclude } else { &[] };
    let mut last: Option<(u64, u64, u64)> = None;
    let mut emit = |x: u64, node: u64, p: u64, g: u64, out: &mut O| -> Result<()> {
        if !graph.accepts(g) || (skip_self && node == x) {
            return Ok(());
        }
        if !excl.is_empty() && excl.binary_search(&p).is_ok() {
            return Ok(());
        }
        if dedup && last == Some((x, node, p)) {
            return Ok(());
        }
        last = Some((x, node, p));
        let ch = charge.as_mut().map(|(c, b)| (&mut **c, *b));
        out.put(x, Step { node, p, rev }, ch)
    };
    let rows = match lane.p {
        Some(p) => snap.estimate(lane.perm, &[p]),
        None => snap.len(),
    };
    let sweep = ctx.opt.batched_paths
        && frontier.len() >= 64
        && (frontier.len() as u64).saturating_mul(SWEEP_RATIO) >= rows;
    if !sweep {
        let mut scanned = 0usize;
        for &x in frontier {
            let key_buf;
            let key: &[u64] = match lane.p {
                Some(p) => {
                    key_buf = [p, x];
                    &key_buf
                }
                None => std::slice::from_ref(&x),
            };
            let on_chunk = |c: Chunk<'_>| -> Result<bool> {
                match c {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            if POLL {
                                scanned += 1;
                                if scanned.is_multiple_of(4096) {
                                    ctx.check()?;
                                }
                            }
                            let p = pc.map_or(fixed_p, |c| b.cols[c][i]);
                            emit(x, b.cols[nc][i], p, b.cols[gc][i], out)?;
                            if POLL && out.len() >= cap {
                                return Ok(false);
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        if POLL {
                            scanned += 1;
                            if scanned.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                        }
                        emit(x, k[nc], pc.map_or(fixed_p, |c| k[c]), k[gc], out)?;
                    }
                }
                if O::CHECKS {
                    ctx.check()?;
                }
                Ok(out.len() < cap)
            };
            if POLL {
                snap.scan_between_cols_checked(
                    lane.perm,
                    pad(key, 0),
                    pad(key, u64::MAX),
                    mask,
                    || ctx.check(),
                    on_chunk,
                )?;
            } else {
                snap.scan_between_cols(lane.perm, pad(key, 0), pad(key, u64::MAX), mask, on_chunk)?;
            }
        }
        return Ok(());
    }
    *sweeps += 1;
    let (first, last_node) = (frontier[0], frontier[frontier.len() - 1]);
    let (lo_buf, hi_buf);
    let (lo, hi): (&[u64], &[u64]) = match lane.p {
        Some(p) => {
            lo_buf = [p, first];
            hi_buf = [p, last_node];
            (&lo_buf, &hi_buf)
        }
        None => (
            std::slice::from_ref(&first),
            std::slice::from_ref(&last_node),
        ),
    };
    let mut j = 0;
    let mut scanned = 0usize;
    let on_chunk = |c: Chunk<'_>| -> Result<bool> {
        if POLL {
            ctx.check()?;
        }
        match c {
            Chunk::Block(b, s, e) => {
                let keys = &b.cols[kc][s..e];
                let mut i = 0;
                while i < keys.len() && j < frontier.len() {
                    if POLL {
                        scanned += 1;
                        if scanned.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                    }
                    let (k, f) = (keys[i], frontier[j]);
                    if k < f {
                        i += keys[i..].partition_point(|&x| x < f);
                    } else if k > f {
                        j += frontier[j..].partition_point(|&x| x < k);
                    } else {
                        while i < keys.len() && keys[i] == f {
                            if POLL {
                                scanned += 1;
                                if scanned.is_multiple_of(4096) {
                                    ctx.check()?;
                                }
                            }
                            let r = s + i;
                            let p = pc.map_or(fixed_p, |c| b.cols[c][r]);
                            emit(f, b.cols[nc][r], p, b.cols[gc][r], out)?;
                            i += 1;
                        }
                    }
                }
            }
            Chunk::Row(k) => {
                if POLL {
                    scanned += 1;
                    if scanned.is_multiple_of(4096) {
                        ctx.check()?;
                    }
                }
                j += frontier[j..].partition_point(|&x| x < k[kc]);
                if j < frontier.len() && frontier[j] == k[kc] {
                    emit(k[kc], k[nc], pc.map_or(fixed_p, |c| k[c]), k[gc], out)?;
                }
            }
        }
        Ok(j < frontier.len())
    };
    if POLL {
        snap.scan_between_cols_checked(
            lane.perm,
            pad(lo, 0),
            pad(hi, u64::MAX),
            mask,
            || ctx.check(),
            on_chunk,
        )?;
    } else {
        snap.scan_between_cols(lane.perm, pad(lo, 0), pad(hi, u64::MAX), mask, on_chunk)?;
    }
    Ok(())
}
