//! Reverse-wide competing-route detection and hop-tree ancestry index for
//! length-bounded reverse weighted shortest paths.

#[cfg(any(test, feature = "failpoints"))]
use super::test_hooks;
use super::{ByteCharge, HbMap, Parent, VIRT, insert_hb_map, map_bytes, push_heap, push_vec};
use crate::error::Result;
use crate::sparql::ctx::Ctx;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Outgoing hops collected from the first reverse expansion of each destination.
/// A node with only one hop already has it in the reverse tree. At a branch, retain
/// each distinct edge's destination, including repeated destinations for parallel edges.
#[derive(Default)]
pub(super) struct ReverseAlternatives {
    pub(super) branches: HbMap<u64, ReverseBranch>,
    pub(super) bytes: u64,
}

pub(super) struct ReverseBranch {
    hops: Vec<u64>,
    /// Filled on first use. A cached None means no competing route fits the query.
    pub(super) competing: std::cell::OnceCell<Option<u32>>,
}

impl ReverseAlternatives {
    pub(super) fn record<C: ByteCharge>(
        &mut self,
        y: u64,
        u: u64,
        first_hop: Option<u64>,
        charge: &mut C,
        base: u64,
    ) -> Result<()> {
        let Some(first_hop) = first_hop else {
            return Ok(());
        };
        let next_base = if let Some(branch) = self.branches.get_mut(&y) {
            push_vec(&mut branch.hops, u, charge, base)?
        } else {
            let mut hops = Vec::new();
            let next_base = push_vec(&mut hops, first_hop, charge, base)?;
            let next_base = push_vec(&mut hops, u, charge, next_base)?;
            let branch = ReverseBranch {
                hops,
                competing: Default::default(),
            };
            insert_hb_map(&mut self.branches, y, branch, charge, next_base)?.1
        };
        self.bytes = self.bytes.saturating_add(next_base.saturating_sub(base));
        Ok(())
    }

    /// Compute a branch's competing length only when a requested path passes through it.
    /// Cache the length against the whole query budget, since later paths can arrive at
    /// the same branch with a different remaining budget.
    pub(super) fn chain_has_multi<C>(
        &self,
        ctx: &Ctx,
        tree: &mut ReverseHopTree<'_, C>,
        mut node: u64,
        mut length: u32,
        max_len: u32,
    ) -> Result<bool> {
        ctx.check()?;
        let mut steps = 0usize;
        let mut poll = || {
            #[cfg(test)]
            test_hooks::REVERSE_SUFFIX_STEPS.with(|count| count.set(count.get() + 1));
            steps += 1;
            if steps.is_multiple_of(4096) {
                #[cfg(any(test, feature = "failpoints"))]
                test_hooks::fire_traversal_poll();
                ctx.check()?;
            }
            Ok(())
        };
        let mut remaining = max_len;
        while length > 0 {
            poll()?;
            if let Some(branch) = self.branches.get(&node) {
                let competing = match branch.competing.get() {
                    Some(&cached) => cached,
                    None => {
                        let len =
                            self.competing_length(ctx, tree, node, branch, max_len, &mut poll)?;
                        branch.competing.set(len).expect("branch resolved once");
                        len
                    }
                };
                if competing.is_some_and(|len| len <= remaining) {
                    return Ok(true);
                }
            }
            node = tree.parent[&(node, length)].node;
            length -= 1;
            remaining -= 1;
        }
        Ok(false)
    }

