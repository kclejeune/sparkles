//! Incremental ELK-style taxonomy patching for [`super::Taxonomy`].
//!
//! On incremental edits where only a small set `D` of saturated contexts changed,
//! [`RetainedTaxonomy`] avoids re-reading all classes' subsumers and re-running full
//! transitive reduction over the entire class hierarchy. It retains compact integer
//! tables (no duplicated class IRI strings, exact per-node capacities) and recomputes
//! equivalence classes and direct parents strictly for the closed equivalence-affected
//! set `E` and its former direct children. All retained growth, scratch structures,
//! copied subsumer rows, and multi-chunk materialization overlap are admitted against
//! `budget` before allocation via [`PatchMeter`], and every inner row scan polls `stop`.
//! A class whose context was cleared and derived again with the superclasses that the
//! taxonomy already gives it is left out of the affected set first, since an edit clears
//! every context that may depend on it (roadmap item 1365).
//! Whenever global structure changes (inconsistency, `owl:Thing` subsumers changing,
//! or affected classes exceeding threshold), it falls back cleanly to full [`super::build`].

use super::super::index::{Ex, Node as Ix, TOP};
use super::super::{Error, Marks, Saturation, retract};
use super::super::{hash_table_size, next_hash_table_bytes};
use super::{
    BOTTOM_NODE, GREEDY_MAX, Halt, NONE, Node, POLL_EVERY, TAXONOMY_ARC_OVERHEAD, TOP_NODE,
    Taxonomy, TaxonomyData, joined,
};
use crate::model::Class;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::Cell;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Floor on the number of affected classes permitted in incremental patching before
/// falling back to a full taxonomy build.
pub(in crate::classify) const PATCH_FLOOR: usize = 4096;

/// Unified memory meter owning both retained [`RetainedTaxonomy`] buffers and transient
/// scratch / output allocations during [`RetainedTaxonomy::patch`].
struct PatchMeter<'a> {
    budget: &'a dyn Fn(usize) -> bool,
    live: Cell<usize>,
    peak: Cell<usize>,
}

impl<'a> PatchMeter<'a> {
    fn new(initial_live: usize, budget: &'a dyn Fn(usize) -> bool) -> Result<Self, Halt> {
        if !budget(initial_live) {
            return Err(Halt::Memory(initial_live));
        }
        Ok(Self {
            budget,
            live: Cell::new(initial_live),
            peak: Cell::new(initial_live),
        })
    }

    fn reach(&self, bytes: usize) -> Result<(), Halt> {
        if bytes <= self.peak.get() {
            return Ok(());
        }
        if !(self.budget)(bytes) {
            return Err(Halt::Memory(bytes));
        }
        self.peak.set(bytes);
        Ok(())
    }

    fn grow(&self, bytes: usize) -> Result<(), Halt> {
        let next = self.live.get().saturating_add(bytes);
        self.reach(next)?;
        self.live.set(next);
        Ok(())
    }

    fn regrow(&self, old: usize, new: usize) -> Result<(), Halt> {
        self.reach(self.live.get().saturating_add(new))?;
        self.live
            .set(self.live.get().saturating_sub(old).saturating_add(new));
        Ok(())
    }

    fn free(&self, bytes: usize) {
        self.live.set(self.live.get().saturating_sub(bytes));
    }

    fn alloc_vec<T>(&self, cap: usize) -> Result<Vec<T>, Halt> {
        let bytes = cap.saturating_mul(std::mem::size_of::<T>());
        self.grow(bytes)?;
        let v = Vec::with_capacity(cap);
        let actual = v.capacity().saturating_mul(std::mem::size_of::<T>());
        if actual > bytes {
            self.grow(actual - bytes)?;
        }
        Ok(v)
    }

    fn alloc_filled<T: Clone>(&self, len: usize, val: T) -> Result<Vec<T>, Halt> {
        let mut v = self.alloc_vec(len)?;
        v.resize(len, val);
        Ok(v)
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> Result<(), Halt> {
        if v.len() == v.capacity() {
            let size = std::mem::size_of::<T>();
            let old = v.capacity();
            let new = next_cap(old, size);
            self.regrow(old.saturating_mul(size), new.saturating_mul(size))?;
            v.reserve_exact(new - v.len());
            let actual = v.capacity().saturating_mul(size);
            let admitted = new.saturating_mul(size);
            if actual > admitted {
                self.grow(actual - admitted)?;
            }
        }
        v.push(x);
        Ok(())
    }

    fn insert_at<T>(&self, v: &mut Vec<T>, pos: usize, x: T) -> Result<(), Halt> {
        if v.len() == v.capacity() {
            let size = std::mem::size_of::<T>();
            let old = v.capacity();
            let new = next_cap(old, size);
            self.regrow(old.saturating_mul(size), new.saturating_mul(size))?;
            v.reserve_exact(new - v.len());
            let actual = v.capacity().saturating_mul(size);
            let admitted = new.saturating_mul(size);
            if actual > admitted {
                self.grow(actual - admitted)?;
            }
        }
        v.insert(pos, x);
        Ok(())
    }

    fn resize_vec<T: Clone>(&self, v: &mut Vec<T>, new_len: usize, val: T) -> Result<(), Halt> {
        if new_len > v.capacity() {
            let size = std::mem::size_of::<T>();
            let old_cap = v.capacity();
            let new_cap = new_len.max(next_cap(old_cap, size));
            let old_bytes = old_cap.saturating_mul(size);
            let new_bytes = new_cap.saturating_mul(size);
            self.regrow(old_bytes, new_bytes)?;
            v.reserve_exact(new_cap - v.len());
            let actual_bytes = v.capacity().saturating_mul(size);
            if actual_bytes > new_bytes {
                self.grow(actual_bytes - new_bytes)?;
            }
        }
        v.resize(new_len, val);
        Ok(())
    }

    fn set_insert<T: Eq + Hash>(&self, set: &mut FxHashSet<T>, val: T) -> Result<bool, Halt> {
        if set.contains(&val) {
            return Ok(false);
        }
        let entry = std::mem::size_of::<T>();
        if set.len() == set.capacity() {
            let cap = set.capacity();
            let old = hash_table_size(cap, entry);
            let new = next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            self.regrow(old, new)?;
            set.insert(val);
            let actual = hash_table_size(set.capacity(), entry);
            if actual < new {
                self.free(new - actual);
            } else if actual > new {
                self.grow(actual - new)?;
            }
            return Ok(true);
        }
        Ok(set.insert(val))
    }

    fn map_insert<K: Eq + Hash, V>(
        &self,
        map: &mut FxHashMap<K, V>,
        key: K,
        val: V,
    ) -> Result<(), Halt> {
        if let Some(slot) = map.get_mut(&key) {
            *slot = val;
            return Ok(());
        }
        let entry = std::mem::size_of::<(K, V)>();
        if map.len() == map.capacity() {
            let cap = map.capacity();
            let old = hash_table_size(cap, entry);
            let new = next_hash_table_bytes(cap, entry).unwrap_or(usize::MAX);
            self.regrow(old, new)?;
            map.insert(key, val);
            let actual = hash_table_size(map.capacity(), entry);
            if actual < new {
                self.free(new - actual);
            } else if actual > new {
                self.grow(actual - new)?;
            }
            return Ok(());
        }
        map.insert(key, val);
        Ok(())
    }

    fn free_vec<T>(&self, v: Vec<T>) {
        let bytes = v.capacity().saturating_mul(std::mem::size_of::<T>());
        drop(v);
        self.free(bytes);
    }

    fn free_set<T>(&self, s: FxHashSet<T>) {
        let bytes = hash_table_size(s.capacity(), std::mem::size_of::<T>());
        drop(s);
        self.free(bytes);
    }

    fn free_map<K, V>(&self, m: FxHashMap<K, V>) {
        let bytes = hash_table_size(m.capacity(), std::mem::size_of::<(K, V)>());
        drop(m);
        self.free(bytes);
    }
}

fn next_cap(cap: usize, size: usize) -> usize {
    if cap == 0 {
        match size {
            1 => 8,
            0..=1024 => 4,
            _ => 1,
        }
    } else {
        cap.saturating_mul(2)
    }
}

/// Retained compact integer representation of a consistent [`Taxonomy`], referencing
/// class IRIs in [`Saturation::interner`] without duplicating IRI strings.
pub(in crate::classify) struct RetainedTaxonomy {
    /// Met classes in strict IRI order: `(interner_class_id, ex)`.
    classes: Vec<(u32, Ex)>,
    /// `node_of_ex[ex]` is the node index (`0` = TOP, `1` = BOTTOM, `2..` = ordinary)
    /// for visible met classes, or `NONE` otherwise.
    node_of_ex: Vec<u32>,
    /// Ordinary member `Ex`s of each node (excluding `owl:Thing` / `owl:Nothing`),
    /// strictly sorted in IRI order.
    node_members: Vec<Vec<Ex>>,
    /// Strictly sorted parent node indices of each node.
    node_parents: Vec<Vec<u32>>,
    /// Strictly sorted child node indices of each node.
    node_children: Vec<Vec<u32>>,
    /// Sorted named subsumers of `owl:Thing` (excluding `TOP`), both visible and hidden,
    /// used to verify `TOP` stability in O(|top_subs|).
    top_subs: Vec<Ex>,
    /// Cached immutable public taxonomy snapshot matching the current integer tables,
    /// shared in O(1) on zero-change incremental edits.
    cached: Option<Arc<TaxonomyData>>,
    /// Estimated heap bytes of `cached` (`0` when `cached` is `None`).
    cached_bytes: usize,
    /// Physical retained heap bytes (integer tables plus `cached_bytes`).
    bytes: usize,
}

impl RetainedTaxonomy {
    /// Physical heap bytes retained by this incremental taxonomy cache, including any
    /// cached immutable [`Taxonomy`] snapshot it keeps alive between runs.
    pub(in crate::classify) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Retained bytes not already backed by an independent shared `storage_lease` on
    /// `TaxonomyData` (i.e. `table_bytes()` when `cached` carries a shared pool lease,
    /// or `bytes()` otherwise).
    pub(in crate::classify) fn unleased_bytes(&self) -> usize {
        if self.cached.as_ref().is_some_and(|c| c.has_shared_memory()) {
            self.table_bytes()
        } else {
            self.bytes()
        }
    }

