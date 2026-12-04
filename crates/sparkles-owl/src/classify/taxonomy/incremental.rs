//! Incremental ELK-style taxonomy patching for [`super::Taxonomy`].
//!
//! On incremental edits where only a small set `D` of saturated contexts changed,
//! [`RetainedTaxonomy`] avoids re-reading all classes' subsumers and re-running full
//! transitive reduction over the entire class hierarchy. It retains compact integer
//! tables (no duplicated class IRI strings) and recomputes equivalence classes and
//! direct parents strictly for the closed equivalence-affected set `E` and its former
//! direct children. Whenever global structure changes (inconsistency, `owl:Thing`
//! subsumers changing, or affected classes exceeding threshold), it falls back cleanly
//! to full [`super::build`].

use super::super::Saturation;
use super::super::index::{Ex, Node as Ix, TOP};
use super::{BOTTOM_NODE, GREEDY_MAX, Halt, NONE, Node, POLL_EVERY, TOP_NODE, Taxonomy, joined};
use crate::model::Class;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// Floor on the number of affected classes permitted in incremental patching before
/// falling back to a full taxonomy build.
const PATCH_FLOOR: usize = 4096;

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
    /// Sorted IRI lookup table `(node_idx, slot_in_node)` matching `Taxonomy::at`.
    at: Vec<(u32, u32)>,
    /// Sorted named subsumers of `owl:Thing` (excluding `TOP`), both visible and hidden,
    /// used to verify `TOP` stability in O(|top_subs|).
    top_subs: Vec<Ex>,
    /// Estimated retained heap bytes.
    bytes: usize,
}

impl RetainedTaxonomy {
    /// Estimated heap bytes retained by this incremental taxonomy cache.
    pub(in crate::classify) fn bytes(&self) -> usize {
        self.bytes
    }

    fn compute_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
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
                self.at
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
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
    /// Returns `None` if admitting the retained bytes against `budget` is refused,
    /// without failing the enclosing build.
    pub(super) fn capture(
        k: &Saturation,
        classes_in: &[(&Class, Ex)],
        nodes: &[Node],
        at: &[(u32, u32)],
        top_subs: Vec<Ex>,
        live_bytes: usize,
        budget: &dyn Fn(usize) -> bool,
    ) -> Option<Self> {
        let n = classes_in.len();
        let num_nodes = nodes.len();
        let links: usize = nodes.iter().map(|nd| nd.parents.len()).sum();
        let est = std::mem::size_of::<Self>()
            .saturating_add(n.saturating_mul(std::mem::size_of::<(u32, Ex)>()))
            .saturating_add(k.interner.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(
                num_nodes.saturating_mul(
                    std::mem::size_of::<Vec<Ex>>()
                        .saturating_add(std::mem::size_of::<Vec<u32>>().saturating_mul(2)),
                ),
            )
            .saturating_add(n.saturating_mul(std::mem::size_of::<Ex>()))
            .saturating_add(links.saturating_mul(std::mem::size_of::<u32>().saturating_mul(2)))
            .saturating_add(at.len().saturating_mul(std::mem::size_of::<(u32, u32)>()))
            .saturating_add(
                top_subs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Ex>()),
            );
        if !budget(live_bytes.saturating_add(est)) {
            return None;
        }
        let mut classes = Vec::with_capacity(n);
        let mut node_of_ex = vec![NONE; k.interner.len()];
        let mut node_members: Vec<Vec<Ex>> = vec![Vec::new(); num_nodes];
        for (i, &(_, ex)) in classes_in.iter().enumerate() {
            let class_id = match k.interner.nodes[ex as usize] {
                Ix::Class(id) => id,
                _ => return None,
            };
            classes.push((class_id, ex));
            let nid = at[i].0;
            node_of_ex[ex as usize] = nid;
            node_members[nid as usize].push(ex);
        }
        let mut node_parents = Vec::with_capacity(num_nodes);
        let mut node_children = Vec::with_capacity(num_nodes);
        for nd in nodes {
            node_parents.push(nd.parents.iter().map(|&p| p as u32).collect());
            node_children.push(nd.children.iter().map(|&c| c as u32).collect());
        }
        let mut ret = Self {
            classes,
            node_of_ex,
            node_members,
            node_parents,
            node_children,
            at: at.to_vec(),
            top_subs,
            bytes: 0,
        };
        ret.bytes = ret.compute_bytes();
        Some(ret)
    }

