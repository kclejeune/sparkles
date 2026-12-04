//! Resumable streaming path-search job state machines.

#[cfg(any(test, feature = "failpoints"))]
use super::test_hooks;
use super::{
    Algorithm, BoundedTreeOutcome, ByteCharge, ChargedTree, Cost, Edge, Found, HbMap, HbSet,
    Parent, PathSearchSpec, PrefixCost, ReverseAlternatives, ReverseAncestry, ReverseHopTree,
    SearchContext, Step, TreePathIter, VIRT, insert_hb_map, insert_hb_set, map_bytes,
    push_hb_map_vec, push_heap, push_vec, reconstruct_bounded, set_bytes, sort_checked_by_key,
    sort_dedup_u64_checked, vec_bytes,
};
use crate::error::Result;
use crate::sparql::ctx::Ctx;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Resumable stream over a single-source/single-target BFS or Dijkstra [`ChargedTree`].
pub(super) struct TreeStreamJob {
    tree: ChargedTree,
    cost: Option<HbMap<u64, Cost>>,
    rank: Option<HbMap<u64, u32>>,
    root: u64,
    forward: bool,
    all: bool,
    by_level: bool,
    weighted: bool,
    need_edges: bool,
    pending_zero: bool,
    ends: Vec<u64>,
    end_idx: usize,
    cur_end: u64,
    iter: Option<TreePathIter>,
}

impl TreeStreamJob {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open(
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        root: u64,
        forward: bool,
        targets: Option<&[u64]>,
        all: bool,
        close: bool,
        call_begin: bool,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Self> {
        if call_begin {
            search.begin();
        }
        let weighted = spec.weighted();
        let need_edges = spec.per_edge() || weighted;
        let by_level = !need_edges && !all;
        let (tree, cost) = if weighted {
            let (tree, dist) = search.run_dijkstra(
                ctx,
                spec,
                root,
                forward,
                targets,
                all,
                close,
                None,
                None,
                root,
                charge,
                outer_bytes,
            )?;
            let cost = if all { Some(dist) } else { None };
            (tree, cost)
        } else {
            let tree = search.run_bfs(
                ctx,
                spec,
                root,
                forward,
                targets,
                all,
                close,
                charge,
                outer_bytes,
            )?;
            (tree, None)
        };
        let mut base = search
            .retained_bytes()
            .saturating_add(outer_bytes)
            .saturating_add(tree.retained_bytes())
            .saturating_add(cost.as_ref().map_or(0, map_bytes));
        charge.resize(base)?;
        let rank = if all && cost.is_some() {
            let (r, next_base) = tree.build_ranks(ctx, charge, base)?;
            base = next_base;
            Some(r)
        } else {
            None
        };
        let end_count = targets.map_or(tree.order.len(), <[u64]>::len);
        charge.resize(base.saturating_add(vec_bytes::<u64>(end_count)))?;
        let mut ends: Vec<u64> = Vec::with_capacity(end_count);
        if let Some(ts) = targets {
            for (idx, &t) in ts.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                ends.push(if t == root { VIRT } else { t });
            }
        } else {
            for (idx, &(n, _)) in tree.order.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                ends.push(n);
            }
        }
        let pending_zero = spec.min_len == 0 && close;
        if pending_zero {
            let mut keep = 0usize;
            for idx in 0..ends.len() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                if ends[idx] != VIRT {
                    if keep != idx {
                        ends[keep] = ends[idx];
                    }
                    keep += 1;
                }
            }
            ends.truncate(keep);
        }
        let job = Self {
            tree,
            cost,
            rank,
            root,
            forward,
            all,
            by_level,
            weighted,
            need_edges,
            pending_zero,
            ends,
            end_idx: 0,
            cur_end: 0,
            iter: None,
        };
        charge.resize(
            search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(job.retained_bytes()),
        )?;
        Ok(job)
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        self.tree
            .retained_bytes()
            .saturating_add(self.cost.as_ref().map_or(0, map_bytes))
            .saturating_add(self.rank.as_ref().map_or(0, map_bytes))
            .saturating_add(vec_bytes::<u64>(self.ends.capacity()))
            .saturating_add(self.iter.as_ref().map_or(0, TreePathIter::retained_bytes))
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        if self.pending_zero {
            self.pending_zero = false;
            search.paths_found += 1;
            return Ok(Some(Found {
                start: self.root,
                end: self.root,
                edges: Vec::new(),
                len: 0,
                cost: 0.0,
            }));
        }
        loop {
            ctx.check()?;
            if let Some(it) = &mut self.iter {
                let outer_for_iter = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(self.tree.retained_bytes())
                    .saturating_add(self.cost.as_ref().map_or(0, map_bytes))
                    .saturating_add(self.rank.as_ref().map_or(0, map_bytes))
                    .saturating_add(vec_bytes::<u64>(self.ends.capacity()));
                if let Some(mut edges) = it.next_path(
                    ctx,
                    &self.tree,
                    self.cost.as_ref(),
                    self.rank.as_ref(),
                    &|_| false,
                    charge,
                    outer_for_iter,
                )? {
                    let root = self.root;
                    for (idx, e) in edges.iter_mut().enumerate() {
                        if idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        *e = e.map(|x| if x == VIRT { root } else { x });
                    }
                    let len = edges.len();
                    let cost = if self.weighted {
                        let w_outer = outer_bytes
                            .saturating_add(self.retained_bytes())
                            .saturating_add(vec_bytes::<Edge>(edges.capacity()));
                        search.path_cost(ctx, spec, &edges, charge, w_outer)?
                    } else {
                        len as f64
                    };
                    if !self.all {
                        self.iter = None;
                    }
                    let edges = if self.need_edges { edges } else { Vec::new() };
                    let (start, end) = if self.forward {
                        (self.root, self.cur_end)
                    } else {
                        (self.cur_end, self.root)
                    };
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start,
                        end,
                        edges,
                        len,
                        cost,
                    }));
                }
                self.iter = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if self.end_idx >= self.ends.len() {
                return Ok(None);
            }
            let m = self.ends[self.end_idx];
            self.end_idx += 1;
            let other_end = if m == VIRT { self.root } else { m };
            if self.by_level && !self.weighted {
                if let Some(&(_, level)) = self.tree.first.get(&m) {
                    let (start, end) = if self.forward {
                        (self.root, other_end)
                    } else {
                        (other_end, self.root)
                    };
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start,
                        end,
                        edges: Vec::new(),
                        len: level as usize,
                        cost: level as f64,
                    }));
                }
                continue;
            }
            self.cur_end = other_end;
            let base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            self.iter =
                TreePathIter::open(&self.tree, m, self.all, self.rank.as_ref(), charge, base)?;
        }
    }
}

/// Resumable stream for unweighted bidirectional `path:allShortest` between `(s, t)`.
pub(super) struct BidiUnweightedJob {
    pub(super) s: u64,
    pub(super) t: u64,
    pub(super) f: ChargedTree,
    pub(super) b: ChargedTree,
    pub(super) meet: Vec<u64>,
    pub(super) meet_idx: usize,
    pub(super) need_edges: bool,
    pub(super) front_iter: Option<TreePathIter>,
    pub(super) cur_front: Option<Vec<Edge>>,
    pub(super) back_iter: Option<TreePathIter>,
}