    /// Physical heap bytes of the compact integer tables alone, excluding any cached
    /// immutable [`Taxonomy`] snapshot shared with the returned [`Taxonomy`].
    pub(in crate::classify) fn table_bytes(&self) -> usize {
        self.bytes.saturating_sub(self.cached_bytes)
    }

    /// Estimated heap bytes of the cached immutable [`Taxonomy`] snapshot, or `0` when
    /// none is cached.
    #[cfg(test)]
    pub(in crate::classify) fn cached_bytes(&self) -> usize {
        self.cached_bytes
    }

    /// Whether this retained taxonomy currently shares its cached immutable snapshot with
    /// `tax`.
    pub(in crate::classify) fn caches(&self, tax: &Taxonomy) -> bool {
        self.cached
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &tax.inner))
    }

    /// Drops the cached immutable [`Taxonomy`] snapshot while keeping the compact integer
    /// tables for incremental patching.
    pub(in crate::classify) fn drop_cached(&mut self) {
        if self.cached.take().is_some() {
            let old = std::mem::take(&mut self.cached_bytes);
            self.bytes = self.bytes.saturating_sub(old);
        }
    }

    /// Number of visible met classes stored in this retained taxonomy.
    pub(in crate::classify) fn class_count(&self) -> usize {
        self.classes.len()
    }

    /// Marks the old hierarchy nodes whose contexts could hold both sides of a
    /// removed inclusion. Either named side bounds the search by its descendants.
    /// Bottom has no edges and can lose a disjointness clash independently.
    /// If a pair has no usable bound, or traversal costs more than a linear scan,
    /// the caller checks all contexts. The stack borrows the empty dirty list.
    pub(in crate::classify) fn removal_candidates(
        &self,
        removed: &[(Ex, Ex)],
        marks: &mut Marks,
        stack: &mut Vec<Ex>,
        work: &mut retract::Work<'_>,
    ) -> Result<bool, Error> {
        debug_assert!(stack.is_empty());
        debug_assert!(self.node_members.len() <= marks.0.len() * 64);
        marks.insert(BOTTOM_NODE as u32);
        let mut remaining = self.class_count();
        for &(a, b) in removed {
            work.tick(1)?;
            let Some(root) = [a, b].into_iter().find_map(|e| {
                self.node_of_ex
                    .get(e as usize)
                    .copied()
                    .filter(|&n| n != NONE && n != TOP_NODE as u32)
            }) else {
                return Ok(false);
            };
            if !marks.insert(root) {
                continue;
            }
            if stack.capacity() == 0 {
                return Ok(false);
            }
            stack.push(root);
            while let Some(node) = stack.pop() {
                work.tick(1)?;
                for &child in &self.node_children[node as usize] {
                    work.tick(1)?;
                    if remaining == 0 || stack.len() == stack.capacity() {
                        stack.clear();
                        return Ok(false);
                    }
                    remaining -= 1;
                    if marks.insert(child) {
                        stack.push(child);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Anonymous, hidden and newly interned expressions have no hierarchy row.
    pub(in crate::classify) fn removal_candidate(&self, e: Ex, marks: &Marks) -> bool {
        self.node_of_ex
            .get(e as usize)
            .is_none_or(|&n| n == NONE || marks.has(n))
    }

    fn compute_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(self.cached_bytes)
            .saturating_add(
                self.classes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, Ex)>()),
            )
            .saturating_add(
                self.node_of_ex
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.node_members
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<Ex>>()),
            )
            .saturating_add(
                self.node_parents
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<u32>>()),
            )
            .saturating_add(
                self.node_children
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<u32>>()),
            )
            .saturating_add(
                self.top_subs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Ex>()),
            );
        for v in &self.node_members {
            total = total.saturating_add(v.capacity().saturating_mul(std::mem::size_of::<Ex>()));
        }
        for v in &self.node_parents {
            total = total.saturating_add(v.capacity().saturating_mul(std::mem::size_of::<u32>()));
        }
        for v in &self.node_children {
            total = total.saturating_add(v.capacity().saturating_mul(std::mem::size_of::<u32>()));
        }
        total
    }

    /// Captures a [`RetainedTaxonomy`] from the finished tables of [`super::build`].
    /// Allocates exact per-node member/parent/child capacities (avoiding 4-slot singleton
    /// over-allocation) and admits the exact retained footprint against `budget` before
    /// allocating. Returns `None` if `budget` refuses, without failing the enclosing build.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture(
        k: &Saturation,
        classes_in: &[(&Class, Ex)],
        inner: &Arc<TaxonomyData>,
        top_subs: Vec<Ex>,
        live_bytes: usize,
        stop: &(dyn Fn() -> bool + Sync),
        budget: &dyn Fn(usize) -> bool,
    ) -> Result<Option<Self>, Halt> {
        let nodes = &inner.nodes;
        let n = classes_in.len();
        let num_nodes = nodes.len();
        let mut links = 0usize;
        let mut member_slots = 0usize;
        let mut steps = 0usize;
        for (nid, nd) in nodes.iter().enumerate() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let prefix = usize::from(nid == TOP_NODE || nid == BOTTOM_NODE);
            member_slots = member_slots.saturating_add(nd.classes.len().saturating_sub(prefix));
            links = links.saturating_add(nd.parents.len());
        }
        let cached_bytes = inner.estimated_bytes();
        let est = std::mem::size_of::<Self>()
            .saturating_add(n.saturating_mul(std::mem::size_of::<(u32, Ex)>()))
            .saturating_add(k.interner.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(
                num_nodes.saturating_mul(
                    std::mem::size_of::<Vec<Ex>>()
                        .saturating_add(std::mem::size_of::<Vec<u32>>().saturating_mul(2)),
                ),
            )
            .saturating_add(member_slots.saturating_mul(std::mem::size_of::<Ex>()))
            .saturating_add(links.saturating_mul(std::mem::size_of::<u32>().saturating_mul(2)))
            .saturating_add(
                top_subs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Ex>()),
            );
        if !budget(live_bytes.saturating_add(est)) {
            return Ok(None);
        }
        let mut classes = Vec::with_capacity(n);
        let mut node_of_ex = vec![NONE; k.interner.len()];
        let mut node_members: Vec<Vec<Ex>> = Vec::with_capacity(num_nodes);
        for (nid, nd) in nodes.iter().enumerate() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let prefix = usize::from(nid == TOP_NODE || nid == BOTTOM_NODE);
            node_members.push(Vec::with_capacity(nd.classes.len().saturating_sub(prefix)));
        }
        for (i, &(_, ex)) in classes_in.iter().enumerate() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let class_id = match k.interner.nodes[ex as usize] {
                Ix::Class(id) => id,
                _ => return Ok(None),
            };
            classes.push((class_id, ex));
            let nid = inner.at[i].0;
            node_of_ex[ex as usize] = nid;
            node_members[nid as usize].push(ex);
        }
        let mut node_parents = Vec::with_capacity(num_nodes);
        let mut node_children = Vec::with_capacity(num_nodes);
        for nd in nodes {
            let mut ps = Vec::with_capacity(nd.parents.len());
            for &p in &nd.parents {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                ps.push(p as u32);
            }
            let mut cs = Vec::with_capacity(nd.children.len());
            for &c in &nd.children {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                cs.push(c as u32);
            }
            node_parents.push(ps);
            node_children.push(cs);
        }
        let mut ret = Self {
            classes,
            node_of_ex,
            node_members,
            node_parents,
            node_children,
            top_subs,
            cached: Some(Arc::clone(inner)),
            cached_bytes,
            bytes: 0,
        };
        ret.bytes = ret.compute_bytes();
        debug_assert!(
            ret.table_bytes() <= est,
            "RetainedTaxonomy::capture allocated {} table bytes > admitted estimate {est}",
            ret.table_bytes()
        );
        Ok(Some(ret))
    }

    /// Incrementally updates this [`RetainedTaxonomy`] using the set `dirty_ex` of
    /// saturated contexts that were cleared or modified since the last classification,
    /// then materializes the exact [`Taxonomy`] matching a fresh [`super::build`].
    ///
    /// Expects `budget` to be anchored at the caller's live memory **excluding**
    /// `self.bytes()`, because this method creates a unified [`PatchMeter`] seeded with
    /// `self.bytes()` that accounts for retained growth, transient scratch, and final
    /// output overlap together.
    ///
    /// Returns `Ok(None)` when the change requires a full rebuild (inconsistency,
    /// `owl:Thing` subsumer change, or affected set exceeding threshold).
    pub(in crate::classify) fn patch(
        &mut self,
        k: &Saturation,
        consistent: bool,
        dirty_ex: &[Ex],
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
        budget: &dyn Fn(usize) -> bool,
    ) -> Result<Option<(Taxonomy, usize)>, Halt> {
        if !consistent {
            return Ok(None);
        }
        if stop() {
            return Err(Halt::Stopped);
        }
        let meter = PatchMeter::new(self.unleased_bytes(), budget)?;
        let exprs = k.interner.len();

        // Check TOP stability: if TOP itself was modified, or any TOP-equivalent or
        // hidden class changed when TOP has subsumers, or TOP's direct named subsumers
        // changed, fall back cleanly to full `taxonomy::build`.
        let mut cur_top_subs: Vec<Ex> = Vec::new();
        let mut top_steps = 0usize;
        k.visit_satisfiable_named_subsumers(
            TOP,
            || {
                if top_steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                top_steps += 1;
                Ok(())
            },
            |x| {
                if x != TOP {
                    meter.push(&mut cur_top_subs, x)?;
                }
                Ok(())
            },
        )?;
        cur_top_subs.sort_unstable();
        cur_top_subs.dedup();
        let top_same = cur_top_subs == self.top_subs;
        meter.free_vec(cur_top_subs);
        if !top_same {
            return Ok(None);
        }
        let top_non_empty = !self.top_subs.is_empty();
        for (i, &e) in dirty_ex.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            if e == TOP {
                return Ok(None);
            }
            let old_n = self.node_of_ex.get(e as usize).copied().unwrap_or(NONE);
            if old_n == TOP_NODE as u32 {
                return Ok(None);
            }
            if top_non_empty
                && let Some(&Ix::Class(cid)) = k.interner.nodes.get(e as usize)
                && !k.interner.met.get(cid as usize).copied().unwrap_or(false)
            {
                return Ok(None);
            }
        }

        // Scan `met` to detect added or removed visible classes.
        let mut added_classes: Vec<(u32, Ex)> = Vec::new();
        for (cid, &met) in k.interner.met.iter().enumerate() {
            if cid.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            if !met {
                continue;
            }
            if let Some(ex) = k.interner.get(&Ix::Class(cid as u32))
                && self.node_of_ex.get(ex as usize).copied().unwrap_or(NONE) == NONE
            {
                meter.push(&mut added_classes, (cid as u32, ex))?;
            }
        }
        let mut removed_classes: Vec<Ex> = Vec::new();
        for (i, &(cid, ex)) in self.classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            if !k.interner.met.get(cid as usize).copied().unwrap_or(false) {
                if self.node_of_ex[ex as usize] == TOP_NODE as u32 {
                    return Ok(None);
                }
                meter.push(&mut removed_classes, ex)?;
            }
        }

        if top_non_empty && !added_classes.is_empty() {
            return Ok(None);
        }

        // Collect all visible met dirty classes + newly added classes.
        let mut dirty_named: Vec<Ex> = Vec::new();
        for (i, &e) in dirty_ex.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            if k.is_visible_class(e) {
                meter.push(&mut dirty_named, e)?;
            }
        }
        for (i, &(_, ex)) in added_classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            meter.push(&mut dirty_named, ex)?;
        }
        dirty_named.sort_unstable();
        dirty_named.dedup();

        let threshold = (self.classes.len() / 8).max(PATCH_FLOOR);
        // An edit clears every context that may depend on it, and most of them derive
        // what they held again, so only the classes whose superclasses changed count.
        let compare = removed_classes.len() <= threshold && k.top_row_closed();
        #[cfg(test)]
        let compare =
            compare && !super::super::retained_norm::TAXONOMY_ALL_CHANGED.with(|c| c.get());
        if compare {
            let most = threshold - removed_classes.len();
            if !self.retain_changed(k, &mut dirty_named, most, threads, stop, &meter)? {
                return Ok(None);
            }
        }
        if dirty_named.len().saturating_add(removed_classes.len()) > threshold {
            return Ok(None);
        }

        // Zero-change fast path: share the cached immutable `Taxonomy` in O(1) without
        // rematerializing nodes, falling back to `materialize` only if no snapshot is cached.
        if dirty_named.is_empty() && added_classes.is_empty() && removed_classes.is_empty() {
            meter.free_vec(added_classes);
            meter.free_vec(removed_classes);
            meter.free_vec(dirty_named);
            if let Some(cached) = &self.cached {
                #[cfg(test)]
                super::super::retained_norm::TAXONOMY_ZERO_CHANGE_REUSES
                    .with(|c| c.set(c.get() + 1));
                return Ok(Some((
                    Taxonomy::from_arc(Arc::clone(cached)),
                    self.cached_bytes,
                )));
            }
            return self.materialize(k, threads, stop, &meter, None).map(Some);
        }
        // Keep an exclusively owned, unleased snapshot charged in full
        // until the partition is known. Pinned readers and storage leases
        // always use the immutable publication path.
        let mut reusable = None;
        let mut lookup = None;
        let mut page_bytes = 0;
        if let Some(mut old_arc) = self.cached.take() {
            let old_cached = std::mem::take(&mut self.cached_bytes);
            self.bytes = self.bytes.saturating_sub(old_cached);
            page_bytes = old_arc
                .at
                .capacity()
                .checked_mul(size_of::<(u32, u32)>())
                .and_then(|b| b.checked_add(super::LOOKUP_HEADER))
                .ok_or(Halt::Memory(usize::MAX))?;
            if !old_arc.has_shared_memory()
                && added_classes.is_empty()
                && removed_classes.is_empty()
                && Arc::get_mut(&mut old_arc).is_some()
            {
                reusable = Some(old_arc);
            } else {
                if old_arc.has_shared_memory() {
                    meter.grow(page_bytes)?;
                } else {
                    meter.free(old_cached - page_bytes);
                }
                lookup = Some(Arc::clone(&old_arc.at));
            }
        }
        if self.node_of_ex.len() < exprs {
            meter.resize_vec(&mut self.node_of_ex, exprs, NONE)?;
        }

        // Step 1: Read subsumers for dirty classes (polled + metered) and propagate bottom.
        let mut dirty_set: FxHashSet<Ex> = FxHashSet::default();
        for (i, &e) in dirty_named.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            meter.set_insert(&mut dirty_set, e)?;
        }
        let mut removed_set: FxHashSet<Ex> = FxHashSet::default();
        for (i, &e) in removed_classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            meter.set_insert(&mut removed_set, e)?;
        }
        let mut sub_cache: FxHashMap<Ex, (bool, Vec<Ex>)> = FxHashMap::default();
        let mut sub_cache_inner_bytes = 0usize;
        let mut new_bottom: FxHashMap<Ex, bool> = FxHashMap::default();
        let mut steps = 0usize;

        let mut bottom_queue: Vec<Ex> = Vec::new();
        let mut any_left_bottom = false;
        for &e in &dirty_named {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let (raw_b, vis) = read_visible_subs(
                k,
                e,
                &mut sub_cache,
                &mut sub_cache_inner_bytes,
                &mut steps,
                stop,
                &meter,
            )?;
            let mut is_b = *raw_b;
            if !is_b {
                for &x in vis {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    if x != e && k.raw_has_subsumer(x, e) && k.is_bottom(x) {
                        is_b = true;
                        break;
                    }
                }
            }
            meter.map_insert(&mut new_bottom, e, is_b)?;
            if is_b {
                meter.push(&mut bottom_queue, e)?;
            } else if self.node_of_ex[e as usize] == BOTTOM_NODE as u32 {
                any_left_bottom = true;
            }
        }
        meter.free_vec(dirty_named);

        // Propagate bottom across mutual subsumption from newly bottom classes.
        while let Some(u) = bottom_queue.pop() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let vis_len = read_visible_subs(
                k,
                u,
                &mut sub_cache,
                &mut sub_cache_inner_bytes,
                &mut steps,
                stop,
                &meter,
            )?
            .1
            .len();
            for vi in 0..vis_len {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let x = sub_cache[&u].1[vi];
                if x == u || !k.raw_has_subsumer(x, u) {
                    continue;
                }
                let already = new_bottom
                    .get(&x)
                    .copied()
                    .unwrap_or_else(|| self.node_of_ex[x as usize] == BOTTOM_NODE as u32);
                if !already {
                    meter.map_insert(&mut new_bottom, x, true)?;
                    meter.set_insert(&mut dirty_set, x)?;
                    meter.push(&mut bottom_queue, x)?;
                }
            }
        }
        meter.free_vec(bottom_queue);

        // If any class left BOTTOM_NODE, verify no remaining BOTTOM_NODE member was
        // only bottom via equivalence to it.
        if any_left_bottom {
            let bottom_len = self.node_members[BOTTOM_NODE].len();
            if bottom_len > PATCH_FLOOR {
                return Ok(None);
            }
            for bi in 0..bottom_len {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let u = self.node_members[BOTTOM_NODE][bi];
                if removed_set.contains(&u) || dirty_set.contains(&u) {
                    continue;
                }
                if !k.is_bottom(u) {
                    let (_, vis) = read_visible_subs(
                        k,
                        u,
                        &mut sub_cache,
                        &mut sub_cache_inner_bytes,
                        &mut steps,
                        stop,
                        &meter,
                    )?;
                    let mut still_b = false;
                    for &x in vis {
                        if steps.is_multiple_of(POLL_EVERY) && stop() {
                            return Err(Halt::Stopped);
                        }
                        steps += 1;
                        if x != u && k.raw_has_subsumer(x, u) && k.is_bottom(x) {
                            still_b = true;
                            break;
                        }
                    }
                    if !still_b {
                        meter.set_insert(&mut dirty_set, u)?;
                        meter.map_insert(&mut new_bottom, u, false)?;
                    }
                }
            }
        }

        let is_now_bottom = |e: Ex, new_bottom: &FxHashMap<Ex, bool>, node_of_ex: &[u32]| -> bool {
            new_bottom
                .get(&e)
                .copied()
                .unwrap_or_else(|| node_of_ex.get(e as usize).copied() == Some(BOTTOM_NODE as u32))
        };

        // Step 2: Compute closed equivalence-affected set `eq_set` and `affected_old_nodes`.
        let mut affected_old_nodes: FxHashSet<u32> = FxHashSet::default();
        let mut eq_set: FxHashSet<Ex> = FxHashSet::default();

        for &r in &removed_classes {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let old_n = self.node_of_ex[r as usize];
            mark_old_node(
                old_n,
                &mut affected_old_nodes,
                &mut eq_set,
                &self.node_members,
                &removed_set,
                &mut steps,
                stop,
                &meter,
            )?;
        }
        let mut dirty_list: Vec<Ex> = meter.alloc_vec(dirty_set.len())?;
        dirty_list.extend(dirty_set.iter().copied());
        meter.free_set(dirty_set);
        for d in &dirty_list {
            let d = *d;
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            meter.set_insert(&mut eq_set, d)?;
            let old_n = self.node_of_ex[d as usize];
            mark_old_node(
                old_n,
                &mut affected_old_nodes,
                &mut eq_set,
                &self.node_members,
                &removed_set,
                &mut steps,
                stop,
                &meter,
            )?;
            if !is_now_bottom(d, &new_bottom, &self.node_of_ex) && old_n != TOP_NODE as u32 {
                let vis_len = read_visible_subs(
                    k,
                    d,
                    &mut sub_cache,
                    &mut sub_cache_inner_bytes,
                    &mut steps,
                    stop,
                    &meter,
                )?
                .1
                .len();
                for vi in 0..vis_len {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    let x = sub_cache[&d].1[vi];
                    if x == d || is_now_bottom(x, &new_bottom, &self.node_of_ex) {
                        continue;
                    }
                    let old_nx = self.node_of_ex[x as usize];
                    if old_nx == TOP_NODE as u32 {
                        continue;
                    }
                    if k.raw_has_subsumer(x, d) {
                        meter.set_insert(&mut eq_set, x)?;
                        mark_old_node(
                            old_nx,
                            &mut affected_old_nodes,
                            &mut eq_set,
                            &self.node_members,
                            &removed_set,
                            &mut steps,
                            stop,
                            &meter,
                        )?;
                    }
                }
            }
        }
        meter.free_vec(dirty_list);
        if eq_set.len() > threshold {
            return Ok(None);
        }

        // Step 3: Partition live satisfiable non-top classes in `eq_set` into new
        // equivalence classes, each represented by its lexicographically smallest IRI.
        let mut group_map: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        let mut group_inner_bytes = 0usize;
        for &e in &eq_set {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            if is_now_bottom(e, &new_bottom, &self.node_of_ex)
                || self.node_of_ex[e as usize] == TOP_NODE as u32
            {
                continue;
            }
            let vis = &read_visible_subs(
                k,
                e,
                &mut sub_cache,
                &mut sub_cache_inner_bytes,
                &mut steps,
                stop,
                &meter,
            )?
            .1;
            let mut rep = e;
            let mut rep_iri = iri_of(k, e);
            for &b in vis {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                if b == e
                    || is_now_bottom(b, &new_bottom, &self.node_of_ex)
                    || self.node_of_ex[b as usize] == TOP_NODE as u32
                {
                    continue;
                }
                let b_iri = iri_of(k, b);
                if b_iri < rep_iri && k.raw_has_subsumer(b, e) {
                    rep = b;
                    rep_iri = b_iri;
                }
            }
            if !group_map.contains_key(&rep) {
                meter.map_insert(&mut group_map, rep, Vec::new())?;
            }
            let g = group_map.get_mut(&rep).expect("just inserted");
            let before = g.capacity().saturating_mul(std::mem::size_of::<Ex>());
            meter.push(g, e)?;
            let after = g.capacity().saturating_mul(std::mem::size_of::<Ex>());
            group_inner_bytes = group_inner_bytes
                .saturating_sub(before)
                .saturating_add(after);
        }
        // Release `sub_cache` before allocating remap/output structures.
        meter.free(sub_cache_inner_bytes);
        meter.free_map(sub_cache);

        let mut new_groups: Vec<Vec<Ex>> = meter.alloc_vec(group_map.len())?;
        let gm_table_bytes =
            hash_table_size(group_map.capacity(), std::mem::size_of::<(Ex, Vec<Ex>)>());
        for (_, mut g) in group_map {
            g.sort_unstable_by(|&a, &b| iri_of(k, a).cmp(iri_of(k, b)));
            new_groups.push(g);
        }
        meter.free(gm_table_bytes);
        new_groups.sort_unstable_by(|a, b| iri_of(k, a[0]).cmp(iri_of(k, b[0])));

        // Step 4: Check whether the Zero-Shift Fast Path applies (no class added/removed,
        // no bottom membership change, exact same node partition in exact same order).
        let mut affected_sorted: Vec<u32> = meter.alloc_vec(affected_old_nodes.len())?;
        affected_sorted.extend(affected_old_nodes.iter().copied());
        affected_sorted.sort_unstable();
        let bottom_unchanged = eq_set.iter().all(|&e| {
            is_now_bottom(e, &new_bottom, &self.node_of_ex)
                == (self.node_of_ex[e as usize] == BOTTOM_NODE as u32)
        });
        let zero_shift = added_classes.is_empty()
            && removed_classes.is_empty()
            && bottom_unchanged
            && new_groups.len() == affected_sorted.len()
            && affected_sorted
                .iter()
                .zip(&new_groups)
                .all(|(&nid, grp)| self.node_members[nid as usize] == *grp);

        if zero_shift {
            // Release no-longer-needed scratch before recomputing direct parents.
            meter.free(group_inner_bytes);
            meter.free_vec(new_groups);
            meter.free_vec(added_classes);
            meter.free_vec(removed_classes);
            meter.free_set(removed_set);
            meter.free_set(affected_old_nodes);
            meter.free_set(eq_set);
            meter.free_map(new_bottom);

            let mut recompute: Vec<u32> = Vec::new();
            for &nid in &affected_sorted {
                meter.push(&mut recompute, nid)?;
                for &c in &self.node_children[nid as usize] {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    meter.push(&mut recompute, c)?;
                }
            }
            meter.free_vec(affected_sorted);
            recompute.sort_unstable();
            recompute.dedup();
            for &u in &recompute {
                let old_ps = std::mem::take(&mut self.node_parents[u as usize]);
                for &p in &old_ps {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    let ch = &mut self.node_children[p as usize];
                    if let Ok(pos) = ch.binary_search(&u) {
                        ch.remove(pos);
                    }
                }
                meter.free_vec(old_ps);
            }
            for &u in &recompute {
                let rep = self.node_members[u as usize][0];
                let new_ps = direct_parents_incremental(
                    u,
                    rep,
                    k,
                    &self.node_of_ex,
                    &self.node_members,
                    stop,
                    &meter,
                )?;
                for &p in &new_ps {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    let ch = &mut self.node_children[p as usize];
                    if let Err(pos) = ch.binary_search(&u) {
                        meter.insert_at(ch, pos, u)?;
                    }
                }
                self.node_parents[u as usize] = new_ps;
            }
            if let Some(mut arc) = reusable {
                // Only recomputed parent lists and their old and new reverse
                // edges can differ. Keep the original class strings and the
                // complete IRI lookup page. Never mutate a published reader.
                let data = Arc::get_mut(&mut arc).expect("snapshot remained private");
                for &u in &recompute {
                    if stop() {
                        return Err(Halt::Stopped);
                    }
                    let u = u as usize;
                    let new = &self.node_parents[u];
                    let node = &data.nodes[u];
                    if node
                        .parents
                        .iter()
                        .copied()
                        .eq(new.iter().map(|&p| p as usize))
                    {
                        continue;
                    }
                    let old = std::mem::take(&mut data.nodes[u].parents);
                    let old_bytes = old.capacity() * size_of::<usize>();
                    for p in old.iter().copied().chain(new.iter().map(|&p| p as usize)) {
                        if steps.is_multiple_of(POLL_EVERY) && stop() {
                            return Err(Halt::Stopped);
                        }
                        steps += 1;
                        let children = &mut data.nodes[p].children;
                        let before = children.capacity();
                        let included = self.node_children[p].binary_search(&(u as u32)).is_ok();
                        match (children.binary_search(&u), included) {
                            (Ok(i), false) => {
                                children.remove(i);
                            }
                            (Err(i), true) => meter.insert_at(children, i, u)?,
                            _ => {}
                        }
                        data.estimated_bytes += (children.capacity() - before) * size_of::<usize>();
                    }
                    meter.free_vec(old);
                    let mut parents = meter.alloc_vec(new.len())?;
                    parents.extend(new.iter().map(|&p| p as usize));
                    data.estimated_bytes =
                        data.estimated_bytes - old_bytes + parents.capacity() * size_of::<usize>();
                    data.nodes[u].parents = parents;
                }
                meter.free_vec(recompute);
                self.cached_bytes = data.estimated_bytes;
                self.cached = Some(Arc::clone(&arc));
                self.bytes = self.compute_bytes();
                meter.reach(self.bytes)?;
                return Ok(Some((Taxonomy::from_arc(arc), self.cached_bytes)));
            }
            meter.free_vec(recompute);
            self.bytes = self.compute_bytes();
            let live = self
                .bytes
                .checked_add(page_bytes)
                .ok_or(Halt::Memory(usize::MAX))?;
            if live > meter.live.get() {
                meter.grow(live - meter.live.get())?;
            } else {
                meter.free(meter.live.get() - live);
            }
            return self.materialize(k, threads, stop, &meter, lookup).map(Some);
        }

        if let Some(arc) = reusable {
            let bytes = arc.estimated_bytes();
            drop(arc);
            meter.free(bytes);
        } else {
            drop(lookup);
            meter.free(page_bytes);
        }
        // General Remap Path: nodes were merged, split, added, removed, reordered, or
        // moved to/from BOTTOM_NODE.
        let mut old_children_of_affected: Vec<u32> = Vec::new();
        for &old_n in &affected_sorted {
            for &c in &self.node_children[old_n as usize] {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                if c >= 2 && !affected_old_nodes.contains(&c) {
                    meter.push(&mut old_children_of_affected, c)?;
                }
            }
        }
        old_children_of_affected.sort_unstable();
        old_children_of_affected.dedup();

        // Detach all affected old nodes and their surviving children from their old parents.
        for &old_n in affected_sorted.iter().chain(&old_children_of_affected) {
            let old_ps = std::mem::take(&mut self.node_parents[old_n as usize]);
            for &p in &old_ps {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let ch = &mut self.node_children[p as usize];
                if let Ok(pos) = ch.binary_search(&old_n) {
                    ch.remove(pos);
                }
            }
            meter.free_vec(old_ps);
        }
        meter.free_vec(affected_sorted);

        // Rebuild BOTTOM_NODE members in IRI order.
        let mut new_bottom_members: Vec<Ex> = Vec::new();
        for &e in &self.node_members[BOTTOM_NODE] {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            if !removed_set.contains(&e) && !eq_set.contains(&e) {
                meter.push(&mut new_bottom_members, e)?;
            }
        }
        for &e in &eq_set {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            if is_now_bottom(e, &new_bottom, &self.node_of_ex) {
                meter.push(&mut new_bottom_members, e)?;
            }
        }
        new_bottom_members.sort_unstable_by(|&a, &b| iri_of(k, a).cmp(iri_of(k, b)));
        new_bottom_members.dedup();
        meter.free_set(eq_set);
        meter.free_map(new_bottom);

        // Merge surviving ordinary nodes with `new_groups` in strict IRI order of `members[0]`.
        let old_num = self.node_members.len();
        let new_num = old_num
            .saturating_sub(affected_old_nodes.len())
            .saturating_add(new_groups.len());
        let mut old_to_new: Vec<u32> = meter.alloc_filled(old_num, NONE)?;
        old_to_new[TOP_NODE] = TOP_NODE as u32;
        old_to_new[BOTTOM_NODE] = BOTTOM_NODE as u32;

        let mut new_members: Vec<Vec<Ex>> = meter.alloc_vec(new_num)?;
        let mut new_parents: Vec<Vec<u32>> = meter.alloc_vec(new_num)?;
        let mut new_children: Vec<Vec<u32>> = meter.alloc_vec(new_num)?;
        // Node 0: TOP_NODE
        new_members.push(std::mem::take(&mut self.node_members[TOP_NODE]));
        new_parents.push(Vec::new());
        new_children.push(std::mem::take(&mut self.node_children[TOP_NODE]));
        // Node 1: BOTTOM_NODE
        let old_bottom = std::mem::take(&mut self.node_members[BOTTOM_NODE]);
        meter.free_vec(old_bottom);
        new_members.push(new_bottom_members);
        new_parents.push(Vec::new());
        new_children.push(Vec::new());

        let mut new_node_ids_from_groups: Vec<u32> = meter.alloc_vec(new_groups.len())?;
        let mut gi = 0usize;
        let mut oi = 2usize;
        while oi < old_num || gi < new_groups.len() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            if oi < old_num && affected_old_nodes.contains(&(oi as u32)) {
                meter.free_vec(std::mem::take(&mut self.node_members[oi]));
                meter.free_vec(std::mem::take(&mut self.node_parents[oi]));
                meter.free_vec(std::mem::take(&mut self.node_children[oi]));
                oi += 1;
                continue;
            }
            let take_old = match (oi < old_num, gi < new_groups.len()) {
                (true, true) => iri_of(k, self.node_members[oi][0]) < iri_of(k, new_groups[gi][0]),
                (true, false) => true,
                (false, true) => false,
                (false, false) => break,
            };
            let nid = new_members.len() as u32;
            if take_old {
                old_to_new[oi] = nid;
                new_members.push(std::mem::take(&mut self.node_members[oi]));
                new_parents.push(std::mem::take(&mut self.node_parents[oi]));
                new_children.push(std::mem::take(&mut self.node_children[oi]));
                oi += 1;
            } else {
                new_node_ids_from_groups.push(nid);
                new_members.push(std::mem::take(&mut new_groups[gi]));
                new_parents.push(Vec::new());
                new_children.push(Vec::new());
                gi += 1;
            }
        }
        // Release outer vectors of old tables and `new_groups` (inner Vecs were moved or freed).
        meter.free_vec(new_groups);
        meter.free_set(affected_old_nodes);
        let old_members_outer = std::mem::replace(&mut self.node_members, new_members);
        let old_parents_outer = std::mem::replace(&mut self.node_parents, new_parents);
        let old_children_outer = std::mem::replace(&mut self.node_children, new_children);
        meter.free_vec(old_members_outer);
        meter.free_vec(old_parents_outer);
        meter.free_vec(old_children_outer);

        // Remap surviving parent/child indices through `old_to_new` (strictly monotone),
        // polling cancellation inside both inner edge rows.
        for nid in 0..self.node_members.len() {
            let ps = &mut self.node_parents[nid];
            let mut w = 0usize;
            for r in 0..ps.len() {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let mapped = old_to_new[ps[r] as usize];
                if mapped != NONE {
                    ps[w] = mapped;
                    w += 1;
                }
            }
            ps.truncate(w);
            let cs = &mut self.node_children[nid];
            let mut w = 0usize;
            for r in 0..cs.len() {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let mapped = old_to_new[cs[r] as usize];
                if mapped != NONE {
                    cs[w] = mapped;
                    w += 1;
                }
            }
            cs.truncate(w);
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
        }

        // Update `node_of_ex`
        for &r in &removed_classes {
            self.node_of_ex[r as usize] = NONE;
        }
        for (nid, members) in self.node_members.iter().enumerate() {
            let nid32 = nid as u32;
            for &ex in members {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                self.node_of_ex[ex as usize] = nid32;
            }
        }

        // Update `classes` when classes were added or removed.
        if !removed_classes.is_empty() || !added_classes.is_empty() {
            if !removed_classes.is_empty() {
                self.classes.retain(|&(_, ex)| !removed_set.contains(&ex));
            }
            if !added_classes.is_empty() {
                added_classes.sort_unstable_by(|&(a, _), &(b, _)| {
                    k.interner.classes[a as usize]
                        .as_str()
                        .cmp(k.interner.classes[b as usize].as_str())
                });
                let mut merged: Vec<(u32, Ex)> =
                    meter.alloc_vec(self.classes.len().saturating_add(added_classes.len()))?;
                let (mut i, mut j) = (0usize, 0usize);
                while i < self.classes.len() && j < added_classes.len() {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    let a_iri = k.interner.classes[self.classes[i].0 as usize].as_str();
                    let b_iri = k.interner.classes[added_classes[j].0 as usize].as_str();
                    if a_iri < b_iri {
                        merged.push(self.classes[i]);
                        i += 1;
                    } else {
                        merged.push(added_classes[j]);
                        j += 1;
                    }
                }
                merged.extend_from_slice(&self.classes[i..]);
                merged.extend_from_slice(&added_classes[j..]);
                let old_classes = std::mem::replace(&mut self.classes, merged);
                meter.free_vec(old_classes);
            }
        }
        meter.free_vec(added_classes);
        meter.free_vec(removed_classes);
        meter.free_set(removed_set);

        // Recompute direct parents strictly for new nodes and surviving old children of
        // affected old nodes.
        let mut recompute = new_node_ids_from_groups;
        for &old_c in &old_children_of_affected {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let mapped = old_to_new[old_c as usize];
            if mapped != NONE {
                meter.push(&mut recompute, mapped)?;
            }
        }
        meter.free_vec(old_children_of_affected);
        meter.free_vec(old_to_new);
        recompute.sort_unstable();
        recompute.dedup();
        for &u in &recompute {
            let rep = self.node_members[u as usize][0];
            let new_ps = direct_parents_incremental(
                u,
                rep,
                k,
                &self.node_of_ex,
                &self.node_members,
                stop,
                &meter,
            )?;
            for &p in &new_ps {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                let ch = &mut self.node_children[p as usize];
                if let Err(pos) = ch.binary_search(&u) {
                    meter.insert_at(ch, pos, u)?;
                }
            }
            self.node_parents[u as usize] = new_ps;
        }
        meter.free_vec(recompute);

        self.bytes = self.compute_bytes();
        // Reconcile meter to exact physical retained footprint before materialization.
        if self.bytes > meter.live.get() {
            meter.grow(self.bytes - meter.live.get())?;
        } else {
            meter.free(meter.live.get() - self.bytes);
        }
        self.materialize(k, threads, stop, &meter, None).map(Some)
    }

    /// Materializes an owned [`Taxonomy`] from this retained integer representation,
    /// admitting the output bytes, index vector, and multi-chunk `joined` overlap against
    /// `meter` (which already holds `self.bytes()`) before allocating `Node`s.
    /// Drops from `dirty`, which is sorted, the classes that have now the superclasses
    /// that this taxonomy gives them, and answers `false` as soon as more than `most`
    /// have others (roadmap item 1365).
    ///
    /// Every row of `k` must be closed, so that it holds the row of each of its members
    /// ([`Saturation::top_row_closed`]). A class that this leaves out then keeps its
    /// equivalent classes and direct superclasses unless one of them is itself a class
    /// whose row changed: a class between it and a changed superclass kept that
    /// superclass and its place below it. The patch recomputes the members of the nodes
    /// of the changed classes and the direct parents of their former children, which are
    /// the classes left out that a change can still reach.
    ///
    /// Each worker marks the nodes above a class with the class's number, so the scan
    /// allocates two entries for each node and worker, and a budget that refuses them
    /// leaves `dirty` as it is.
    fn retain_changed(
        &self,
        k: &Saturation,
        dirty: &mut Vec<Ex>,
        most: usize,
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
        meter: &PatchMeter<'_>,
    ) -> Result<bool, Halt> {
        if dirty.is_empty() {
            return Ok(true);
        }
        let nodes = self.node_members.len();
        let workers = threads.clamp(1, dirty.len().div_ceil(super::super::MIN_CLASSES).max(1));
        let scratch = nodes
            .saturating_mul(2 * std::mem::size_of::<u32>())
            .saturating_add(std::mem::size_of::<Vec<Ex>>())
            .saturating_mul(workers)
            .saturating_add(dirty.len().saturating_mul(std::mem::size_of::<Ex>()));
        match meter.grow(scratch) {
            Ok(()) => {}
            Err(Halt::Memory(_)) => return Ok(true),
            Err(halt) => return Err(halt),
        }
        let stopped = AtomicBool::new(false);
        let changed = AtomicUsize::new(0);
        let parts = super::super::par_map(dirty, threads, super::super::MIN_CLASSES, |_, chunk| {
            let mut out: Vec<Ex> = Vec::with_capacity(chunk.len());
            let mut above: Vec<u32> = vec![0; nodes];
            let mut stack: Vec<u32> = Vec::with_capacity(nodes);
            let mut steps = 0usize;
            let mut tick = || {
                if steps.is_multiple_of(POLL_EVERY) && (stopped.load(Ordering::Relaxed) || stop()) {
                    stopped.store(true, Ordering::Relaxed);
                    return Err(Halt::Stopped);
                }
                steps += 1;
                Ok(())
            };
            for (i, &e) in chunk.iter().enumerate() {
                if changed.load(Ordering::Relaxed) > most {
                    break;
                }
                let mark = i as u32 + 1;
                match self.keeps_row(k, e, mark, &mut above, &mut stack, &mut tick) {
                    Ok(true) => {}
                    Ok(false) => {
                        changed.fetch_add(1, Ordering::Relaxed);
                        out.push(e);
                    }
                    Err(_) => break,
                }
            }
            out
        });
        if stopped.load(Ordering::Relaxed) {
            return Err(Halt::Stopped);
        }
        let few = changed.load(Ordering::Relaxed) <= most;
        #[cfg(test)]
        super::super::retained_norm::TAXONOMY_ROWS_KEPT
            .with(|c| c.set(c.get() + dirty.len() - changed.load(Ordering::Relaxed)));
        dirty.clear();
        for part in parts {
            // the chunks are in order, and hold no more classes than `dirty` did
            dirty.extend(part);
        }
        meter.free(scratch);
        Ok(few)
    }

    /// Whether the superclasses of `e`, with itself, are those that this taxonomy gives
    /// it, and `e` is unsatisfiable when it was. `above` holds a number below `mark` for
    /// each node, and `stack` has room for every node.
    fn keeps_row(
        &self,
        k: &Saturation,
        e: Ex,
        mark: u32,
        above: &mut [u32],
        stack: &mut Vec<u32>,
        tick: &mut impl FnMut() -> Result<(), Halt>,
    ) -> Result<bool, Halt> {
        tick()?;
        let node = self.node_of_ex.get(e as usize).copied().unwrap_or(NONE);
        if node == NONE {
            return Ok(false);
        }
        if node == BOTTOM_NODE as u32 {
            return Ok(k.is_bottom(e));
        }
        let mut held = 0usize;
        stack.clear();
        // the classes equivalent to `owl:Thing` are in every row
        for n in [TOP_NODE as u32, node] {
            if above[n as usize] != mark {
                above[n as usize] = mark;
                stack.push(n);
            }
        }
        while let Some(n) = stack.pop() {
            tick()?;
            held += self.node_members[n as usize].len();
            for &p in &self.node_parents[n as usize] {
                tick()?;
                if above[p as usize] != mark {
                    above[p as usize] = mark;
                    stack.push(p);
                }
            }
        }
        let mut found = 0usize;
        let mut others = false;
        let bottom = k.visit_all_named_subsumers(e, tick, |x| {
            if k.is_visible_class(x) {
                let n = self.node_of_ex.get(x as usize).copied().unwrap_or(NONE);
                if n != NONE && above[n as usize] == mark {
                    found += 1;
                } else {
                    others = true;
                }
            }
            Ok(())
        })?;
        Ok(bottom == Some(false) && !others && found == held)
    }

    fn materialize(
        &mut self,
        k: &Saturation,
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
        meter: &PatchMeter<'_>,
        lookup: Option<super::LookupPage>,
    ) -> Result<(Taxonomy, usize), Halt> {
        let num_nodes = self.node_members.len();
        let mut iris = crate::vocab::OWL_THING.len() + crate::vocab::OWL_NOTHING.len();
        let mut links = 0usize;
        for (i, &(cid, _)) in self.classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            iris = iris
                .checked_add(k.interner.classes[cid as usize].as_str().len())
                .ok_or(Halt::Memory(usize::MAX))?;
        }
        for (i, row) in self.node_parents.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            links = links
                .checked_add(row.len())
                .ok_or(Halt::Memory(usize::MAX))?;
        }
        let at = if let Some(page) = lookup {
            page
        } else {
            // A changed partition or a shed snapshot needs fresh slot numbers.
            meter.grow(super::LOOKUP_HEADER)?;
            let mut page = meter.alloc_vec(self.classes.len())?;
            let mut slots = meter.alloc_filled(num_nodes, 0u32)?;
            slots[TOP_NODE] = 1;
            slots[BOTTOM_NODE] = 1;
            for (i, &(_, ex)) in self.classes.iter().enumerate() {
                if i.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                let nid = self.node_of_ex[ex as usize];
                let slot = &mut slots[nid as usize];
                page.push((nid, *slot));
                *slot = slot.checked_add(1).ok_or(Halt::Memory(usize::MAX))?;
            }
            meter.free_vec(slots);
            Arc::new(page)
        };
        let page_bytes = at
            .capacity()
            .checked_mul(size_of::<(u32, u32)>())
            .and_then(|n| n.checked_add(super::LOOKUP_HEADER))
            .ok_or(Halt::Memory(usize::MAX))?;
        let tax_bytes = std::mem::size_of::<Taxonomy>()
            .saturating_add(TAXONOMY_ARC_OVERHEAD)
            .saturating_add(num_nodes.saturating_mul(std::mem::size_of::<Node>()))
            .saturating_add(
                self.classes
                    .len()
                    .saturating_add(2)
                    .saturating_mul(std::mem::size_of::<Class>()),
            )
            .saturating_add(iris)
            .saturating_add(page_bytes - super::LOOKUP_HEADER)
            .saturating_add(
                links
                    .saturating_mul(2)
                    .saturating_mul(std::mem::size_of::<usize>()),
            );
        // When `par_map` runs with multiple chunks, `joined(parts)` holds the worker
        // `Vec<Node>`s alongside the destination `Vec<Node>` while moving nodes across.
        // When `par_map` runs with a single chunk, `joined` moves the sole worker `Vec<Node>`
        // out directly without allocating a second node buffer.
        let chunk_count = threads.clamp(1, num_nodes.div_ceil(super::super::MIN_CLASSES).max(1));
        let ids_bytes = num_nodes
            .saturating_mul(std::mem::size_of::<usize>())
            .saturating_add(chunk_count.saturating_mul(std::mem::size_of::<Vec<Node>>()));
        let joined_overlap = if chunk_count > 1 {
            num_nodes.saturating_mul(std::mem::size_of::<Node>())
        } else {
            0
        };
        // The page was admitted before allocation or transferred from the old snapshot.
        let peak_extra = tax_bytes
            .checked_sub(page_bytes)
            .and_then(|n| n.checked_add(ids_bytes))
            .and_then(|n| n.checked_add(joined_overlap))
            .ok_or(Halt::Memory(usize::MAX))?;
        meter.grow(peak_extra)?;

        let stopped = AtomicBool::new(false);
        let ids: Vec<usize> = (0..num_nodes).collect();
        let parts = super::super::par_map(&ids, threads, super::super::MIN_CLASSES, |_, chunk| {
            let mut out = Vec::with_capacity(chunk.len());
            let mut local_steps = 0usize;
            for &nid in chunk {
                if local_steps.is_multiple_of(POLL_EVERY)
                    && (stopped.load(Ordering::Relaxed) || stop())
                {
                    stopped.store(true, Ordering::Relaxed);
                    return Vec::new();
                }
                local_steps += 1;
                let members = &self.node_members[nid];
                let extra = usize::from(nid == TOP_NODE || nid == BOTTOM_NODE);
                let mut cls = Vec::with_capacity(members.len() + extra);
                if nid == TOP_NODE {
                    cls.push(Class::thing());
                } else if nid == BOTTOM_NODE {
                    cls.push(Class::nothing());
                }
                for &ex in members {
                    if local_steps.is_multiple_of(POLL_EVERY)
                        && (stopped.load(Ordering::Relaxed) || stop())
                    {
                        stopped.store(true, Ordering::Relaxed);
                        return Vec::new();
                    }
                    local_steps += 1;
                    cls.push(class_of(k, ex).clone());
                }
                let mut parents = Vec::with_capacity(self.node_parents[nid].len());
                for &p in &self.node_parents[nid] {
                    if local_steps.is_multiple_of(POLL_EVERY)
                        && (stopped.load(Ordering::Relaxed) || stop())
                    {
                        stopped.store(true, Ordering::Relaxed);
                        return Vec::new();
                    }
                    local_steps += 1;
                    parents.push(p as usize);
                }
                let mut children = Vec::with_capacity(self.node_children[nid].len());
                for &c in &self.node_children[nid] {
                    if local_steps.is_multiple_of(POLL_EVERY)
                        && (stopped.load(Ordering::Relaxed) || stop())
                    {
                        stopped.store(true, Ordering::Relaxed);
                        return Vec::new();
                    }
                    local_steps += 1;
                    children.push(c as usize);
                }
                out.push(Node {
                    classes: cls,
                    parents,
                    children,
                });
            }
            out
        });
        drop(ids);
        if stopped.load(Ordering::Relaxed) {
            meter.free(peak_extra);
            return Err(Halt::Stopped);
        }
        debug_assert!(parts.len() <= 1 || joined_overlap > 0);
        let nodes = joined(parts);
        meter.free(ids_bytes.saturating_add(joined_overlap));
        let inner = Arc::new(TaxonomyData::with_lookup(nodes, at, tax_bytes));
        self.cached = Some(Arc::clone(&inner));
        self.cached_bytes = tax_bytes;
        self.bytes = self.bytes.saturating_add(tax_bytes);
        Ok((Taxonomy::from_arc(inner), tax_bytes))
    }
}