    pub(super) fn competing_length<C>(
        &self,
        ctx: &Ctx,
        tree: &mut ReverseHopTree<'_, C>,
        source: u64,
        branch: &ReverseBranch,
        max_len: u32,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<Option<u32>> {
        let depth = tree.dist[&source];
        let mut shortest = None;
        let mut second = None;
        let parents = tree.parent;
        // A shortest-hop suffix descends one level per step. Only a larger
        // depth gap needs the ancestry index to tell whether it revisits source.
        let cheap_certificate = |v, suffix| {
            if source == VIRT || suffix <= depth {
                Some(true)
            } else if suffix - 1 == depth {
                Some(parents[&(v, suffix)].node != source)
            } else {
                None
            }
        };
        let mut unresolved_min: Option<u32> = None;
        let mut first_deep = None;
        for (i, &u) in branch.hops.iter().enumerate() {
            poll()?;
            let suffix = tree.dist[&u];
            let len = suffix + 1;
            if len > max_len || second.is_some_and(|best| best <= len) {
                continue;
            }
            match cheap_certificate(u, suffix) {
                Some(true) => {
                    if shortest.is_none_or(|best| len < best) {
                        second = shortest;
                        shortest = Some(len);
                    } else {
                        second = Some(len);
                    }
                }
                Some(false) => {
                    if self.branches.contains_key(&u) {
                        // Every returning child is one level below source.
                        unresolved_min = Some(len);
                    }
                }
                None => {
                    first_deep.get_or_insert(i);
                }
            }
        }

        // Two cheap certificates beat every deferred hop, regardless of hop
        // order. Otherwise the real source's minimum-hop parent already gives
        // the shortest route, so a certified deep hop competes for second.
        // A returning child has a smaller lower bound than every deep hop.
        // When present, let the walk explore it before checking intervals.
        if let Some(start) = first_deep.filter(|_| second.is_none() && unresolved_min.is_none()) {
            for &u in &branch.hops[start..] {
                poll()?;
                let suffix = tree.dist[&u];
                let len = suffix + 1;
                if suffix.saturating_sub(depth) <= 1
                    || len > max_len
                    || second.is_some_and(|best| best <= len)
                {
                    continue;
                }
                if tree.suffix_avoids(ctx, u, source, poll)? {
                    second = Some(len);
                } else {
                    unresolved_min = Some(unresolved_min.map_or(len, |old| old.min(len)));
                }
            }
        }
        let Some(lower_bound) = unresolved_min else {
            return Ok(second);
        };
        if second.is_some_and(|len| len <= lower_bound) {
            return Ok(second);
        }

        // The shortest first edge leads to a shallower node. Search the other
        // edges that can improve the threshold, forbidding the source. Cutting
        // loops from a completed suffix preserves its distinct first edge.
        let mut scratch = ctx.charge(0)?;
        // A prefix plus its minimum suffix is a lower bound for every exit
        // reachable through it. This bound never decreases along an edge.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Work {
            Visit,
            TreeChildren,
            IndexedReturns,
            CheckIntervals,
        }
        let mut queue = BinaryHeap::new();
        let mut intervals = BinaryHeap::new();
        // Visits run first. Groups at the same bound take turns dispatching them.
        // Different suffix depths need separate return groups even at one node.
        let mut return_runs = Vec::new();
        let mut dispatched_visit = None;
        let mut next_runs = HbMap::default();
        let mut turn = 0u64;
        let mut tie_budget = tree.dist.len();
        let mut prefixes = HbMap::default();
        let mut base = push_heap(
            &mut queue,
            Reverse((depth, (0, 0), Work::Visit, source, 0u32, (0, usize::MAX))),
            &mut scratch,
            0,
        )?;
        loop {
            let mut charged_scan = false;
            let ready = dispatched_visit.as_ref().or_else(|| queue.peek());
            let take_ready = match (ready, intervals.peek()) {
                (
                    Some(Reverse((bound, _, work, u, _, (start, end)))),
                    Some(Reverse((check, _, _, _, _, _))),
                ) if bound == check => {
                    // Below a child of this depth even the shallowest neighbor
                    // needs intervals. Otherwise allow cheap scans up to the
                    // cost of one index, counting the pop and its whole slice.
                    let can_exit =
                        *work != Work::TreeChildren || tree.dist[u].saturating_sub(depth) < 2;
                    let hops = self.branches.get(u).map_or(1, |b| b.hops.len());
                    let pop_cost = usize::from(dispatched_visit.is_none());
                    if tree.ancestry.is_none()
                        && can_exit
                        && let Some(left) =
                            tie_budget.checked_sub(pop_cost + (hops.min(*end) - start))
                    {
                        tie_budget = left;
                        charged_scan = true;
                        true
                    } else {
                        false
                    }
                }
                (Some(Reverse((bound, ..))), Some(Reverse((check, ..)))) => bound < check,
                (Some(_), None) => true,
                (None, _) => false,
            };
            let next = if take_ready {
                dispatched_visit.take().or_else(|| queue.pop())
            } else {
                if let Some(visit) = dispatched_visit.take() {
                    // The interval can schedule other work before this visit.
                    base = push_heap(&mut queue, visit, &mut scratch, base)?;
                }
                intervals.pop()
            };
            let Some(Reverse((bound, _, work, u, prefix, (start, end)))) = next else {
                break;
            };
            poll()?;
            if second.is_some_and(|len| len <= bound) {
                break;
            }
            if prefixes.get(&u).is_some_and(|&best| best < prefix) {
                continue;
            }
            let parent = parents[&(u, tree.dist[&u])].node;
            let hops = self
                .branches
                .get(&u)
                .map_or(std::slice::from_ref(&parent), |b| b.hops.as_slice());
            let next_prefix = prefix + 1;
            // Keep the first and last possible hop of each group. Recheck
            // the bound and the shortest known prefix when dispatching it.
            let mut children = None;
            let mut deferred = None;
            let mut indexed_returns: Option<(u32, usize, usize)> = None;
            let record_group = |group: &mut Option<(u32, usize, usize)>, lower: u32, offset| {
                let (min, _, end) = group.get_or_insert((lower, offset, offset + 1));
                *min = (*min).min(lower);
                *end = offset + 1;
            };
            for (offset, &v) in hops.iter().enumerate().take(end).skip(start) {
                poll()?;
                if v == source {
                    continue;
                }
                let suffix = tree.dist[&v];
                let Some(lower) = next_prefix.checked_add(suffix) else {
                    continue;
                };
                if lower > max_len || second.is_some_and(|len| len <= lower) {
                    continue;
                }
                let cheap = cheap_certificate(v, suffix);
                let child = cheap.is_none() && parents[&(v, suffix)].node == u;
                let needs_index = cheap.is_none() && !child && v != parent;
                let avoids = match work {
                    Work::Visit if child => {
                        record_group(&mut children, lower, offset);
                        continue;
                    }
                    Work::Visit if needs_index && tree.ancestry.is_none() => {
                        record_group(&mut deferred, lower, offset);
                        continue;
                    }
                    Work::Visit | Work::CheckIntervals if needs_index => {
                        if tree.suffix_avoids(ctx, v, source, poll)? {
                            true
                        } else {
                            // A later exit in this slice may prune all returns.
                            if let Some(run) = indexed_returns
                                && run.0 != lower
                            {
                                base = push_vec(&mut return_runs, run, &mut scratch, base)?;
                                indexed_returns = None;
                            }
                            record_group(&mut indexed_returns, lower, offset);
                            continue;
                        }
                    }
                    Work::Visit => cheap.unwrap_or(false),
                    Work::TreeChildren if child => false,
                    // Every indexed exit in this slice already set or tied
                    // the threshold. Only returning hops survive the bound.
                    Work::IndexedReturns if needs_index && lower == bound => false,
                    _ => continue,
                };
                if avoids {
                    // Shallow first edges were counted by the initial scan.
                    if u != source || needs_index {
                        if lower == bound || lower == lower_bound {
                            return Ok(Some(lower));
                        }
                        second = Some(lower);
                    }
                } else if (cheap != Some(false) || self.branches.contains_key(&v))
                    && prefixes.get(&v).is_none_or(|&best| next_prefix < best)
                {
                    #[cfg(test)]
                    test_hooks::REVERSE_WALK_ENQUEUES.with(|count| count.set(count.get() + 1));
                    (_, base) = insert_hb_map(&mut prefixes, v, next_prefix, &mut scratch, base)?;
                    let visit =
                        Reverse((lower, (0, 0), Work::Visit, v, next_prefix, (0, usize::MAX)));
                    if charged_scan && work == Work::TreeChildren && offset + 1 < end {
                        // All tree children have the group's bound. Its visit
                        // precedes every ready group, including the continuation.
                        // Hand it directly to the next turn to save a heap pop.
                        dispatched_visit = Some(visit);
                    } else {
                        base = push_heap(&mut queue, visit, &mut scratch, base)?;
                    }
                    let remainder = match work {
                        Work::TreeChildren => &mut children,
                        Work::IndexedReturns => &mut indexed_returns,
                        _ => continue,
                    };
                    if offset + 1 < end {
                        if charged_scan {
                            // Admission reserved the full slice. Its continuation
                            // will reserve the unscanned hops on its own turn.
                            tie_budget += end - (offset + 1);
                        }
                        *remainder = Some((bound, offset + 1, end));
                    }
                    break;
                }
            }
            if work == Work::IndexedReturns
                && indexed_returns.is_none()
                && let Some((start, end)) = next_runs.remove(&(u, prefix, end))
            {
                indexed_returns = Some((bound, start, end));
            }

            // Reverse settlement order can interleave suffix depths. Link
            // disjoint runs of the same bound so only one is ready at a time
            // and resuming it never rescans runs belonging to other depths.
            // Size the table for this scan. Enumerating later groups must not
            // traverse the spare capacity left by an earlier high-degree node.
            let mut runs_by_bound = HbMap::default();
            if !return_runs.is_empty() {
                for (lower, start, end) in return_runs.drain(..).chain(indexed_returns.take()) {
                    poll()?;
                    if second.is_some_and(|len| len <= lower) {
                        continue;
                    }
                    if let Some((_, last_end)) = runs_by_bound.get_mut(&lower) {
                        (_, base) = insert_hb_map(
                            &mut next_runs,
                            (u, prefix, *last_end),
                            (start, end),
                            &mut scratch,
                            base,
                        )?;
                        *last_end = end;
                    } else {
                        (_, base) = insert_hb_map(
                            &mut runs_by_bound,
                            lower,
                            (start..end, end),
                            &mut scratch,
                            base,
                        )?;
                    }
                }
            }
            // Start the narrower of two new slices first. In particular, a
            // singleton can expose its exit before a tied clique grows the heap.
            turn = turn.saturating_add(1);
            let groups = [
                (Work::TreeChildren, children),
                (Work::IndexedReturns, indexed_returns),
                (Work::CheckIntervals, deferred),
            ];
            let mixed_bounds = !runs_by_bound.is_empty();
            #[cfg(test)]
            test_hooks::REVERSE_BOUND_SLOTS
                .with(|count| count.set(count.get() + runs_by_bound.capacity()));
            let bound_bytes = map_bytes(&runs_by_bound);
            let other_groups = runs_by_bound
                .into_iter()
                .map(|(lower, (run, _))| (Work::IndexedReturns, Some((lower, run.start, run.end))));
            for (kind, group) in groups.into_iter().chain(other_groups) {
                if let Some((lower, start, end)) = group
                    && second.is_none_or(|len| lower < len)
                {
                    if mixed_bounds {
                        poll()?;
                    }
                    base = push_heap(
                        if kind == Work::CheckIntervals {
                            &mut intervals
                        } else {
                            &mut queue
                        },
                        Reverse((lower, (turn, end - start), kind, u, prefix, (start, end))),
                        &mut scratch,
                        base,
                    )?;
                }
            }
            if mixed_bounds {
                base -= bound_bytes;
                scratch.resize(base)?;
            }
        }
        Ok(second)
    }
}