impl BidiUnweightedJob {
    pub(super) fn retained_bytes(&self) -> u64 {
        self.f
            .retained_bytes()
            .saturating_add(self.b.retained_bytes())
            .saturating_add(vec_bytes::<u64>(self.meet.capacity()))
            .saturating_add(
                self.front_iter
                    .as_ref()
                    .map_or(0, TreePathIter::retained_bytes),
            )
            .saturating_add(
                self.cur_front
                    .as_ref()
                    .map_or(0, |v| vec_bytes::<Edge>(v.capacity())),
            )
            .saturating_add(
                self.back_iter
                    .as_ref()
                    .map_or(0, TreePathIter::retained_bytes),
            )
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        let s = self.s;
        let real = |x: u64| if x == VIRT { s } else { x };
        loop {
            ctx.check()?;
            if let (Some(front), Some(bit)) = (&self.cur_front, &mut self.back_iter) {
                let outer_bit = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(self.f.retained_bytes())
                    .saturating_add(self.b.retained_bytes())
                    .saturating_add(vec_bytes::<u64>(self.meet.capacity()))
                    .saturating_add(
                        self.front_iter
                            .as_ref()
                            .map_or(0, TreePathIter::retained_bytes),
                    )
                    .saturating_add(vec_bytes::<Edge>(front.capacity()));
                if let Some(back) =
                    bit.next_path(ctx, &self.b, None, None, &|_| false, charge, outer_bit)?
                {
                    let len = front.len().saturating_add(back.len());
                    let edges = if self.need_edges {
                        let base_all = search
                            .retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(self.retained_bytes())
                            .saturating_add(vec_bytes::<Edge>(back.capacity()));
                        charge.resize(base_all.saturating_add(vec_bytes::<Edge>(len)))?;
                        let mut e = Vec::with_capacity(len);
                        for (idx, edge) in front.iter().chain(back.iter()).enumerate() {
                            if idx.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            e.push(edge.map(real));
                        }
                        e
                    } else {
                        Vec::new()
                    };
                    drop(back);
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start: self.s,
                        end: self.t,
                        edges,
                        len,
                        cost: len as f64,
                    }));
                }
                self.back_iter = None;
                self.cur_front = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if let Some(fit) = &mut self.front_iter {
                let outer_fit = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(self.f.retained_bytes())
                    .saturating_add(self.b.retained_bytes())
                    .saturating_add(vec_bytes::<u64>(self.meet.capacity()));
                if let Some(front) =
                    fit.next_path(ctx, &self.f, None, None, &|_| false, charge, outer_fit)?
                {
                    let m = self.meet[self.meet_idx - 1];
                    self.cur_front = Some(front);
                    let base_b = search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes());
                    self.back_iter = TreePathIter::open(&self.b, m, true, None, charge, base_b)?;
                    continue;
                }
                self.front_iter = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if self.meet_idx >= self.meet.len() {
                return Ok(None);
            }
            let m = self.meet[self.meet_idx];
            self.meet_idx += 1;
            let base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            self.front_iter = TreePathIter::open(&self.f, m, true, None, charge, base)?;
        }
    }
}

/// Resumable stream for weighted bidirectional `path:allShortest` between `(s, t)`.
pub(super) struct BidiWeightedAllJob {
    pub(super) s: u64,
    pub(super) t: u64,
    pub(super) tt: u64,
    pub(super) trees: [ChargedTree; 2],
    pub(super) dist: [HbMap<u64, Cost>; 2],
    pub(super) ranks: [HbMap<u64, u32>; 2],
    pub(super) top0: Cost,
    pub(super) joins: Vec<(Edge, Cost)>,
    pub(super) join_idx: usize,
    pub(super) need_edges: bool,
    pub(super) at_end_iter: Option<TreePathIter>,
    pub(super) front_iter: Option<TreePathIter>,
    pub(super) cur_front: Option<Vec<Edge>>,
    pub(super) back_iter: Option<TreePathIter>,
    pub(super) skip_joins: bool,
}

impl BidiWeightedAllJob {
    fn base_fixed_bytes(&self) -> u64 {
        self.trees[0]
            .retained_bytes()
            .saturating_add(self.trees[1].retained_bytes())
            .saturating_add(map_bytes(&self.dist[0]))
            .saturating_add(map_bytes(&self.dist[1]))
            .saturating_add(map_bytes(&self.ranks[0]))
            .saturating_add(map_bytes(&self.ranks[1]))
            .saturating_add(vec_bytes::<(Edge, Cost)>(self.joins.capacity()))
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        self.base_fixed_bytes()
            .saturating_add(
                self.at_end_iter
                    .as_ref()
                    .map_or(0, TreePathIter::retained_bytes),
            )
            .saturating_add(
                self.front_iter
                    .as_ref()
                    .map_or(0, TreePathIter::retained_bytes),
            )
            .saturating_add(
                self.cur_front
                    .as_ref()
                    .map_or(0, |v| vec_bytes::<Edge>(v.capacity())),
            )
            .saturating_add(
                self.back_iter
                    .as_ref()
                    .map_or(0, TreePathIter::retained_bytes),
            )
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        let s = self.s;
        let real = |x: u64| if x == VIRT { s } else { x };
        loop {
            ctx.check()?;
            let fixed = self.base_fixed_bytes();
            if let Some(it) = &mut self.at_end_iter {
                let outer_it = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(fixed);
                if let Some(mut edges) = it.next_path(
                    ctx,
                    &self.trees[0],
                    Some(&self.dist[0]),
                    Some(&self.ranks[0]),
                    &|_| false,
                    charge,
                    outer_it,
                )? {
                    for (idx, edge) in edges.iter_mut().enumerate() {
                        if idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        *edge = edge.map(real);
                    }
                    let len = edges.len();
                    let w_outer = outer_bytes
                        .saturating_add(self.retained_bytes())
                        .saturating_add(vec_bytes::<Edge>(edges.capacity()));
                    let cost = search.path_cost(ctx, spec, &edges, charge, w_outer)?;
                    let edges = if self.need_edges { edges } else { Vec::new() };
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start: self.s,
                        end: self.t,
                        edges,
                        len,
                        cost,
                    }));
                }
                self.at_end_iter = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if self.skip_joins {
                return Ok(None);
            }
            if let (Some(front), Some(bit)) = (&self.cur_front, &mut self.back_iter) {
                let outer_bit = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(fixed)
                    .saturating_add(
                        self.front_iter
                            .as_ref()
                            .map_or(0, TreePathIter::retained_bytes),
                    )
                    .saturating_add(vec_bytes::<Edge>(front.capacity()));
                let dist0 = &self.dist[0];
                let top0 = self.top0;
                let forbid_region0 = |node: u64| dist0.get(&node).is_some_and(|&c| c < top0);
                if let Some(back) = bit.next_path(
                    ctx,
                    &self.trees[1],
                    Some(&self.dist[1]),
                    Some(&self.ranks[1]),
                    &forbid_region0,
                    charge,
                    outer_bit,
                )? {
                    let e = self.joins[self.join_idx - 1].0;
                    let len = front.len().saturating_add(1).saturating_add(back.len());
                    let base_all = search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes())
                        .saturating_add(vec_bytes::<Edge>(back.capacity()));
                    charge.resize(base_all.saturating_add(vec_bytes::<Edge>(len)))?;
                    let mut path = Vec::with_capacity(len);
                    for (idx, edge) in front
                        .iter()
                        .copied()
                        .chain(std::iter::once(e))
                        .chain(back.iter().copied())
                        .enumerate()
                    {
                        if idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        path.push(edge.map(real));
                    }
                    drop(back);
                    let w_outer = outer_bytes
                        .saturating_add(self.retained_bytes())
                        .saturating_add(vec_bytes::<Edge>(path.capacity()));
                    let cost = search.path_cost(ctx, spec, &path, charge, w_outer)?;
                    let edges = if self.need_edges { path } else { Vec::new() };
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start: self.s,
                        end: self.t,
                        edges,
                        len,
                        cost,
                    }));
                }
                self.back_iter = None;
                self.cur_front = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if let Some(fit) = &mut self.front_iter {
                let outer_fit = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(fixed);
                if let Some(front) = fit.next_path(
                    ctx,
                    &self.trees[0],
                    Some(&self.dist[0]),
                    Some(&self.ranks[0]),
                    &|_| false,
                    charge,
                    outer_fit,
                )? {
                    let v = self.joins[self.join_idx - 1].0.to;
                    self.cur_front = Some(front);
                    let base_b = search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes());
                    self.back_iter = TreePathIter::open(
                        &self.trees[1],
                        v,
                        true,
                        Some(&self.ranks[1]),
                        charge,
                        base_b,
                    )?;
                    continue;
                }
                self.front_iter = None;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes()),
                )?;
            }
            if self.join_idx >= self.joins.len() {
                let _ = self.tt;
                return Ok(None);
            }
            let u = self.joins[self.join_idx].0.from;
            self.join_idx += 1;
            let base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            self.front_iter =
                TreePathIter::open(&self.trees[0], u, true, Some(&self.ranks[0]), charge, base)?;
        }
    }
}