#[allow(clippy::too_many_arguments)]
fn mark_old_node(
    n: u32,
    affected: &mut FxHashSet<u32>,
    eq: &mut FxHashSet<Ex>,
    members: &[Vec<Ex>],
    removed: &FxHashSet<Ex>,
    steps: &mut usize,
    stop: &(dyn Fn() -> bool + Sync),
    meter: &PatchMeter<'_>,
) -> Result<(), Halt> {
    if n != NONE && n >= 2 && meter.set_insert(affected, n)? {
        for &m in &members[n as usize] {
            if (*steps).is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            *steps += 1;
            if !removed.contains(&m) {
                meter.set_insert(eq, m)?;
            }
        }
    }
    Ok(())
}

/// Reads and caches the visible named subsumers of `e` using the polled visitor so wide
/// subsumer rows poll cancellation every [`POLL_EVERY`] entries and admit vector growth
/// against `meter` before allocating.
fn read_visible_subs<'a>(
    k: &Saturation,
    e: Ex,
    cache: &'a mut FxHashMap<Ex, (bool, Vec<Ex>)>,
    inner_bytes: &mut usize,
    steps: &mut usize,
    stop: &(dyn Fn() -> bool + Sync),
    meter: &PatchMeter<'_>,
) -> Result<&'a (bool, Vec<Ex>), Halt> {
    if !cache.contains_key(&e) {
        let mut vis: Vec<Ex> = Vec::new();
        let bottom = match k.visit_all_named_subsumers(
            e,
            || {
                if (*steps).is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                *steps += 1;
                Ok(())
            },
            |x| {
                if k.is_visible_class(x) {
                    meter.push(&mut vis, x)?;
                }
                Ok(())
            },
        )? {
            Some(b) => b,
            None => {
                if k.is_visible_class(e) {
                    meter.push(&mut vis, e)?;
                }
                false
            }
        };
        *inner_bytes =
            inner_bytes.saturating_add(vis.capacity().saturating_mul(std::mem::size_of::<Ex>()));
        meter.map_insert(cache, e, (bottom, vis))?;
    }
    Ok(&cache[&e])
}

