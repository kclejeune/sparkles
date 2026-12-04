//! Owned, `Send` streaming graph-reading context (`SearchContext`) and its
//! [`SearchBackend`] adapter delegating to [`super::bfs`], [`super::dijkstra`], and
//! [`super::bounded`].

use super::backend::{
    SearchBackend, degree_above_shared, filter_non_literal_predecessors, lookup_weight_shared,
    populate_lanes, spur_unbounded_core,
};
use super::bfs::{bfs_core, bidi_core};
use super::bounded::{
    dijkstra_bounded_core, dijkstra_pair_bounded_core, dijkstra_pair_bounded_forward_core,
};
use super::dijkstra::{
    BidiWeightedSearch, dijkstra_core, dijkstra_pair_all_core, dijkstra_pair_core,
};
use super::{
    Bans, BidiWeightedAllJob, BoundedTreeOutcome, ChargedPatternEdges, ChargedTree, Cost,
    DegreeCount, Direction, Edge, Found, HbMap, HbSet, PathSearchSpec, PrefixCost, Side, Step,
    TreePathIter, bad, degree_count, hb_growth_for_one, insert_hb_map, map_bytes, push_vec,
    scan_lane_charged, vec_bytes,
};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::ctx::{Ctx, OwnedCharge};
use sparkles_budget::sizes::vec_grown;

/// Owned, `Send` graph-reading engine shared across all streaming path-search jobs.
pub(super) struct SearchContext {
    dedup: bool,
    succ: Vec<Side>,
    pred: Vec<Side>,
    empty_steps: std::sync::Arc<[Step]>,
    pub(super) sinks: bool,
    degree: DegreeCount,
    pattern: ChargedPatternEdges,
    cache: HbMap<(u64, bool), std::sync::Arc<[Step]>>,
    cache_step_bytes: u64,
    pub(super) weights: HbMap<(u64, u64, u64), f64>,
    hubs: HbMap<u64, bool>,
    roots: Vec<u64>,
    pub(super) visited: u64,
    visited_total: u64,
    searches: u64,
    sweeps: u64,
    skipped_hubs: u64,
    pub(super) paths_found: u64,
}

pub(super) enum BidiWeightedOutcome {
    Empty,
    FallbackSingleSource,
    One(Found),
    Stream(Box<BidiWeightedAllJob>),
}

struct StreamBackend<'a, 's> {
    search: &'s mut SearchContext,
    ctx: &'a Ctx,
    spec: &'a PathSearchSpec,
}

impl SearchBackend for StreamBackend<'_, '_> {
    type Charge = OwnedCharge;
    type Steps = std::sync::Arc<[Step]>;
    const FINE_POLLS: bool = true;

    #[inline]
    fn ctx(&self) -> &Ctx {
        self.ctx
    }

    #[inline]
    fn spec(&self) -> &PathSearchSpec {
        self.spec
    }

    #[inline]
    fn has_hub_or_sink_filter(&self) -> bool {
        self.spec.max_degree.is_some() || self.search.sinks
    }

    #[inline]
    fn base_bytes(&self, outer_bytes: u64) -> u64 {
        self.search.retained_bytes().saturating_add(outer_bytes)
    }