/// Resumable Yen's algorithm for `path:kShortest` and weighted `path:allShortest` with
/// `path:maxLength`.
pub(super) enum YenMode {
    AllShortest {
        max_len: u32,
        best: Option<Cost>,
    },
    KShortest {
        max_len: u32,
        emitted: usize,
        k: usize,
    },
}

#[cfg(test)]
pub(super) fn ban_yen_prefix_edges(
    ctx: &Ctx,
    paths: &[(Vec<Edge>, Cost)],
    i: usize,
    banned_edges: &mut HbSet<Edge>,
    charge: &mut super::super::ctx::OwnedCharge,
    mut loop_base: u64,
) -> Result<u64> {
    let cur_edges = &paths.last().unwrap().0;
    let root_slice = &cur_edges[..i];
    let mut cmp_work = 0usize;
    for (p, _) in paths {
        if p.len() <= i {
            cmp_work += 1;
            if cmp_work >= 4096 {
                cmp_work = 0;
                ctx.check()?;
            }
            continue;
        }
        let mut same = true;
        if i == 0 {
            cmp_work += 1;
            if cmp_work >= 4096 {
                cmp_work = 0;
                ctx.check()?;
            }
        } else {
            let mut pos = 0usize;
            while pos < i {
                let chunk = (i - pos).min(4096 - cmp_work);
                let eq = p[pos..pos + chunk] == root_slice[pos..pos + chunk];
                cmp_work += chunk;
                if cmp_work >= 4096 {
                    cmp_work = 0;
                    ctx.check()?;
                }
                if !eq {
                    same = false;
                    break;
                }
                pos += chunk;
            }
        }
        if same {
            (_, loop_base) = insert_hb_set(banned_edges, p[i], charge, loop_base)?;
        }
    }
    Ok(loop_base)
}

/// Capacity-aware charged prefix trie over accepted Yen paths for `O(branch_degree)`
/// banned-edge lookup, shared by resumable (`YenJob`) and eager (`Engine::yen`).
#[derive(Default)]
pub(super) struct YenPrefixTrie {
    /// Node 0 is the empty prefix `[]`. `first_edge[u]` holds the first accepted outgoing
    /// edge from prefix node `u`, avoiding per-node heap allocations on non-branching tails.
    first_edge: Vec<Option<Edge>>,
    /// Additional outgoing accepted edges when prefix node `u` has degree >= 2.
    extra_edges: HbMap<usize, Vec<Edge>>,
    /// Total heap capacity bytes across all `Vec<Edge>` values in `extra_edges`.
    extra_edge_bytes: u64,
    /// Transition map `(parent_node, edge) -> child_node`.
    children: HbMap<(usize, Edge), usize>,
}

impl YenPrefixTrie {
    pub(super) fn retained_bytes(&self) -> u64 {
        vec_bytes::<Option<Edge>>(self.first_edge.capacity())
            .saturating_add(map_bytes(&self.extra_edges))
            .saturating_add(self.extra_edge_bytes)
            .saturating_add(map_bytes(&self.children))
    }

    pub(super) fn insert_from<C: ByteCharge>(
        &mut self,
        ctx: &Ctx,
        start_node: usize,
        edges: &[Edge],
        charge: &mut C,
        mut base: u64,
    ) -> Result<u64> {
        if self.first_edge.is_empty() {
            base = push_vec(&mut self.first_edge, None, charge, base)?;
        }
        let mut u = start_node;
        for (idx, &edge) in edges.iter().enumerate() {
            if idx.is_multiple_of(4096) {
                ctx.check()?;
            }
            if let Some(&next) = self.children.get(&(u, edge)) {
                u = next;
                continue;
            }
            let next = self.first_edge.len();
            base = push_vec(&mut self.first_edge, None, charge, base)?;
            (_, base) = insert_hb_map(&mut self.children, (u, edge), next, charge, base)?;
            if self.first_edge[u].is_none() {
                self.first_edge[u] = Some(edge);
            } else {
                base = push_hb_map_vec(
                    &mut self.extra_edges,
                    &mut self.extra_edge_bytes,
                    u,
                    edge,
                    charge,
                    base,
                )?;
            }
            u = next;
        }
        Ok(base)
    }

    #[inline]
    pub(super) fn child(&self, node: usize, edge: Edge) -> Option<usize> {
        self.children.get(&(node, edge)).copied()
    }

    pub(super) fn fill_banned_edges<C: ByteCharge>(
        &self,
        ctx: &Ctx,
        node: usize,
        banned_edges: &mut HbSet<Edge>,
        charge: &mut C,
        mut base: u64,
    ) -> Result<u64> {
        banned_edges.clear();
        if let Some(edge) = self.first_edge.get(node).copied().flatten() {
            (_, base) = insert_hb_set(banned_edges, edge, charge, base)?;
        }
        if let Some(extra) = self.extra_edges.get(&node) {
            for (idx, &edge) in extra.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                (_, base) = insert_hb_set(banned_edges, edge, charge, base)?;
            }
        }
        Ok(base)
    }

    pub(super) fn fill_banned_edges_fx(
        &self,
        ctx: &Ctx,
        node: usize,
        out: &mut rustc_hash::FxHashSet<Edge>,
    ) -> Result<()> {
        out.clear();
        if let Some(edge) = self.first_edge.get(node).copied().flatten() {
            out.insert(edge);
        }
        if let Some(extra) = self.extra_edges.get(&node) {
            for (idx, &edge) in extra.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                out.insert(edge);
            }
        }
        Ok(())
    }
}