fn iri_of(k: &Saturation, ex: Ex) -> &str {
    match k.interner.nodes[ex as usize] {
        Ix::Class(id) => k.interner.classes[id as usize].as_str(),
        _ => unreachable!("retained taxonomy stores only named class expressions"),
    }
}

fn class_of(k: &Saturation, ex: Ex) -> &Class {
    match k.interner.nodes[ex as usize] {
        Ix::Class(id) => &k.interner.classes[id as usize],
        _ => unreachable!("retained taxonomy stores only named class expressions"),
    }
}

/// Computes the sorted direct parent node indices of ordinary node `u` (whose
/// lexicographically first class is `rep`) directly from saturated contexts in `k`,
/// matching [`super::direct_parents`] identically while polling cancellation and admitting
/// scratch allocations through `meter`.
fn direct_parents_incremental(
    u: u32,
    rep: Ex,
    k: &Saturation,
    node_of_ex: &[u32],
    node_members: &[Vec<Ex>],
    stop: &(dyn Fn() -> bool + Sync),
    meter: &PatchMeter<'_>,
) -> Result<Vec<u32>, Halt> {
    let mut cands: Vec<u32> = Vec::new();
    let mut steps = 0usize;
    k.visit_all_named_subsumers(
        rep,
        || {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            Ok(())
        },
        |x| {
            let g = node_of_ex.get(x as usize).copied().unwrap_or(NONE);
            if g != NONE && g >= 2 && g != u {
                meter.push(&mut cands, g)?;
            }
            Ok(())
        },
    )?;
    cands.sort_unstable();
    cands.dedup();
    cands.sort_by_key(|&g| std::cmp::Reverse(k.raw_subsumer_len(node_members[g as usize][0])));
    let mut direct: Vec<u32> = Vec::new();
    for &g in &cands {
        if steps.is_multiple_of(POLL_EVERY) && stop() {
            meter.free_vec(cands);
            meter.free_vec(direct);
            return Err(Halt::Stopped);
        }
        steps += 1;
        let g_rep = node_members[g as usize][0];
        if direct
            .iter()
            .any(|&d| k.raw_has_subsumer(node_members[d as usize][0], g_rep))
        {
            continue;
        }
        direct.retain(|&d| !k.raw_has_subsumer(g_rep, node_members[d as usize][0]));
        meter.push(&mut direct, g)?;
        if direct.len() > GREEDY_MAX {
            break;
        }
    }
    if direct.len() > GREEDY_MAX {
        meter.free_vec(direct);
        let mut covered: FxHashSet<u32> = FxHashSet::default();
        for &d in &cands {
            let d_rep = node_members[d as usize][0];
            let res = k.visit_satisfiable_named_subsumers(
                d_rep,
                || {
                    if steps.is_multiple_of(POLL_EVERY) && stop() {
                        return Err(Halt::Stopped);
                    }
                    steps += 1;
                    Ok(())
                },
                |b| {
                    let kb = node_of_ex.get(b as usize).copied().unwrap_or(NONE);
                    if kb != NONE && kb >= 2 && kb != d {
                        meter.set_insert(&mut covered, kb)?;
                    }
                    Ok(())
                },
            );
            if let Err(err) = res {
                meter.free_set(covered);
                meter.free_vec(cands);
                return Err(err);
            }
        }
        let mut out: Vec<u32> = Vec::new();
        for &g in &cands {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                meter.free_set(covered);
                meter.free_vec(cands);
                meter.free_vec(out);
                return Err(Halt::Stopped);
            }
            steps += 1;
            if !covered.contains(&g) {
                meter.push(&mut out, g)?;
            }
        }
        meter.free_set(covered);
        meter.free_vec(cands);
        direct = out;
    } else {
        meter.free_vec(cands);
    }
    if direct.is_empty() {
        meter.push(&mut direct, TOP_NODE as u32)?;
        Ok(direct)
    } else {
        direct.sort_unstable();
        Ok(direct)
    }
}