    #[inline]
    fn set_roots(
        &mut self,
        roots: &[u64],
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<()> {
        self.search.set_roots(self.spec, roots, charge, outer_bytes)
    }

    #[inline]
    fn visit(&mut self, n: u64) -> Result<()> {
        self.search.visit(self.spec, n)
    }

    #[inline]
    fn expand(
        &mut self,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<()> {
        self.search.expand(
            self.ctx,
            self.spec,
            frontier,
            succ,
            out,
            charge,
            outer_bytes,
        )
    }

    #[inline]
    fn neighbours(
        &mut self,
        x: u64,
        succ: bool,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<std::sync::Arc<[Step]>> {
        self.search
            .neighbours(self.ctx, self.spec, x, succ, charge, outer_bytes)
    }

    #[inline]
    fn weight(&mut self, e: &Edge, charge: &mut OwnedCharge, outer_bytes: u64) -> Result<f64> {
        self.search
            .weight(self.ctx, self.spec, e, charge, outer_bytes)
    }

    #[inline]
    fn path_cost(
        &mut self,
        edges: &[Edge],
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<f64> {
        self.search
            .path_cost(self.ctx, self.spec, edges, charge, outer_bytes)
    }

    #[inline]
    fn is_passable_mid(
        &mut self,
        y: u64,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<bool> {
        Ok(!(self.search.sink(self.ctx, y, true)
            || self
                .search
                .blocked(self.ctx, self.spec, y, charge, outer_bytes)?))
    }
}

impl SearchContext {
    pub(super) fn open(
        ctx: &Ctx,
        spec: &PathSearchSpec,
        pattern: ChargedPatternEdges,
        charge: &mut OwnedCharge,
    ) -> Result<Self> {
        let side_len: usize = match (&spec.edge_pattern, &spec.predicates) {
            (Some(_), _) | (None, None) => usize::from(spec.direction == Direction::Both) + 1,
            (None, Some(ps)) => ps
                .iter()
                .zip(&spec.directions)
                .map(|(_, &d)| usize::from(d == Direction::Both) + 1)
                .sum(),
        };
        let empty_arc_bytes = (2 * size_of::<usize>()) as u64;
        let side_bytes = vec_bytes::<Side>(side_len).saturating_mul(2);
        charge.resize(
            pattern
                .retained_bytes()
                .saturating_add(side_bytes)
                .saturating_add(empty_arc_bytes),
        )?;
        let mut succ = Vec::with_capacity(side_len);
        let mut pred = Vec::with_capacity(side_len);
        let empty_steps: std::sync::Arc<[Step]> = std::sync::Arc::from([]);
        let sinks = populate_lanes(ctx, spec, &mut succ, &mut pred, true)?;
        let degree = match spec.max_degree {
            None => DegreeCount::Scan,
            Some(_) => degree_count(ctx, &spec.graph)?,
        };
        let search = Self {
            dedup: spec.graph.multi(),
            succ,
            pred,
            empty_steps,
            sinks,
            degree,
            pattern,
            cache: HbMap::default(),
            cache_step_bytes: 0,
            weights: HbMap::default(),
            hubs: HbMap::default(),
            roots: Vec::new(),
            visited: 0,
            visited_total: 0,
            searches: 0,
            sweeps: 0,
            skipped_hubs: 0,
            paths_found: 0,
        };
        charge.resize(search.retained_bytes())?;
        Ok(search)
    }

    pub(super) fn retained_bytes(&self) -> u64 {
        let lanes = vec_bytes::<Side>(self.succ.capacity())
            .saturating_add(vec_bytes::<Side>(self.pred.capacity()))
            .saturating_add((2 * size_of::<usize>()) as u64);
        let cache = self.cache_step_bytes.saturating_add(map_bytes(&self.cache));
        let hubs = map_bytes(&self.hubs);
        let weights = map_bytes(&self.weights);
        self.pattern
            .retained_bytes()
            .saturating_add(lanes)
            .saturating_add(cache)
            .saturating_add(hubs)
            .saturating_add(weights)
            .saturating_add(vec_bytes::<u64>(self.roots.capacity()))
    }

    pub(super) fn begin(&mut self) {
        self.visited = 0;
        self.searches += 1;
    }

    pub(super) fn visit(&mut self, spec: &PathSearchSpec, n: u64) -> Result<()> {
        let v = self.visited + n;
        self.visited = v;
        self.visited_total += n;
        if v > spec.max_visited {
            return Err(bad(format!(
                "a search visited more than {} nodes; raise path:maxVisited, lower path:maxLength or add predicates",
                spec.max_visited
            )));
        }
        Ok(())
    }

    pub(super) fn set_roots(
        &mut self,
        spec: &PathSearchSpec,
        roots: &[u64],
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<()> {
        if spec.max_degree.is_some() || self.sinks {
            if roots.len() > self.roots.capacity() {
                let add = vec_bytes::<u64>(roots.len());
                charge.resize(
                    outer_bytes
                        .saturating_add(self.retained_bytes())
                        .saturating_add(add),
                )?;
            }
            self.roots.clear();
            self.roots.reserve_exact(roots.len());
            self.roots.extend_from_slice(roots);
            charge.resize(outer_bytes.saturating_add(self.retained_bytes()))?;
        }
        Ok(())
    }

    fn sink(&self, ctx: &Ctx, x: u64, succ: bool) -> bool {
        self.sinks
            && ctx.snap.term_kind(Id(x)) == crate::store::TermKind::Literal
            && (succ || !self.roots.contains(&x))
    }

    fn blocked(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        x: u64,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<bool> {
        if spec.max_degree.is_none() || self.roots.contains(&x) {
            return Ok(false);
        }
        let Some(limit) = spec.max_degree else {
            return Ok(false);
        };
        if let Some(&h) = self.hubs.get(&x) {
            return Ok(h);
        }
        let pattern = &self.pattern;
        let h = degree_above_shared(
            ctx,
            spec,
            self.degree,
            self.dedup,
            &self.succ,
            &mut self.sweeps,
            |s, node| {
                let map = if s.lane.subject_side {
                    &pattern.by_start
                } else {
                    &pattern.by_end
                };
                let ns = map.get(&node).map_or(&[][..], Vec::as_slice);
                let n = ns.len() as u64;
                if s.skip_self && ns.binary_search(&node).is_ok() {
                    n - 1
                } else {
                    n
                }
            },
            x,
            limit,
            true,
        )?;
        let base = outer_bytes.saturating_add(self.retained_bytes());
        let _ = insert_hb_map(&mut self.hubs, x, h, charge, base)?;
        Ok(h)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn expand(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<()> {
        if spec.max_degree.is_none() && !self.sinks {
            return self.expand_all(ctx, spec, frontier, succ, out, charge, outer_bytes);
        }
        let mut kept: Option<Vec<u64>> = None;
        let mut filtered_bytes = 0u64;
        for (i, &x) in frontier.iter().enumerate() {
            if i.is_multiple_of(4096) {
                ctx.check()?;
            }
            let skip = if self.sink(ctx, x, succ) {
                true
            } else if self.blocked(
                ctx,
                spec,
                x,
                charge,
                outer_bytes.saturating_add(filtered_bytes),
            )? {
                self.skipped_hubs += 1;
                true
            } else {
                false
            };
            if skip && kept.is_none() {
                filtered_bytes = vec_bytes::<u64>(i);
                charge.resize(
                    self.retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(filtered_bytes),
                )?;
                let mut filtered = Vec::with_capacity(i);
                filtered.extend_from_slice(&frontier[..i]);
                kept = Some(filtered);
            } else if !skip && let Some(filtered) = &mut kept {
                if filtered.len() == filtered.capacity() {
                    let next = vec_grown(filtered.capacity(), filtered.len(), 1, size_of::<u64>());
                    let next_bytes = vec_bytes::<u64>(next);
                    charge.resize(
                        self.retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(filtered_bytes)
                            .saturating_add(next_bytes),
                    )?;
                    filtered.push(x);
                    filtered_bytes = vec_bytes::<u64>(filtered.capacity());
                    charge.resize(
                        self.retained_bytes()
                            .saturating_add(outer_bytes)
                            .saturating_add(filtered_bytes),
                    )?;
                } else {
                    filtered.push(x);
                }
            }
        }
        let res = match &kept {
            None => self.expand_all(ctx, spec, frontier, succ, out, charge, outer_bytes),
            Some(k) => {
                let k_bytes = vec_bytes::<u64>(k.capacity());
                self.expand_all(
                    ctx,
                    spec,
                    k,
                    succ,
                    out,
                    charge,
                    outer_bytes.saturating_add(k_bytes),
                )
            }
        };
        drop(kept);
        if res.is_ok() {
            charge.resize(
                self.retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(vec_bytes::<(u64, Step)>(out.capacity())),
            )?;
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_all(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<()> {
        if frontier.is_empty() {
            return Ok(());
        }
        let base = outer_bytes.saturating_add(self.retained_bytes());
        let dedup = self.dedup;
        let sides = if succ { &self.succ } else { &self.pred };
        for s in sides {
            let start = out.len();
            if s.lane.pattern {
                let map = if s.lane.subject_side {
                    &self.pattern.by_start
                } else {
                    &self.pattern.by_end
                };
                let mut scanned = 0usize;
                let mut cur_base = base.saturating_add(vec_bytes::<(u64, Step)>(out.capacity()));
                for &x in frontier {
                    for &node in map.get(&x).map_or(&[][..], Vec::as_slice) {
                        scanned += 1;
                        if scanned.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        if !(s.skip_self && node == x) {
                            cur_base = push_vec(
                                out,
                                (
                                    x,
                                    Step {
                                        node,
                                        p: 0,
                                        rev: s.rev,
                                    },
                                ),
                                charge,
                                cur_base,
                            )?;
                        }
                    }
                }
            } else {
                scan_lane_charged(
                    dedup,
                    &mut self.sweeps,
                    ctx,
                    spec,
                    &s.lane,
                    frontier,
                    s.rev,
                    s.skip_self,
                    out,
                    usize::MAX,
                    Some((charge, base)),
                )?;
            }
            if !succ && (s.lane.pattern || s.lane.subject_side) {
                filter_non_literal_predecessors(ctx, out, start, true)?;
            }
        }
        ctx.check()
    }

    pub(super) fn neighbours(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        x: u64,
        succ: bool,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<std::sync::Arc<[Step]>> {
        if self.sink(ctx, x, succ) {
            return Ok(self.empty_steps.clone());
        }
        if self.blocked(ctx, spec, x, charge, outer_bytes)? {
            self.skipped_hubs += 1;
            return Ok(self.empty_steps.clone());
        }
        if let Some(n) = self.cache.get(&(x, succ)) {
            return Ok(n.clone());
        }
        let mut out = Vec::new();
        self.expand_all(ctx, spec, &[x], succ, &mut out, charge, outer_bytes)?;
        let out_bytes = vec_bytes::<(u64, Step)>(out.capacity());
        if out.is_empty() {
            let steps = self.empty_steps.clone();
            let base = outer_bytes
                .saturating_add(self.retained_bytes())
                .saturating_add(out_bytes);
            let _ = insert_hb_map(&mut self.cache, (x, succ), steps.clone(), charge, base)?;
            drop(out);
            charge.resize(outer_bytes.saturating_add(self.retained_bytes()))?;
            return Ok(steps);
        }
        let added = vec_bytes::<Step>(out.len()).saturating_add((2 * size_of::<usize>()) as u64);
        let growth = hb_growth_for_one::<((u64, bool), std::sync::Arc<[Step]>)>(
            self.cache.len(),
            self.cache.capacity(),
            map_bytes(&self.cache),
        );
        charge.resize(
            outer_bytes
                .saturating_add(self.retained_bytes())
                .saturating_add(out_bytes)
                .saturating_add(added)
                .saturating_add(growth),
        )?;
        let steps: std::sync::Arc<[Step]> = out.into_iter().map(|(_, s)| s).collect();
        self.cache_step_bytes = self.cache_step_bytes.saturating_add(added);
        self.cache.insert((x, succ), steps.clone());
        charge.resize(outer_bytes.saturating_add(self.retained_bytes()))?;
        Ok(steps)
    }

    pub(super) fn weight(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        e: &Edge,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<f64> {
        if let Some(w) = spec.fixed_weight() {
            return Ok(w);
        }
        let key = e.triple();
        if let Some(&x) = self.weights.get(&key) {
            return Ok(x);
        }
        let x = lookup_weight_charged(ctx, spec, spec.weight.flatten(), key)?;
        let w_base = outer_bytes.saturating_add(self.retained_bytes());
        let _ = insert_hb_map(&mut self.weights, key, x, charge, w_base)?;
        Ok(x)
    }

    pub(super) fn exact_cost(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        edges: &[Edge],
        real: impl Fn(u64) -> u64,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Cost> {
        if !spec.weighted() {
            return Ok(Cost::of(edges.len() as f64));
        }
        let mut sum = Cost::ZERO;
        for (idx, e) in edges.iter().enumerate() {
            if idx.is_multiple_of(4096) {
                ctx.check()?;
            }
            let w = self.weight(ctx, spec, &e.map(&real), charge, outer_bytes)?;
            sum = sum.add(Cost::of(w));
        }
        Ok(sum)
    }

    pub(super) fn path_cost(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        edges: &[Edge],
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<f64> {
        Ok(self
            .exact_cost(ctx, spec, edges, |x| x, charge, outer_bytes)?
            .hi)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_bfs(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        root: u64,
        forward: bool,
        targets: Option<&[u64]>,
        all: bool,
        close: bool,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<ChargedTree> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        bfs_core(
            &mut backend,
            root,
            forward,
            targets.map(|ts| ts.iter().copied()),
            all,
            close,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_bidi(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        s: u64,
        tt: u64,
        virt: u64,
        all: bool,
        bans: Option<&Bans<'_, HbSet<u64>, HbSet<Edge>>>,
        max: Option<u32>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<(ChargedTree, ChargedTree, Vec<u64>)>> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        bidi_core(
            &mut backend,
            s,
            tt,
            virt,
            all,
            bans,
            max,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        root: u64,
        forward: bool,
        targets: Option<&[u64]>,
        all: bool,
        close: bool,
        banned_nodes: Option<&HbSet<u64>>,
        banned_edges: Option<&HbSet<Edge>>,
        virt: u64,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<(ChargedTree, HbMap<u64, Cost>)> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        dijkstra_core(
            &mut backend,
            root,
            forward,
            targets.map(|ts| ts.iter().copied()),
            all,
            close,
            banned_nodes,
            banned_edges,
            virt,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra_pair(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        s: u64,
        t: u64,
        banned_nodes: Option<&HbSet<u64>>,
        banned_edges: Option<&HbSet<Edge>>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<(Vec<Edge>, f64)>> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        dijkstra_pair_core(
            &mut backend,
            s,
            t,
            banned_nodes,
            banned_edges,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra_pair_all(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        s: u64,
        t: u64,
        all: bool,
        need_edges: bool,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<BidiWeightedOutcome> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        match dijkstra_pair_all_core(&mut backend, s, t, all, charge, outer_bytes)? {
            BidiWeightedSearch::Empty => Ok(BidiWeightedOutcome::Empty),
            BidiWeightedSearch::FallbackSingleSource => {
                Ok(BidiWeightedOutcome::FallbackSingleSource)
            }
            BidiWeightedSearch::One(p) => {
                let cost = self.path_cost(
                    ctx,
                    spec,
                    &p,
                    charge,
                    outer_bytes.saturating_add(vec_bytes::<Edge>(p.capacity())),
                )?;
                let len = p.len();
                let edges = if need_edges { p } else { Vec::new() };
                charge.resize(
                    self.retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(vec_bytes::<Edge>(edges.capacity())),
                )?;
                self.paths_found += 1;
                Ok(BidiWeightedOutcome::One(Found {
                    start: s,
                    end: t,
                    edges,
                    len,
                    cost,
                }))
            }
            BidiWeightedSearch::All {
                tt,
                trees,
                dist,
                tops,
                at_end_matches,
                joins,
            } => {
                let mut rbase = self
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(trees[0].retained_bytes())
                    .saturating_add(trees[1].retained_bytes())
                    .saturating_add(map_bytes(&dist[0]))
                    .saturating_add(map_bytes(&dist[1]))
                    .saturating_add(vec_bytes::<(Edge, Cost)>(joins.capacity()));
                charge.resize(rbase)?;
                let (rank0, next_rbase) = trees[0].build_ranks(ctx, charge, rbase)?;
                rbase = next_rbase;
                let (rank1, _) = trees[1].build_ranks(ctx, charge, rbase)?;
                let mut job = BidiWeightedAllJob {
                    s,
                    t,
                    tt,
                    trees,
                    dist,
                    ranks: [rank0, rank1],
                    top0: tops[0],
                    joins,
                    join_idx: 0,
                    need_edges,
                    at_end_iter: None,
                    front_iter: None,
                    cur_front: None,
                    back_iter: None,
                    skip_joins: false,
                };
                let job_base = self
                    .retained_bytes()
                    .saturating_add(outer_bytes)
                    .saturating_add(job.retained_bytes());
                if at_end_matches {
                    job.at_end_iter = TreePathIter::open(
                        &job.trees[0],
                        tt,
                        true,
                        Some(&job.ranks[0]),
                        charge,
                        job_base,
                    )?;
                    // If `tt` lies in `region(0)`, every non-empty backward half ends at `tt`
                    // (in `region(0)`), so no join edge can produce a valid backward half.
                    job.skip_joins = true;
                }
                charge.resize(
                    self.retained_bytes()
                        .saturating_add(outer_bytes)
                        .saturating_add(job.retained_bytes())
                        .saturating_add(size_of::<BidiWeightedAllJob>() as u64),
                )?;
                Ok(BidiWeightedOutcome::Stream(Box::new(job)))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra_bounded(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        root: u64,
        forward: bool,
        max_len: u32,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<BoundedTreeOutcome> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        dijkstra_bounded_core(&mut backend, root, forward, max_len, charge, outer_bytes)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra_pair_bounded(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: Option<&HbSet<u64>>,
        banned_edges: Option<&HbSet<Edge>>,
        max_len: u32,
        prefix: PrefixCost,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Vec<Edge>>> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        dijkstra_pair_bounded_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            prefix,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_dijkstra_pair_bounded_forward(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: Option<&HbSet<u64>>,
        banned_edges: Option<&HbSet<Edge>>,
        max_len: u32,
        init_cost: Cost,
        bwd_dist: Option<&HbMap<u64, u32>>,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<Vec<Edge>>> {
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        dijkstra_pair_bounded_forward_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            init_cost,
            bwd_dist,
            charge,
            outer_bytes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_spur(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: &HbSet<u64>,
        banned_edges: &HbSet<Edge>,
        budget: Option<u32>,
        prefix: PrefixCost,
        charge: &mut OwnedCharge,
        outer_bytes: u64,
    ) -> Result<Option<(Vec<Edge>, f64)>> {
        if spec.weighted()
            && let Some(max) = budget
        {
            return Ok(self
                .run_dijkstra_pair_bounded(
                    ctx,
                    spec,
                    from,
                    to,
                    virt,
                    Some(banned_nodes),
                    Some(banned_edges),
                    max,
                    prefix,
                    charge,
                    outer_bytes,
                )?
                .map(|p| (p, 0.0)));
        }
        let mut backend = StreamBackend {
            search: self,
            ctx,
            spec,
        };
        spur_unbounded_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            budget,
            charge,
            outer_bytes,
        )
    }

    pub(super) fn counters(
        &self,
        spec: &PathSearchSpec,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut c = serde_json::Map::new();
        c.insert("searches".into(), self.searches.into());
        c.insert("visited".into(), self.visited_total.into());
        c.insert("paths".into(), self.paths_found.into());
        if self.sweeps > 0 {
            c.insert("sweeps".into(), self.sweeps.into());
        }
        if spec.max_degree.is_some() {
            c.insert("skippedHubs".into(), self.skipped_hubs.into());
        }
        c
    }
}

pub(super) fn lookup_weight_charged(
    ctx: &Ctx,
    spec: &PathSearchSpec,
    w: Option<u64>,
    triple: (u64, u64, u64),
) -> Result<f64> {
    lookup_weight_shared(ctx, spec, w, triple, false)
}