pub(super) struct YenJob {
    s: u64,
    t: u64,
    tt: u64,
    mode: YenMode,
    min_len: u32,
    need_edges: bool,
    pending_zero: bool,
    done: bool,
    initialized: bool,
    need_expand: bool,
    /// Current accepted path `(edges, cost, dev_idx, dev_trie_node)`.
    cur: Option<(Vec<Edge>, Cost, usize, usize)>,
    cur_edge_bytes: u64,
    prefix: YenPrefixTrie,
    seen: HbSet<Vec<Edge>>,
    seen_edge_bytes: u64,
    heap: BinaryHeap<Reverse<(Cost, usize, u64)>>,
    cands: HbMap<u64, (Vec<Edge>, Cost, usize, usize)>,
    cands_edge_bytes: u64,
    seq: u64,
}

impl YenJob {
    pub(super) fn open(spec: &PathSearchSpec, search: &mut SearchContext, s: u64, t: u64) -> Self {
        search.begin();
        let mode = match spec.algorithm {
            Algorithm::AllShortest => YenMode::AllShortest {
                max_len: spec.max_len.unwrap_or(u32::MAX),
                best: None,
            },
            Algorithm::KShortest => YenMode::KShortest {
                max_len: spec.max_len.unwrap_or(u32::MAX),
                emitted: 0,
                k: spec.k,
            },
            Algorithm::Shortest | Algorithm::All => {
                unreachable!("YenJob handles AllShortest and KShortest")
            }
        };
        let pending_zero = spec.min_len == 0 && s == t;
        Self {
            s,
            t,
            tt: if s == t { VIRT } else { t },
            mode,
            min_len: spec.min_len,
            need_edges: spec.per_edge() || spec.weighted(),
            pending_zero,
            done: false,
            initialized: false,
            need_expand: false,
            cur: None,
            cur_edge_bytes: 0,
            prefix: YenPrefixTrie::default(),
            seen: HbSet::default(),
            seen_edge_bytes: 0,
            heap: BinaryHeap::new(),
            cands: HbMap::default(),
            cands_edge_bytes: 0,
            seq: 0,
        }
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        self.cur_edge_bytes
            .saturating_add(self.prefix.retained_bytes())
            .saturating_add(set_bytes(&self.seen))
            .saturating_add(self.seen_edge_bytes)
            .saturating_add(vec_bytes::<Reverse<(Cost, usize, u64)>>(
                self.heap.capacity(),
            ))
            .saturating_add(map_bytes(&self.cands))
            .saturating_add(self.cands_edge_bytes)
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        if self.done {
            return Ok(None);
        }
        if self.pending_zero {
            self.pending_zero = false;
            match &mut self.mode {
                YenMode::AllShortest { .. } => {
                    self.done = true;
                }
                YenMode::KShortest { emitted, k, .. } => {
                    *emitted += 1;
                    if *emitted >= *k {
                        self.done = true;
                    }
                }
            }
            search.paths_found += 1;
            return Ok(Some(Found {
                start: self.s,
                end: self.t,
                edges: Vec::new(),
                len: 0,
                cost: 0.0,
            }));
        }
        let s = self.s;
        let tt = self.tt;
        let real = |x: u64| if x == VIRT { s } else { x };
        let budget = spec.max_len;
        if !self.initialized {
            self.initialized = true;
            let none_n = HbSet::default();
            let none_e = HbSet::default();
            let spur_outer = outer_bytes.saturating_add(self.retained_bytes());
            let Some((first, _)) = search.run_spur(
                ctx,
                spec,
                s,
                tt,
                s,
                &none_n,
                &none_e,
                budget,
                PrefixCost::zero(budget.unwrap_or(0)),
                charge,
                spur_outer,
            )?
            else {
                self.done = true;
                return Ok(None);
            };
            let first_bytes = vec_bytes::<Edge>(first.capacity());
            let first_cost = search.exact_cost(
                ctx,
                spec,
                &first,
                real,
                charge,
                outer_bytes
                    .saturating_add(self.retained_bytes())
                    .saturating_add(first_bytes),
            )?;
            let clone_bytes = vec_bytes::<Edge>(first.len());
            let mut base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes())
                .saturating_add(first_bytes);
            charge.resize(base.saturating_add(clone_bytes))?;
            let first_clone = first.clone();
            let clone_cap = vec_bytes::<Edge>(first_clone.capacity());
            base = base.saturating_add(clone_cap);
            self.seen_edge_bytes = self.seen_edge_bytes.saturating_add(clone_cap);
            (_, base) = insert_hb_set(&mut self.seen, first_clone, charge, base)?;
            base = self.prefix.insert_from(ctx, 0, &first, charge, base)?;
            self.cur_edge_bytes = first_bytes;
            self.cur = Some((first, first_cost, 0, 0));
            charge.resize(base)?;
            self.need_expand = false;
        }
        loop {
            ctx.check()?;
            if self.need_expand {
                self.need_expand = false;
                let (cur_len, dev_idx, mut trie_node) = {
                    let (ref edges, _, d_idx, d_node) = *self.cur.as_ref().unwrap();
                    (edges.len(), d_idx, d_node)
                };
                if budget.is_none_or(|m| (dev_idx as u32) < m) && dev_idx < cur_len {
                    let nodes_bytes = vec_bytes::<u64>(cur_len.saturating_add(1));
                    let base_before = search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes());
                    charge.resize(base_before.saturating_add(nodes_bytes))?;
                    let mut nodes: Vec<u64> = Vec::with_capacity(cur_len.saturating_add(1));
                    nodes.push(s);
                    for (idx, e) in self.cur.as_ref().unwrap().0.iter().enumerate() {
                        if idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        nodes.push(e.to);
                    }
                    let nodes_cap_bytes = vec_bytes::<u64>(nodes.capacity());
                    let track_prefix = spec.weighted() && budget.is_some();
                    let mut prefix_cost = Cost::ZERO;
                    let (mut prefix_wmin, mut prefix_wmax) = (f64::INFINITY, 0.0f64);
                    if track_prefix {
                        for idx in 0..dev_idx {
                            if idx.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            let edge = self.cur.as_ref().unwrap().0[idx].map(real);
                            let w = search.weight(
                                ctx,
                                spec,
                                &edge,
                                charge,
                                outer_bytes
                                    .saturating_add(self.retained_bytes())
                                    .saturating_add(nodes_cap_bytes),
                            )?;
                            if w > 0.0 {
                                prefix_wmin = prefix_wmin.min(w);
                                prefix_wmax = prefix_wmax.max(w);
                            }
                            prefix_cost = prefix_cost.add(Cost::of(w));
                        }
                    }
                    let mut banned_edges: HbSet<Edge> = HbSet::default();
                    let mut banned_nodes: HbSet<u64> = HbSet::default();
                    let mut loop_base = search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(self.retained_bytes())
                        .saturating_add(nodes_cap_bytes);
                    for (nd_idx, &nd) in nodes[..dev_idx].iter().enumerate() {
                        if nd_idx.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        (_, loop_base) = insert_hb_set(&mut banned_nodes, nd, charge, loop_base)?;
                    }
                    for (i, &spur_node) in nodes.iter().enumerate().take(cur_len).skip(dev_idx) {
                        ctx.check()?;
                        let step_budget = match budget {
                            Some(m) if m <= i as u32 => break,
                            Some(m) => Some(m - i as u32),
                            None => None,
                        };
                        if i > dev_idx && track_prefix {
                            let edge = self.cur.as_ref().unwrap().0[i - 1].map(real);
                            let temp_bytes = nodes_cap_bytes
                                .saturating_add(set_bytes(&banned_edges))
                                .saturating_add(set_bytes(&banned_nodes));
                            let w = search.weight(
                                ctx,
                                spec,
                                &edge,
                                charge,
                                outer_bytes
                                    .saturating_add(self.retained_bytes())
                                    .saturating_add(temp_bytes),
                            )?;
                            if w > 0.0 {
                                prefix_wmin = prefix_wmin.min(w);
                                prefix_wmax = prefix_wmax.max(w);
                            }
                            prefix_cost = prefix_cost.add(Cost::of(w));
                        }
                        let loop_base = search
                            .retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(self.retained_bytes())
                            .saturating_add(nodes_cap_bytes)
                            .saturating_add(set_bytes(&banned_edges))
                            .saturating_add(set_bytes(&banned_nodes));
                        let _ = self.prefix.fill_banned_edges(
                            ctx,
                            trie_node,
                            &mut banned_edges,
                            charge,
                            loop_base,
                        )?;
                        let temp_bytes = nodes_cap_bytes
                            .saturating_add(set_bytes(&banned_edges))
                            .saturating_add(set_bytes(&banned_nodes));
                        let spur_outer = outer_bytes
                            .saturating_add(self.retained_bytes())
                            .saturating_add(temp_bytes);
                        let prefix = PrefixCost {
                            cost: prefix_cost,
                            wmin: prefix_wmin,
                            wmax: prefix_wmax,
                            total_max_len: budget.unwrap_or(0),
                        };
                        let sp = search.run_spur(
                            ctx,
                            spec,
                            spur_node,
                            tt,
                            s,
                            &banned_nodes,
                            &banned_edges,
                            step_budget,
                            prefix,
                            charge,
                            spur_outer,
                        )?;
                        if let Some((sp, _)) = sp {
                            let total_len = i.saturating_add(sp.len());
                            let sp_bytes = vec_bytes::<Edge>(sp.capacity());
                            let path_base = search
                                .retained_bytes()
                                .saturating_add(outer_bytes)
                                .saturating_add(self.retained_bytes())
                                .saturating_add(temp_bytes)
                                .saturating_add(sp_bytes);
                            charge
                                .resize(path_base.saturating_add(vec_bytes::<Edge>(total_len)))?;
                            let mut path = Vec::with_capacity(total_len);
                            for (idx, edge) in self.cur.as_ref().unwrap().0[..i]
                                .iter()
                                .copied()
                                .chain(sp)
                                .enumerate()
                            {
                                if idx.is_multiple_of(4096) {
                                    ctx.check()?;
                                }
                                path.push(edge);
                            }
                            let path_bytes = vec_bytes::<Edge>(path.capacity());
                            if !self.seen.contains(&path) {
                                let c = search.exact_cost(
                                    ctx,
                                    spec,
                                    &path,
                                    real,
                                    charge,
                                    outer_bytes
                                        .saturating_add(self.retained_bytes())
                                        .saturating_add(temp_bytes)
                                        .saturating_add(path_bytes),
                                )?;
                                let len = path.len();
                                let clone_bytes = vec_bytes::<Edge>(len);
                                let mut cbase = search
                                    .retained_bytes()
                                    .saturating_add(outer_bytes)
                                    .saturating_add(self.retained_bytes())
                                    .saturating_add(temp_bytes)
                                    .saturating_add(path_bytes);
                                charge.resize(cbase.saturating_add(clone_bytes))?;
                                let seen_copy = path.clone();
                                let seen_cap = vec_bytes::<Edge>(seen_copy.capacity());
                                cbase = cbase.saturating_add(seen_cap);
                                self.seen_edge_bytes =
                                    self.seen_edge_bytes.saturating_add(seen_cap);
                                (_, cbase) =
                                    insert_hb_set(&mut self.seen, seen_copy, charge, cbase)?;
                                self.cands_edge_bytes =
                                    self.cands_edge_bytes.saturating_add(path_bytes);
                                (_, cbase) = insert_hb_map(
                                    &mut self.cands,
                                    self.seq,
                                    (path, c, i, trie_node),
                                    charge,
                                    cbase,
                                )?;
                                let _ = push_heap(
                                    &mut self.heap,
                                    Reverse((c, len, self.seq)),
                                    charge,
                                    cbase,
                                )?;
                                self.seq += 1;
                            } else {
                                drop(path);
                            }
                        }
                        if i + 1 < cur_len {
                            let step_base = search
                                .retained_bytes()
                                .saturating_add(outer_bytes)
                                .saturating_add(self.retained_bytes())
                                .saturating_add(nodes_cap_bytes)
                                .saturating_add(set_bytes(&banned_edges))
                                .saturating_add(set_bytes(&banned_nodes));
                            let _ = insert_hb_set(&mut banned_nodes, spur_node, charge, step_base)?;
                            let edge = self.cur.as_ref().unwrap().0[i];
                            trie_node = self
                                .prefix
                                .child(trie_node, edge)
                                .expect("accepted path edge in prefix trie");
                        }
                        charge.resize(
                            search
                                .retained_bytes()
                                .saturating_add(outer_bytes)
                                .saturating_add(self.retained_bytes())
                                .saturating_add(nodes_cap_bytes)
                                .saturating_add(set_bytes(&banned_edges))
                                .saturating_add(set_bytes(&banned_nodes)),
                        )?;
                    }
                    drop(banned_edges);
                    drop(banned_nodes);
                    drop(nodes);
                }
                let Some(Reverse((_, _, id))) = self.heap.pop() else {
                    self.cur = None;
                    self.cur_edge_bytes = 0;
                    self.done = true;
                    charge.resize(
                        search
                            .retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(self.retained_bytes()),
                    )?;
                    return Ok(None);
                };
                let (next_edges, next_cost, next_dev_idx, next_dev_node) =
                    self.cands.remove(&id).unwrap();
                let moved = vec_bytes::<Edge>(next_edges.capacity());
                self.cands_edge_bytes = self.cands_edge_bytes.saturating_sub(moved);
                self.cur = None;
                self.cur_edge_bytes = 0;
                let base_with_next = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(self.retained_bytes())
                    .saturating_add(moved);
                let settled = self.prefix.insert_from(
                    ctx,
                    next_dev_node,
                    &next_edges[next_dev_idx..],
                    charge,
                    base_with_next,
                )?;
                self.cur_edge_bytes = moved;
                self.cur = Some((next_edges, next_cost, next_dev_idx, next_dev_node));
                charge.resize(settled)?;
            }
            let (cur_len, cur_cost) = {
                let (ref e, c, _, _) = *self.cur.as_ref().unwrap();
                (e.len(), c)
            };
            self.need_expand = true;
            let len_u32 = cur_len as u32;
            match &mut self.mode {
                YenMode::AllShortest { max_len, best } => {
                    if let Some(b) = *best
                        && cur_cost > b
                    {
                        self.done = true;
                        return Ok(None);
                    }
                    if len_u32 < self.min_len || len_u32 > *max_len {
                        continue;
                    }
                    if best.is_none() {
                        *best = Some(cur_cost);
                    }
                }
                YenMode::KShortest {
                    max_len,
                    emitted,
                    k,
                } => {
                    if len_u32 < self.min_len || len_u32 > *max_len {
                        continue;
                    }
                    *emitted += 1;
                    if *emitted >= *k {
                        self.done = true;
                    }
                }
            }
            let edges = if self.need_edges {
                let base_e = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(self.retained_bytes());
                charge.resize(base_e.saturating_add(vec_bytes::<Edge>(cur_len)))?;
                let mut out = Vec::with_capacity(cur_len);
                for (idx, edge) in self.cur.as_ref().unwrap().0.iter().enumerate() {
                    if idx.is_multiple_of(4096) {
                        ctx.check()?;
                    }
                    out.push(edge.map(real));
                }
                out
            } else {
                Vec::new()
            };
            search.paths_found += 1;
            return Ok(Some(Found {
                start: self.s,
                end: self.t,
                edges,
                len: cur_len,
                cost: cur_cost.hi,
            }));
        }
    }
}