pub(super) struct ReverseHopTree<'a, C> {
    pub(super) parent: &'a HbMap<(u64, u32), Parent>,
    pub(super) dist: &'a HbMap<u64, u32>,
    pub(super) ancestry: &'a mut Option<ReverseAncestry<C>>,
    pub(super) charge_index: &'a dyn Fn(u64) -> Result<C>,
}

pub(super) struct ReverseAncestry<C> {
    intervals: HbMap<u64, std::ops::Range<usize>>,
    _charge: C,
}

impl<C> ReverseAncestry<C> {
    fn avoids(&self, node: u64, source: u64) -> bool {
        !self.intervals[&source].contains(&self.intervals[&node].start)
    }
}

impl<C> ReverseHopTree<'_, C> {
    fn suffix_avoids(
        &mut self,
        ctx: &Ctx,
        node: u64,
        source: u64,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<bool> {
        if let Some(index) = self.ancestry.as_ref() {
            return Ok(index.avoids(node, source));
        }

        #[cfg(test)]
        test_hooks::REVERSE_ANCESTRY_BUILDS.with(|count| count.set(count.get() + 1));

        // Thread the real children into sibling lists. The virtual endpoint
        // cannot appear on a suffix. Its label need not be a minimum-hop label.
        let count = self.dist.len() - usize::from(self.dist.contains_key(&VIRT));
        let scratch = super::super::charged::table_bound(count, size_of::<(u64, [u64; 2])>());
        let _scratch = ctx.charge(scratch)?;
        let mut links = HbMap::with_capacity_and_hasher(count, Default::default());
        let mut root = VIRT;
        for (&child, &depth) in self.dist {
            poll()?;
            if depth == 0 {
                root = child;
            } else if child != VIRT {
                let parent = self.parent[&(child, depth)].node;
                let [first_child, _] = links.entry(parent).or_insert([VIRT; 2]);
                let sibling = std::mem::replace(first_child, child);
                links.entry(child).or_insert([VIRT; 2])[1] = sibling;
            }
        }

        // A preorder gives each subtree a contiguous half-open interval.
        // Traverse iteratively so that depth is limited only by the query.
        let bytes =
            super::super::charged::table_bound(count, size_of::<(u64, std::ops::Range<usize>)>());
        let charge = (self.charge_index)(bytes)?;
        let mut intervals = HbMap::with_capacity_and_hasher(count, Default::default());
        let mut cur = root;
        'visit: loop {
            poll()?;
            let start = intervals.len();
            intervals.insert(cur, start..start);
            let child = links[&cur][0];
            if child != VIRT {
                cur = child;
                continue;
            }
            loop {
                poll()?;
                let end = intervals.len();
                intervals.get_mut(&cur).unwrap().end = end;
                if cur == root {
                    break 'visit;
                }
                let sibling = links[&cur][1];
                if sibling != VIRT {
                    cur = sibling;
                    continue 'visit;
                }
                cur = self.parent[&(cur, self.dist[&cur])].node;
            }
        }
        let index = self.ancestry.insert(ReverseAncestry {
            intervals,
            _charge: charge,
        });
        Ok(index.avoids(node, source))
    }
}