    /// Incrementally updates this [`RetainedTaxonomy`] using the set `dirty_ex` of
    /// saturated contexts that were cleared or modified since the last classification,
    /// then materializes the exact [`Taxonomy`] matching a fresh [`super::build`].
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
                    cur_top_subs.push(x);
                }
                Ok(())
            },
        )?;
        cur_top_subs.sort_unstable();
        cur_top_subs.dedup();
        if cur_top_subs != self.top_subs {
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
                added_classes.push((cid as u32, ex));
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
                removed_classes.push(ex);
            }
        }

        if top_non_empty && !added_classes.is_empty() {
            return Ok(None);
        }

        // Collect all visible met dirty classes + newly added classes.
        let mut dirty_named: Vec<Ex> = Vec::new();
        for &e in dirty_ex {
            if k.is_visible_class(e) {
                dirty_named.push(e);
            }
        }
        for &(_, ex) in &added_classes {
            dirty_named.push(ex);
        }
        dirty_named.sort_unstable();
        dirty_named.dedup();

        let threshold = (self.classes.len() / 8).max(PATCH_FLOOR);
        if dirty_named.len().saturating_add(removed_classes.len()) > threshold {
            return Ok(None);
        }

        // Zero-change fast path: materialize directly from retained tables.
        if dirty_named.is_empty() && added_classes.is_empty() && removed_classes.is_empty() {
            return self.materialize(k, threads, stop, budget).map(Some);
        }
        if self.node_of_ex.len() < exprs {
            self.node_of_ex.resize(exprs, NONE);
        }

        // Step 1: Read subsumers for dirty classes and propagate bottom membership.
        let mut dirty_set: FxHashSet<Ex> = dirty_named.iter().copied().collect();
        let removed_set: FxHashSet<Ex> = removed_classes.iter().copied().collect();
        let mut sub_cache: FxHashMap<Ex, (bool, Vec<Ex>)> = FxHashMap::default();
        let mut new_bottom: FxHashMap<Ex, bool> = FxHashMap::default();
        let mut steps = 0usize;

        let mut bottom_queue: Vec<Ex> = Vec::new();
        let mut any_left_bottom = false;
        for &e in &dirty_named {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let (raw_b, vis) = read_visible_subs(k, e, &mut sub_cache);
            let mut is_b = *raw_b;
            if !is_b {
                for &x in vis {
                    if x != e && k.raw_has_subsumer(x, e) && k.is_bottom(x) {
                        is_b = true;
                        break;
                    }
                }
            }
            new_bottom.insert(e, is_b);
            if is_b {
                bottom_queue.push(e);
            } else if self.node_of_ex[e as usize] == BOTTOM_NODE as u32 {
                any_left_bottom = true;
            }
        }
        // Propagate bottom across mutual subsumption from newly bottom classes.
        while let Some(u) = bottom_queue.pop() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let vis = read_visible_subs(k, u, &mut sub_cache).1.clone();
            for x in vis {
                if x == u || !k.raw_has_subsumer(x, u) {
                    continue;
                }
                let already = new_bottom
                    .get(&x)
                    .copied()
                    .unwrap_or_else(|| self.node_of_ex[x as usize] == BOTTOM_NODE as u32);
                if !already {
                    new_bottom.insert(x, true);
                    dirty_set.insert(x);
                    bottom_queue.push(x);
                }
            }
        }
        // If any class left BOTTOM_NODE, verify no remaining BOTTOM_NODE member was
        // only bottom via equivalence to it.
        if any_left_bottom {
            if self.node_members[BOTTOM_NODE].len() > PATCH_FLOOR {
                return Ok(None);
            }
            let bottom_members = self.node_members[BOTTOM_NODE].clone();
            for u in bottom_members {
                if steps.is_multiple_of(POLL_EVERY) && stop() {
                    return Err(Halt::Stopped);
                }
                steps += 1;
                if removed_set.contains(&u) || dirty_set.contains(&u) {
                    continue;
                }
                if !k.is_bottom(u) {
                    let (_, vis) = read_visible_subs(k, u, &mut sub_cache);
                    let still_b = vis
                        .iter()
                        .any(|&x| x != u && k.raw_has_subsumer(x, u) && k.is_bottom(x));
                    if !still_b {
                        dirty_set.insert(u);
                        new_bottom.insert(u, false);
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
        let mark_old_node = |n: u32,
                             affected: &mut FxHashSet<u32>,
                             eq: &mut FxHashSet<Ex>,
                             members: &[Vec<Ex>],
                             removed: &FxHashSet<Ex>| {
            if n != NONE && n >= 2 && affected.insert(n) {
                for &m in &members[n as usize] {
                    if !removed.contains(&m) {
                        eq.insert(m);
                    }
                }
            }
        };

        for &r in &removed_classes {
            let old_n = self.node_of_ex[r as usize];
            mark_old_node(
                old_n,
                &mut affected_old_nodes,
                &mut eq_set,
                &self.node_members,
                &removed_set,
            );
        }
        let dirty_list: Vec<Ex> = dirty_set.iter().copied().collect();
        for d in dirty_list {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            eq_set.insert(d);
            let old_n = self.node_of_ex[d as usize];
            mark_old_node(
                old_n,
                &mut affected_old_nodes,
                &mut eq_set,
                &self.node_members,
                &removed_set,
            );
            if !is_now_bottom(d, &new_bottom, &self.node_of_ex) && old_n != TOP_NODE as u32 {
                let vis = read_visible_subs(k, d, &mut sub_cache).1.clone();
                for x in vis {
                    if x == d || is_now_bottom(x, &new_bottom, &self.node_of_ex) {
                        continue;
                    }
                    let old_nx = self.node_of_ex[x as usize];
                    if old_nx == TOP_NODE as u32 {
                        continue;
                    }
                    if k.raw_has_subsumer(x, d) {
                        eq_set.insert(x);
                        mark_old_node(
                            old_nx,
                            &mut affected_old_nodes,
                            &mut eq_set,
                            &self.node_members,
                            &removed_set,
                        );
                    }
                }
            }
        }
        if eq_set.len() > threshold {
            return Ok(None);
        }

        // Step 3: Partition live satisfiable non-top classes in `eq_set` into new
        // equivalence classes, each represented by its lexicographically smallest IRI.
        let mut group_map: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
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
            let vis = &read_visible_subs(k, e, &mut sub_cache).1;
            let mut rep = e;
            let mut rep_iri = iri_of(k, e);
            for &b in vis {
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
            group_map.entry(rep).or_default().push(e);
        }
        let mut new_groups: Vec<Vec<Ex>> = group_map.into_values().collect();
        for g in &mut new_groups {
            g.sort_unstable_by(|&a, &b| iri_of(k, a).cmp(iri_of(k, b)));
        }
        new_groups.sort_unstable_by(|a, b| iri_of(k, a[0]).cmp(iri_of(k, b[0])));

        // Step 4: Check whether the Zero-Shift Fast Path applies (no class added/removed,
        // no bottom membership change, exact same node partition in exact same order).
        let mut affected_sorted: Vec<u32> = affected_old_nodes.iter().copied().collect();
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
            // Fast path: no node IDs shift! Update parent/child links strictly for
            // `affected_sorted` and their direct children.
            let mut recompute: Vec<u32> = Vec::new();
            for &nid in &affected_sorted {
                recompute.push(nid);
                recompute.extend(self.node_children[nid as usize].iter().copied());
            }
            recompute.sort_unstable();
            recompute.dedup();
            for &u in &recompute {
                let old_ps = std::mem::take(&mut self.node_parents[u as usize]);
                for p in old_ps {
                    let ch = &mut self.node_children[p as usize];
                    if let Ok(pos) = ch.binary_search(&u) {
                        ch.remove(pos);
                    }
                }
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
                )?;
                for &p in &new_ps {
                    let ch = &mut self.node_children[p as usize];
                    if let Err(pos) = ch.binary_search(&u) {
                        ch.insert(pos, u);
                    }
                }
                self.node_parents[u as usize] = new_ps;
            }
            self.bytes = self.compute_bytes();
            return self.materialize(k, threads, stop, budget).map(Some);
        }

        // General Remap Path: nodes were merged, split, added, removed, reordered, or
        // moved to/from BOTTOM_NODE.
        let mut old_children_of_affected: Vec<u32> = Vec::new();
        for &old_n in &affected_sorted {
            for &c in &self.node_children[old_n as usize] {
                if c >= 2 && !affected_old_nodes.contains(&c) {
                    old_children_of_affected.push(c);
                }
            }
        }
        old_children_of_affected.sort_unstable();
        old_children_of_affected.dedup();

        // Detach all affected old nodes and their surviving children from their old parents.
        for &old_n in affected_sorted.iter().chain(&old_children_of_affected) {
            let old_ps = std::mem::take(&mut self.node_parents[old_n as usize]);
            for p in old_ps {
                let ch = &mut self.node_children[p as usize];
                if let Ok(pos) = ch.binary_search(&old_n) {
                    ch.remove(pos);
                }
            }
        }

        // Rebuild BOTTOM_NODE members in IRI order.
        let mut new_bottom_members: Vec<Ex> = self.node_members[BOTTOM_NODE]
            .iter()
            .copied()
            .filter(|&e| !removed_set.contains(&e) && !eq_set.contains(&e))
            .collect();
        for &e in &eq_set {
            if is_now_bottom(e, &new_bottom, &self.node_of_ex) {
                new_bottom_members.push(e);
            }
        }
        new_bottom_members.sort_unstable_by(|&a, &b| iri_of(k, a).cmp(iri_of(k, b)));
        new_bottom_members.dedup();

        // Merge surviving ordinary nodes with `new_groups` in strict IRI order of `members[0]`.
        let old_num = self.node_members.len();
        let new_num = old_num
            .saturating_sub(affected_old_nodes.len())
            .saturating_add(new_groups.len());
        let mut old_to_new: Vec<u32> = vec![NONE; old_num];
        old_to_new[TOP_NODE] = TOP_NODE as u32;
        old_to_new[BOTTOM_NODE] = BOTTOM_NODE as u32;

        let mut new_members: Vec<Vec<Ex>> = Vec::with_capacity(new_num);
        let mut new_parents: Vec<Vec<u32>> = Vec::with_capacity(new_num);
        let mut new_children: Vec<Vec<u32>> = Vec::with_capacity(new_num);
        // Node 0: TOP_NODE
        new_members.push(std::mem::take(&mut self.node_members[TOP_NODE]));
        new_parents.push(Vec::new());
        new_children.push(std::mem::take(&mut self.node_children[TOP_NODE]));
        // Node 1: BOTTOM_NODE
        new_members.push(new_bottom_members);
        new_parents.push(Vec::new());
        new_children.push(Vec::new());

        let mut new_node_ids_from_groups: Vec<u32> = Vec::with_capacity(new_groups.len());
        let mut gi = 0usize;
        let mut oi = 2usize;
        while oi < old_num || gi < new_groups.len() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            if oi < old_num && affected_old_nodes.contains(&(oi as u32)) {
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

        // Remap surviving parent/child indices through `old_to_new` (strictly monotone!).
        for nid in 0..new_members.len() {
            if steps.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            steps += 1;
            let ps = &mut new_parents[nid];
            let mut w = 0usize;
            for r in 0..ps.len() {
                let mapped = old_to_new[ps[r] as usize];
                if mapped != NONE {
                    ps[w] = mapped;
                    w += 1;
                }
            }
            ps.truncate(w);
            let cs = &mut new_children[nid];
            let mut w = 0usize;
            for r in 0..cs.len() {
                let mapped = old_to_new[cs[r] as usize];
                if mapped != NONE {
                    cs[w] = mapped;
                    w += 1;
                }
            }
            cs.truncate(w);
        }

        self.node_members = new_members;
        self.node_parents = new_parents;
        self.node_children = new_children;

        // Update `node_of_ex`
        for &r in &removed_classes {
            self.node_of_ex[r as usize] = NONE;
        }
        for (nid, members) in self.node_members.iter().enumerate() {
            if nid.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            let nid32 = nid as u32;
            for &ex in members {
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
                let mut merged = Vec::with_capacity(self.classes.len() + added_classes.len());
                let (mut i, mut j) = (0usize, 0usize);
                while i < self.classes.len() && j < added_classes.len() {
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
                self.classes = merged;
            }
        }

        // Rebuild `at` in a single O(N) integer pass.
        let mut slot_next = vec![0u32; self.node_members.len()];
        slot_next[TOP_NODE] = 1;
        slot_next[BOTTOM_NODE] = 1;
        self.at.clear();
        self.at.reserve(self.classes.len());
        for (i, &(_, ex)) in self.classes.iter().enumerate() {
            if i.is_multiple_of(POLL_EVERY) && stop() {
                return Err(Halt::Stopped);
            }
            let nid = self.node_of_ex[ex as usize];
            let slot = slot_next[nid as usize];
            slot_next[nid as usize] = slot + 1;
            self.at.push((nid, slot));
        }

        // Recompute direct parents strictly for new nodes and surviving old children of
        // affected old nodes.
        let mut recompute = new_node_ids_from_groups;
        for old_c in old_children_of_affected {
            let mapped = old_to_new[old_c as usize];
            if mapped != NONE {
                recompute.push(mapped);
            }
        }
        recompute.sort_unstable();
        recompute.dedup();
        for &u in &recompute {
            let rep = self.node_members[u as usize][0];
            let new_ps =
                direct_parents_incremental(u, rep, k, &self.node_of_ex, &self.node_members, stop)?;
            for &p in &new_ps {
                let ch = &mut self.node_children[p as usize];
                if let Err(pos) = ch.binary_search(&u) {
                    ch.insert(pos, u);
                }
            }
            self.node_parents[u as usize] = new_ps;
        }

        self.bytes = self.compute_bytes();
        self.materialize(k, threads, stop, budget).map(Some)
    }

    /// Materializes an owned [`Taxonomy`] from this retained integer representation,
    /// admitting its estimated bytes against `budget` before allocating `Node`s.
    fn materialize(
        &self,
        k: &Saturation,
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
        budget: &dyn Fn(usize) -> bool,
    ) -> Result<(Taxonomy, usize), Halt> {
        let num_nodes = self.node_members.len();
        let iris: usize = self
            .classes
            .iter()
            .map(|&(cid, _)| k.interner.classes[cid as usize].as_str().len())
            .sum();
        let links: usize = self.node_parents.iter().map(Vec::len).sum();
        let tax_bytes = std::mem::size_of::<Taxonomy>()
            .saturating_add(num_nodes.saturating_mul(std::mem::size_of::<Node>()))
            .saturating_add(
                self.classes
                    .len()
                    .saturating_add(2)
                    .saturating_mul(std::mem::size_of::<Class>()),
            )
            .saturating_add(iris)
            .saturating_add(
                self.at
                    .len()
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
            )
            .saturating_add(
                links
                    .saturating_mul(2)
                    .saturating_mul(std::mem::size_of::<usize>()),
            );
        if !budget(tax_bytes) {
            return Err(Halt::Memory(tax_bytes));
        }
        let stopped = AtomicBool::new(false);
        let ids: Vec<usize> = (0..num_nodes).collect();
        let parts = super::super::par_map(&ids, threads, super::super::MIN_CLASSES, |_, chunk| {
            let mut out = Vec::with_capacity(chunk.len());
            for (j, &nid) in chunk.iter().enumerate() {
                if j.is_multiple_of(POLL_EVERY) && (stopped.load(Ordering::Relaxed) || stop()) {
                    stopped.store(true, Ordering::Relaxed);
                    return Vec::new();
                }
                let members = &self.node_members[nid];
                let extra = usize::from(nid == TOP_NODE || nid == BOTTOM_NODE);
                let mut cls = Vec::with_capacity(members.len() + extra);
                if nid == TOP_NODE {
                    cls.push(Class::thing());
                } else if nid == BOTTOM_NODE {
                    cls.push(Class::nothing());
                }
                for &ex in members {
                    cls.push(class_of(k, ex).clone());
                }
                let parents = self.node_parents[nid].iter().map(|&p| p as usize).collect();
                let children = self.node_children[nid]
                    .iter()
                    .map(|&c| c as usize)
                    .collect();
                out.push(Node {
                    classes: cls,
                    parents,
                    children,
                });
            }
            out
        });
        if stopped.load(Ordering::Relaxed) {
            return Err(Halt::Stopped);
        }
        let nodes = joined(parts);
        let at = self.at.clone();
        Ok((
            Taxonomy {
                nodes,
                at,
                memory: None,
            },
            tax_bytes,
        ))
    }
}

fn read_visible_subs<'a>(
    k: &Saturation,
    e: Ex,
    cache: &'a mut FxHashMap<Ex, (bool, Vec<Ex>)>,
) -> &'a (bool, Vec<Ex>) {
    cache.entry(e).or_insert_with(|| {
        let (b, s) = k.named_subsumers(e).unwrap_or((false, vec![e]));
        let vis: Vec<Ex> = s.into_iter().filter(|&x| k.is_visible_class(x)).collect();
        (b, vis)
    })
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
/// matching [`super::direct_parents`] identically.
fn direct_parents_incremental(
    u: u32,
    rep: Ex,
    k: &Saturation,
    node_of_ex: &[u32],
    node_members: &[Vec<Ex>],
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u32>, Halt> {
    let (_, raw_subs) = k.named_subsumers(rep).unwrap_or((false, vec![rep]));
    let mut cands: Vec<u32> = Vec::new();
    for x in raw_subs {
        let g = node_of_ex.get(x as usize).copied().unwrap_or(NONE);
        if g != NONE && g >= 2 && g != u {
            cands.push(g);
        }
    }
    cands.sort_unstable();
    cands.dedup();
    cands.sort_by_key(|&g| std::cmp::Reverse(k.raw_subsumer_len(node_members[g as usize][0])));
    let mut direct: Vec<u32> = Vec::new();
    let mut steps = 0usize;
    for &g in &cands {
        if steps.is_multiple_of(POLL_EVERY) && stop() {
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
        direct.push(g);
        if direct.len() > GREEDY_MAX {
            break;
        }
    }
    if direct.len() > GREEDY_MAX {
        let mut covered: FxHashSet<u32> = FxHashSet::default();
        for &d in &cands {
            let d_rep = node_members[d as usize][0];
            k.visit_satisfiable_named_subsumers(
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
                        covered.insert(kb);
                    }
                    Ok(())
                },
            )?;
        }
        direct = cands.into_iter().filter(|g| !covered.contains(g)).collect();
    }
    if direct.is_empty() {
        Ok(vec![TOP_NODE as u32])
    } else {
        direct.sort_unstable();
        Ok(direct)
    }
}