/// Resumable DFS for `Algorithm::All`, supporting single, multiple or unbound endpoints
/// and optional nested edge patterns.
pub(super) struct AllPathsJob {
    forward: bool,
    root: u64,
    targets: Option<HbSet<u64>>,
    close: bool,
    max_len: u32,
    min_len: u32,
    pending_zero: bool,
    pending_push: Option<u64>,
    dist: Option<HbMap<u64, u32>>,
    on_path: HbSet<u64>,
    stack: Vec<(u64, std::sync::Arc<[Step]>, usize)>,
    edges: Vec<Edge>,
    pub(super) steps: u64,
    pub(super) poll_ticks: u64,
    done: bool,
}

impl AllPathsJob {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open(
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        root: u64,
        forward: bool,
        targets: Option<&[u64]>,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Self> {
        search.begin();
        let max_len = spec.max_len.unwrap_or(0);
        let min_len = spec.min_len;
        let mut target_set: Option<HbSet<u64>> = None;
        let mut base = search.retained_bytes().saturating_add(outer_bytes);
        if let Some(ts) = targets {
            let mut set = HbSet::default();
            for (i, &t) in ts.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    ctx.check()?;
                }
                (_, base) = insert_hb_set(&mut set, t, charge, base)?;
            }
            target_set = Some(set);
        }
        let close = target_set.as_ref().is_none_or(|ts| ts.contains(&root));
        let mut st = Self {
            forward,
            root,
            targets: target_set,
            close,
            max_len,
            min_len,
            pending_zero: min_len == 0 && close,
            pending_push: None,
            dist: None,
            on_path: HbSet::default(),
            stack: Vec::new(),
            edges: Vec::new(),
            steps: 0,
            poll_ticks: 0,
            done: false,
        };
        if max_len == 0 {
            st.done = !st.pending_zero;
            charge.resize(
                search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(st.retained_bytes()),
            )?;
            return Ok(st);
        }
        if let Some(ts) = targets {
            let mut d: HbMap<u64, u32> = HbMap::default();
            let mut frontier: Vec<u64> = Vec::new();
            let mut bfs_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(st.retained_bytes());
            for (i, &t) in ts.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    ctx.check()?;
                }
                (_, bfs_base) = insert_hb_map(&mut d, t, 0, charge, bfs_base)?;
                bfs_base = push_vec(&mut frontier, t, charge, bfs_base)?;
            }
            sort_dedup_u64_checked(&mut frontier, ctx)?;
            search.set_roots(
                spec,
                &frontier,
                charge,
                outer_bytes
                    .saturating_add(st.retained_bytes())
                    .saturating_add(map_bytes(&d))
                    .saturating_add(vec_bytes::<u64>(frontier.capacity())),
            )?;
            let mut level = 0u32;
            while !frontier.is_empty() && level < max_len {
                let d_bytes = map_bytes(&d);
                let frontier_bytes = vec_bytes::<u64>(frontier.capacity());
                let mut found = Vec::new();
                search.expand(
                    ctx,
                    spec,
                    &frontier,
                    !forward,
                    &mut found,
                    charge,
                    outer_bytes
                        .saturating_add(st.retained_bytes())
                        .saturating_add(d_bytes)
                        .saturating_add(frontier_bytes),
                )?;
                level += 1;
                let found_bytes = vec_bytes::<(u64, Step)>(found.capacity());
                let mut next = Vec::new();
                let mut added_nodes = 0u64;
                let mut loop_base = search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(st.retained_bytes())
                    .saturating_add(d_bytes)
                    .saturating_add(frontier_bytes)
                    .saturating_add(found_bytes);
                for (edge_idx, (_, step)) in found.into_iter().enumerate() {
                    if edge_idx.is_multiple_of(4096) {
                        ctx.check()?;
                    }
                    if !d.contains_key(&step.node) {
                        (_, loop_base) =
                            insert_hb_map(&mut d, step.node, level, charge, loop_base)?;
                        loop_base = push_vec(&mut next, step.node, charge, loop_base)?;
                        added_nodes += 1;
                        if added_nodes.is_multiple_of(1024) {
                            search.visit(spec, 1024)?;
                        }
                    }
                }
                let rem = added_nodes % 1024;
                if rem > 0 {
                    search.visit(spec, rem)?;
                }
                sort_checked_by_key(&mut next, ctx, |&y| y)?;
                frontier = next;
                charge.resize(
                    search
                        .retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(st.retained_bytes())
                        .saturating_add(map_bytes(&d))
                        .saturating_add(vec_bytes::<u64>(frontier.capacity())),
                )?;
            }
            drop(frontier);
            st.dist = Some(d);
            charge.resize(
                search
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(st.retained_bytes()),
            )?;
        }
        search.set_roots(
            spec,
            &[root],
            charge,
            outer_bytes.saturating_add(st.retained_bytes()),
        )?;
        let cur_base = search
            .retained_bytes()
            .saturating_add(outer_bytes)
            .saturating_add(st.retained_bytes());
        let _ = insert_hb_set(&mut st.on_path, root, charge, cur_base)?;
        let root_ns = search.neighbours(
            ctx,
            spec,
            root,
            forward,
            charge,
            outer_bytes.saturating_add(st.retained_bytes()),
        )?;
        let stack_base = search
            .retained_bytes()
            .saturating_add(outer_bytes)
            .saturating_add(st.retained_bytes());
        let _ = push_vec(&mut st.stack, (root, root_ns, 0), charge, stack_base)?;
        Ok(st)
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        let targets = self.targets.as_ref().map_or(0, set_bytes);
        let dist = self.dist.as_ref().map_or(0, map_bytes);
        let stack = vec_bytes::<(u64, std::sync::Arc<[Step]>, usize)>(self.stack.capacity());
        let on_path = set_bytes(&self.on_path);
        let edges = vec_bytes::<Edge>(self.edges.capacity());
        targets
            .saturating_add(dist)
            .saturating_add(stack)
            .saturating_add(on_path)
            .saturating_add(edges)
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        if self.done {
            return Ok(None);
        }
        if self.pending_zero {
            self.pending_zero = false;
            if self.max_len == 0 {
                self.done = true;
            }
            search.paths_found += 1;
            return Ok(Some(Found {
                start: self.root,
                end: self.root,
                edges: Vec::new(),
                len: 0,
                cost: 0.0,
            }));
        }
        if let Some(y) = self.pending_push.take() {
            let cur_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            let _ = insert_hb_set(&mut self.on_path, y, charge, cur_base)?;
            let ns = search.neighbours(
                ctx,
                spec,
                y,
                self.forward,
                charge,
                outer_bytes.saturating_add(self.retained_bytes()),
            )?;
            let stack_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            let _ = push_vec(&mut self.stack, (y, ns, 0), charge, stack_base)?;
        }
        let need_edges = spec.per_edge() || spec.weighted();
        while let Some(top) = self.stack.last_mut() {
            self.poll_ticks = self.poll_ticks.wrapping_add(1);
            if self.poll_ticks.is_multiple_of(1024) {
                #[cfg(any(test, feature = "failpoints"))]
                test_hooks::fire_traversal_poll();
                ctx.check()?;
            }
            let (x, ns, i) = (top.0, top.1.clone(), top.2);
            if i >= ns.len() {
                self.stack.pop();
                self.on_path.remove(&x);
                self.edges.pop();
                continue;
            }
            top.2 += 1;
            let st = ns[i];
            let y = st.node;
            let len = self.edges.len() as u32 + 1;
            let closing = self.close && y == self.root;
            if !closing && self.on_path.contains(&y) {
                continue;
            }
            if !closing
                && let Some(d) = &self.dist
                && d.get(&y).is_none_or(|&k| k > self.max_len - len)
            {
                continue;
            }
            self.steps += 1;
            if self.steps.is_multiple_of(1024) {
                search.visit(spec, 1024)?;
                ctx.check()?;
            }
            let e = Edge::oriented(x, y, st, self.forward);
            let edge_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            let _ = push_vec(&mut self.edges, e, charge, edge_base)?;
            let is_target = self.targets.as_ref().is_none_or(|ts| ts.contains(&y));
            let matched = (closing || is_target) && len >= self.min_len;
            let stop_branch = closing || len >= self.max_len;
            if matched {
                let plen = self.edges.len();
                let (ordered, cost) = if need_edges {
                    let ordered_bytes = vec_bytes::<Edge>(plen);
                    charge.resize(
                        search
                            .retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(self.retained_bytes())
                            .saturating_add(ordered_bytes),
                    )?;
                    let mut ordered = Vec::with_capacity(plen);
                    if self.forward {
                        for (idx, &edge) in self.edges.iter().enumerate() {
                            if idx.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            ordered.push(edge);
                        }
                    } else {
                        for (idx, &edge) in self.edges.iter().rev().enumerate() {
                            if idx.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            ordered.push(edge);
                        }
                    }
                    let cost = search.path_cost(
                        ctx,
                        spec,
                        &ordered,
                        charge,
                        outer_bytes
                            .saturating_add(self.retained_bytes())
                            .saturating_add(vec_bytes::<Edge>(ordered.capacity())),
                    )?;
                    (ordered, cost)
                } else {
                    (Vec::new(), plen as f64)
                };
                if stop_branch {
                    self.edges.pop();
                } else {
                    self.pending_push = Some(y);
                }
                let (start, end) = if self.forward {
                    (self.root, y)
                } else {
                    (y, self.root)
                };
                search.paths_found += 1;
                return Ok(Some(Found {
                    start,
                    end,
                    edges: ordered,
                    len: plen,
                    cost,
                }));
            }
            if stop_branch {
                self.edges.pop();
                continue;
            }
            let cur_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            let _ = insert_hb_set(&mut self.on_path, y, charge, cur_base)?;
            let child_ns = search.neighbours(
                ctx,
                spec,
                y,
                self.forward,
                charge,
                outer_bytes.saturating_add(self.retained_bytes()),
            )?;
            let stack_base = search
                .retained_bytes()
                .saturating_add(outer_bytes)
                .saturating_add(self.retained_bytes());
            let _ = push_vec(&mut self.stack, (y, child_ns, 0), charge, stack_base)?;
        }
        self.done = true;
        Ok(None)
    }
}

/// Active resumable search stream for one scheduled job.
pub(super) enum BoundedShortestState {
    Tree {
        parent: HbMap<(u64, u32), Parent>,
        order: Vec<(u64, u32)>,
        idx: usize,
    },
    ReverseWide {
        parent: HbMap<(u64, u32), Parent>,
        order: Vec<(u64, u32)>,
        bwd_dist: HbMap<u64, u32>,
        alternatives: ReverseAlternatives,
        ancestry: Option<ReverseAncestry<Option<super::super::ctx::RetainedCharge>>>,
        idx: usize,
        max_len: u32,
    },
}

/// Resumable job for length-bounded weighted `path:shortest` with an unbound end
/// (ROADMAP item 275): runs one Pareto-pruned search (and, for reverse wide weights with
/// multi-route nodes, re-solves only multi-route sources and sources whose reverse tree
/// path passes through one within the remaining length budget in source order pruned by
/// the reverse search's minimum edge distances) and emits each reached node's optimal path
/// within `max_len` on demand.
pub(super) struct BoundedShortestJob {
    root: u64,
    forward: bool,
    state: BoundedShortestState,
    pending_zero: bool,
    skip_virt: bool,
    need_edges: bool,
}

impl BoundedShortestJob {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open(
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        root: u64,
        forward: bool,
        max_len: u32,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Self> {
        search.begin();
        let state = match search.run_dijkstra_bounded(
            ctx,
            spec,
            root,
            forward,
            max_len,
            charge,
            outer_bytes,
        )? {
            BoundedTreeOutcome::Tree((order, parent)) => BoundedShortestState::Tree {
                parent,
                order,
                idx: 0,
            },
            BoundedTreeOutcome::ReverseWide {
                order,
                parent,
                bwd_dist,
                alternatives,
            } => BoundedShortestState::ReverseWide {
                parent,
                order,
                bwd_dist,
                alternatives,
                ancestry: None,
                idx: 0,
                max_len,
            },
        };
        let pending_zero = spec.min_len == 0;
        Ok(Self {
            root,
            forward,
            state,
            pending_zero,
            skip_virt: pending_zero,
            need_edges: spec.per_edge() || spec.weighted(),
        })
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        match &self.state {
            BoundedShortestState::Tree { parent, order, .. } => {
                map_bytes(parent).saturating_add(vec_bytes::<(u64, u32)>(order.capacity()))
            }
            BoundedShortestState::ReverseWide {
                parent,
                order,
                bwd_dist,
                alternatives,
                ..
            } => map_bytes(parent)
                .saturating_add(vec_bytes::<(u64, u32)>(order.capacity()))
                .saturating_add(map_bytes(bwd_dist))
                .saturating_add(alternatives.bytes),
        }
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        if self.pending_zero {
            self.pending_zero = false;
            search.paths_found += 1;
            return Ok(Some(Found {
                start: self.root,
                end: self.root,
                edges: Vec::new(),
                len: 0,
                cost: 0.0,
            }));
        }
        let job_outer = outer_bytes.saturating_add(self.retained_bytes());
        match &mut self.state {
            BoundedShortestState::Tree { parent, order, idx } => {
                while *idx < order.len() {
                    let (m, len) = order[*idx];
                    *idx += 1;
                    if self.skip_virt && m == VIRT {
                        continue;
                    }
                    let real = |x: u64| if x == VIRT { self.root } else { x };
                    let base = search.retained_bytes().saturating_add(job_outer);
                    charge.resize(base.saturating_add(vec_bytes::<Edge>(len as usize)))?;
                    let edges = reconstruct_bounded(ctx, self.root, self.forward, parent, m, len)?;
                    let cost = search.path_cost(
                        ctx,
                        spec,
                        &edges,
                        charge,
                        job_outer.saturating_add(vec_bytes::<Edge>(edges.capacity())),
                    )?;
                    let edges = if self.need_edges { edges } else { Vec::new() };
                    charge.resize(
                        search
                            .retained_bytes()
                            .saturating_add(job_outer)
                            .saturating_add(vec_bytes::<Edge>(edges.capacity())),
                    )?;
                    let other = real(m);
                    let (start, end) = if self.forward {
                        (self.root, other)
                    } else {
                        (other, self.root)
                    };
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start,
                        end,
                        edges,
                        len: len as usize,
                        cost,
                    }));
                }
                Ok(None)
            }
            BoundedShortestState::ReverseWide {
                parent,
                order,
                bwd_dist,
                alternatives,
                ancestry,
                idx,
                max_len,
            } => {
                while *idx < order.len() {
                    let (m, len) = order[*idx];
                    *idx += 1;
                    if self.skip_virt && m == VIRT {
                        continue;
                    }
                    let start = if m == VIRT { self.root } else { m };
                    let (edges, len) = if !alternatives.chain_has_multi(
                        ctx,
                        &mut ReverseHopTree {
                            parent,
                            dist: bwd_dist,
                            ancestry,
                            charge_index: &|bytes| ctx.retained_charge(bytes),
                        },
                        m,
                        len,
                        *max_len,
                    )? {
                        let base = search.retained_bytes().saturating_add(job_outer);
                        charge.resize(base.saturating_add(vec_bytes::<Edge>(len as usize)))?;
                        let edges = reconstruct_bounded(ctx, self.root, false, parent, m, len)?;
                        (edges, len as usize)
                    } else {
                        let to = if m == VIRT { VIRT } else { self.root };
                        let real = |x: u64| if x == VIRT { start } else { x };
                        let Some(mut edges) = search.run_dijkstra_pair_bounded_forward(
                            ctx,
                            spec,
                            start,
                            to,
                            start,
                            None,
                            None,
                            *max_len,
                            Cost::ZERO,
                            Some(bwd_dist),
                            charge,
                            job_outer,
                        )?
                        else {
                            continue;
                        };
                        for (i, edge) in edges.iter_mut().enumerate() {
                            if i.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            *edge = edge.map(real);
                        }
                        let len = edges.len();
                        (edges, len)
                    };
                    let cost = search.path_cost(
                        ctx,
                        spec,
                        &edges,
                        charge,
                        job_outer.saturating_add(vec_bytes::<Edge>(edges.capacity())),
                    )?;
                    let edges = if self.need_edges { edges } else { Vec::new() };
                    charge.resize(
                        search
                            .retained_bytes()
                            .saturating_add(job_outer)
                            .saturating_add(vec_bytes::<Edge>(edges.capacity())),
                    )?;
                    search.paths_found += 1;
                    return Ok(Some(Found {
                        start,
                        end: self.root,
                        edges,
                        len,
                        cost,
                    }));
                }
                Ok(None)
            }
        }
    }
}

pub(super) enum ActiveJob {
    None,
    One(Option<Found>),
    All(Box<AllPathsJob>),
    Tree(Box<TreeStreamJob>),
    BoundedShortest(Box<BoundedShortestJob>),
    BidiUnweighted(Box<BidiUnweightedJob>),
    BidiWeightedAll(Box<BidiWeightedAllJob>),
    Yen(Box<YenJob>),
}

impl ActiveJob {
    pub(super) fn retained_bytes(&self) -> u64 {
        match self {
            ActiveJob::None => 0,
            ActiveJob::One(f) => f
                .as_ref()
                .map_or(0, |p| vec_bytes::<Edge>(p.edges.capacity())),
            ActiveJob::All(st) => {
                (size_of::<AllPathsJob>() as u64).saturating_add(st.retained_bytes())
            }
            ActiveJob::Tree(st) => {
                (size_of::<TreeStreamJob>() as u64).saturating_add(st.retained_bytes())
            }
            ActiveJob::BoundedShortest(st) => {
                (size_of::<BoundedShortestJob>() as u64).saturating_add(st.retained_bytes())
            }
            ActiveJob::BidiUnweighted(st) => {
                (size_of::<BidiUnweightedJob>() as u64).saturating_add(st.retained_bytes())
            }
            ActiveJob::BidiWeightedAll(st) => {
                (size_of::<BidiWeightedAllJob>() as u64).saturating_add(st.retained_bytes())
            }
            ActiveJob::Yen(st) => (size_of::<YenJob>() as u64).saturating_add(st.retained_bytes()),
        }
    }

    pub(super) fn next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        search: &mut SearchContext,
        charge: &mut super::super::ctx::OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Found>> {
        match self {
            ActiveJob::None => Ok(None),
            ActiveJob::One(f) => Ok(f.take()),
            ActiveJob::All(st) => st.next_path(
                ctx,
                spec,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<AllPathsJob>() as u64),
            ),
            ActiveJob::Tree(st) => st.next_path(
                ctx,
                spec,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<TreeStreamJob>() as u64),
            ),
            ActiveJob::BoundedShortest(st) => st.next_path(
                ctx,
                spec,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<BoundedShortestJob>() as u64),
            ),
            ActiveJob::BidiUnweighted(st) => st.next_path(
                ctx,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<BidiUnweightedJob>() as u64),
            ),
            ActiveJob::BidiWeightedAll(st) => st.next_path(
                ctx,
                spec,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<BidiWeightedAllJob>() as u64),
            ),
            ActiveJob::Yen(st) => st.next_path(
                ctx,
                spec,
                search,
                charge,
                outer_bytes.saturating_add(size_of::<YenJob>() as u64),
            ),
        }
    }
}
