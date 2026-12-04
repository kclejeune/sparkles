//! Eager/batch path-search engine (`Engine<'a>`) and `pub fn run(...)` entrypoint
//! (used for `path:limit` searches and direct callers). Delegates BFS, Dijkstra, and
//! length-bounded Dijkstra cores to [`super::bfs`], [`super::dijkstra`], and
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
use super::jobs::YenPrefixTrie;
use super::{
    Algorithm, Bans, BoundedTreeOutcome, Budget, ChargedTree, Cost, DegreeCount, Edge, Found,
    HUB_BYTES, HbMap, Lane, NODE_BYTES, Neighbours, NoopCharge, PathSearchSpec, PatternEdges,
    PrefixCost, RANK_BYTES, ReverseHopTree, STEP_BYTES, Side, SpurPath, Step, VIRT, bad,
    degree_count, join_halves, push_vec, reconstruct_bounded, scan_lane_charged, scan_lane_eager,
    vec_bytes,
};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::plan::PathEnd;
use crate::sparql::table::{Table, VarId};
use crate::sparql::value::Value;
use oxrdf::Term;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::rc::Rc;

/// The state of one eager call: index access, caches, budgets and counters.
pub(super) struct Engine<'a> {
    ctx: &'a Ctx,
    spec: &'a PathSearchSpec,
    dedup: bool,
    /// the lanes of a node's successors and of its predecessors
    succ: Vec<Side>,
    pred: Vec<Side>,
    pattern: PatternEdges,
    cache: RefCell<Neighbours>,
    weights: RefCell<FxHashMap<(u64, u64, u64), f64>>,
    pub(super) charge: Charge<'a>,
    /// nodes visited by the current search, and by all of them
    visited: Cell<u64>,
    visited_total: Cell<u64>,
    searches: Cell<u64>,
    sweeps: Cell<u64>,
    /// paths the call may still return
    left: Cell<usize>,
    /// with `path:maxDegree`: whether each node checked is a hub
    hubs: RefCell<FxHashMap<u64, bool>>,
    /// the roots of the current search, which are expanded even when they are hubs
    roots: RefCell<Vec<u64>>,
    /// expansions of a hub that were skipped
    skipped_hubs: Cell<u64>,
    /// how a node's degree is counted in this call's view
    degree: DegreeCount,
    /// some lane could leave a literal, which F07 §4.1 forbids
    sinks: bool,
}

/// Zero-cost backend adapter for eager unbounded searches (memory charged per visit and
/// per cache entry on `Engine.charge`, zero overhead on `NoopCharge`).
struct EngineUnboundedBackend<'a, 'e>(&'e Engine<'a>);

impl SearchBackend for EngineUnboundedBackend<'_, '_> {
    type Charge = NoopCharge;
    type Steps = Rc<[Step]>;
    const FINE_POLLS: bool = false;

    #[inline]
    fn ctx(&self) -> &Ctx {
        self.0.ctx
    }

    #[inline]
    fn spec(&self) -> &PathSearchSpec {
        self.0.spec
    }

    #[inline]
    fn has_hub_or_sink_filter(&self) -> bool {
        self.0.spec.max_degree.is_some() || self.0.sinks
    }

    #[inline]
    fn base_bytes(&self, _outer_bytes: u64) -> u64 {
        0
    }

    #[inline]
    fn set_roots(&mut self, roots: &[u64], _charge: &mut NoopCharge, _outer: u64) -> Result<()> {
        self.0.set_roots(roots);
        Ok(())
    }

    #[inline]
    fn visit(&mut self, n: u64) -> Result<()> {
        self.0.visit(n)
    }

    #[inline]
    fn expand(
        &mut self,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        _charge: &mut NoopCharge,
        _outer: u64,
    ) -> Result<()> {
        self.0.expand(frontier, succ, out)
    }

    #[inline]
    fn neighbours(
        &mut self,
        x: u64,
        succ: bool,
        _charge: &mut NoopCharge,
        _outer: u64,
    ) -> Result<Rc<[Step]>> {
        self.0.neighbours(x, succ)
    }

    #[inline]
    fn weight(&mut self, e: &Edge, _charge: &mut NoopCharge, _outer: u64) -> Result<f64> {
        self.0.weight(e)
    }

    #[inline]
    fn path_cost(&mut self, edges: &[Edge], _charge: &mut NoopCharge, _outer: u64) -> Result<f64> {
        self.0.path_cost(edges)
    }

    #[inline]
    fn is_passable_mid(&mut self, y: u64, _charge: &mut NoopCharge, _outer: u64) -> Result<bool> {
        Ok(!(self.0.sink(y, true) || self.0.blocked(y)?))
    }

    #[inline]
    fn on_meet_edge(&mut self) -> Result<()> {
        self.0.charge.add(STEP_BYTES)
    }
}

/// Zero-cost backend adapter for eager length-bounded Pareto searches whose working set
/// is pre-admitted on a search-scoped `Charge<'a>`.
struct EngineChargedBackend<'a, 'e>(&'e Engine<'a>);

impl<'a> SearchBackend for EngineChargedBackend<'a, '_> {
    type Charge = Charge<'a>;
    type Steps = Rc<[Step]>;
    const FINE_POLLS: bool = true;

    #[inline]
    fn ctx(&self) -> &Ctx {
        self.0.ctx
    }

    #[inline]
    fn spec(&self) -> &PathSearchSpec {
        self.0.spec
    }

    #[inline]
    fn has_hub_or_sink_filter(&self) -> bool {
        self.0.spec.max_degree.is_some() || self.0.sinks
    }

    #[inline]
    fn base_bytes(&self, outer_bytes: u64) -> u64 {
        outer_bytes
    }

    #[inline]
    fn set_roots(&mut self, roots: &[u64], _charge: &mut Charge<'a>, _outer: u64) -> Result<()> {
        self.0.set_roots(roots);
        Ok(())
    }

    #[inline]
    fn visit(&mut self, n: u64) -> Result<()> {
        self.0.visit_count(n)
    }

    #[inline]
    fn expand(
        &mut self,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        charge: &mut Charge<'a>,
        outer_bytes: u64,
    ) -> Result<()> {
        for &x in frontier {
            self.0
                .expand_one_charged(x, succ, out, charge, outer_bytes)?;
        }
        Ok(())
    }

    #[inline]
    fn neighbours(
        &mut self,
        x: u64,
        succ: bool,
        charge: &mut Charge<'a>,
        outer_bytes: u64,
    ) -> Result<Rc<[Step]>> {
        self.0.neighbours_charged(x, succ, charge, outer_bytes)
    }

    #[inline]
    fn weight(&mut self, e: &Edge, _charge: &mut Charge<'a>, _outer: u64) -> Result<f64> {
        self.0.weight(e)
    }

    #[inline]
    fn path_cost(&mut self, edges: &[Edge], _charge: &mut Charge<'a>, _outer: u64) -> Result<f64> {
        self.0.path_cost(edges)
    }

    #[inline]
    fn is_passable_mid(&mut self, y: u64, _charge: &mut Charge<'a>, _outer: u64) -> Result<bool> {
        Ok(!(self.0.sink(y, true) || self.0.blocked(y)?))
    }
}

impl<'a> Engine<'a> {
    pub(super) fn new(
        ctx: &'a Ctx,
        spec: &'a PathSearchSpec,
        edges: Option<&Table>,
    ) -> Result<Engine<'a>> {
        let (mut succ, mut pred) = (Vec::new(), Vec::new());
        let sinks = populate_lanes(ctx, spec, &mut succ, &mut pred, false)?;
        let pattern = match (edges, spec.edge_pattern) {
            (Some(t), Some(vars)) => PatternEdges::of(t, vars),
            _ => PatternEdges::default(),
        };
        let degree = match spec.max_degree {
            None => DegreeCount::Scan,
            Some(_) => degree_count(ctx, &spec.graph)?,
        };
        Ok(Engine {
            ctx,
            spec,
            dedup: spec.graph.multi(),
            succ,
            pred,
            pattern,
            cache: Default::default(),
            weights: Default::default(),
            charge: ctx.charge(0)?,
            visited: Cell::new(0),
            visited_total: Cell::new(0),
            searches: Cell::new(0),
            sweeps: Cell::new(0),
            left: Cell::new(spec.limit.unwrap_or(usize::MAX)),
            hubs: Default::default(),
            roots: Default::default(),
            skipped_hubs: Cell::new(0),
            degree,
            sinks,
        })
    }

    fn set_roots(&self, roots: &[u64]) {
        if self.spec.max_degree.is_some() || self.sinks {
            let mut r = self.roots.borrow_mut();
            r.clear();
            r.extend_from_slice(roots);
        }
    }

    fn sink(&self, x: u64, succ: bool) -> bool {
        self.sinks
            && self.ctx.snap.term_kind(Id(x)) == crate::store::TermKind::Literal
            && (succ || !self.roots.borrow().contains(&x))
    }

    fn blocked(&self, x: u64) -> Result<bool> {
        if self.spec.max_degree.is_none() || self.roots.borrow().contains(&x) {
            return Ok(false);
        }
        self.is_hub(x)
    }

    fn is_hub(&self, x: u64) -> Result<bool> {
        let Some(limit) = self.spec.max_degree else {
            return Ok(false);
        };
        if let Some(&h) = self.hubs.borrow().get(&x) {
            return Ok(h);
        }
        let mut sweeps = self.sweeps.get();
        let h = degree_above_shared(
            self.ctx,
            self.spec,
            self.degree,
            self.dedup,
            &self.succ,
            &mut sweeps,
            |s, node| self.pattern_degree(s, node),
            x,
            limit,
            false,
        )?;
        self.sweeps.set(sweeps);
        self.charge.add(HUB_BYTES)?;
        self.hubs.borrow_mut().insert(x, h);
        Ok(h)
    }

    fn pattern_degree(&self, s: &Side, x: u64) -> u64 {
        let map = if s.lane.subject_side {
            &self.pattern.by_start
        } else {
            &self.pattern.by_end
        };
        let ns = map.get(&x).map_or(&[][..], Vec::as_slice);
        let n = ns.len() as u64;
        if s.skip_self && ns.binary_search(&x).is_ok() {
            n - 1
        } else {
            n
        }
    }

    fn begin(&self) {
        self.visited.set(0);
        self.searches.set(self.searches.get() + 1);
    }

    fn prune_ranks(
        &self,
        tree: &ChargedTree,
        has_cost: bool,
        all: bool,
    ) -> Result<Option<HbMap<u64, u32>>> {
        if !(has_cost && all) {
            return Ok(None);
        }
        self.charge.add(tree.order.len() as u64 * RANK_BYTES)?;
        Ok(Some(tree.ranks()))
    }

    fn visit(&self, n: u64) -> Result<()> {
        self.visit_count(n)?;
        self.charge.add(n * NODE_BYTES)
    }

    fn visit_count(&self, n: u64) -> Result<()> {
        let v = self.visited.get() + n;
        self.visited.set(v);
        self.visited_total.set(self.visited_total.get() + n);
        if v > self.spec.max_visited {
            return Err(bad(format!(
                "a search visited more than {} nodes; raise path:maxVisited, lower path:maxLength or add predicates",
                self.spec.max_visited
            )));
        }
        Ok(())
    }

    fn expand(&self, frontier: &[u64], succ: bool, out: &mut Vec<(u64, Step)>) -> Result<()> {
        if self.spec.max_degree.is_none() && !self.sinks {
            return self.expand_all(frontier, succ, out);
        }
        let mut kept: Option<Vec<u64>> = None;
        for (i, &x) in frontier.iter().enumerate() {
            let skip = if self.sink(x, succ) {
                true
            } else if self.blocked(x)? {
                self.skipped_hubs.set(self.skipped_hubs.get() + 1);
                true
            } else {
                false
            };
            if skip {
                kept.get_or_insert_with(|| frontier[..i].to_vec());
            } else if let Some(k) = &mut kept {
                k.push(x);
            }
        }
        match kept {
            None => self.expand_all(frontier, succ, out),
            Some(k) => self.expand_all(&k, succ, out),
        }
    }

    fn expand_all(&self, frontier: &[u64], succ: bool, out: &mut Vec<(u64, Step)>) -> Result<()> {
        if frontier.is_empty() {
            return Ok(());
        }
        let sides = if succ { &self.succ } else { &self.pred };
        let mut sweeps = self.sweeps.get();
        for s in sides {
            let start = out.len();
            if s.lane.pattern {
                self.pattern_lane(&s.lane, frontier, s.rev, s.skip_self, out);
            } else {
                scan_lane_eager(
                    self.dedup,
                    &mut sweeps,
                    self.ctx,
                    self.spec,
                    &s.lane,
                    frontier,
                    s.rev,
                    s.skip_self,
                    out,
                    usize::MAX,
                )?;
            }
            if !succ && (s.lane.pattern || s.lane.subject_side) {
                filter_non_literal_predecessors(self.ctx, out, start, false)?;
            }
        }
        self.sweeps.set(sweeps);
        self.ctx.check()
    }

    fn expand_one_charged(
        &self,
        x: u64,
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        work: &mut Charge<'a>,
        outer_bytes: u64,
    ) -> Result<()> {
        if self.spec.max_degree.is_some() || self.sinks {
            if self.sink(x, succ) {
                return Ok(());
            }
            if self.blocked(x)? {
                self.skipped_hubs.set(self.skipped_hubs.get() + 1);
                return Ok(());
            }
        }
        self.expand_one_all_charged(x, succ, out, work, outer_bytes)
    }

    fn expand_one_all_charged(
        &self,
        x: u64,
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        work: &mut Charge<'a>,
        outer_bytes: u64,
    ) -> Result<()> {
        let sides = if succ { &self.succ } else { &self.pred };
        let mut sweeps = self.sweeps.get();
        for s in sides {
            let start = out.len();
            if s.lane.pattern {
                let map = if s.lane.subject_side {
                    &self.pattern.by_start
                } else {
                    &self.pattern.by_end
                };
                let mut cur_base =
                    outer_bytes.saturating_add(vec_bytes::<(u64, Step)>(out.capacity()));
                let mut scanned = 0usize;
                for &node in map.get(&x).map_or(&[][..], Vec::as_slice) {
                    scanned += 1;
                    if scanned.is_multiple_of(4096) {
                        self.ctx.check()?;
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
                            work,
                            cur_base,
                        )?;
                    }
                }
            } else {
                scan_lane_charged(
                    self.dedup,
                    &mut sweeps,
                    self.ctx,
                    self.spec,
                    &s.lane,
                    &[x],
                    s.rev,
                    s.skip_self,
                    out,
                    usize::MAX,
                    Some((work, outer_bytes)),
                )?;
            }
            if !succ && (s.lane.pattern || s.lane.subject_side) {
                filter_non_literal_predecessors(self.ctx, out, start, true)?;
            }
        }
        self.sweeps.set(sweeps);
        self.ctx.check()
    }

    fn pattern_lane(
        &self,
        lane: &Lane,
        frontier: &[u64],
        rev: bool,
        skip_self: bool,
        out: &mut Vec<(u64, Step)>,
    ) {
        let map = if lane.subject_side {
            &self.pattern.by_start
        } else {
            &self.pattern.by_end
        };
        for &x in frontier {
            for &node in map.get(&x).map_or(&[][..], Vec::as_slice) {
                if !(skip_self && node == x) {
                    out.push((x, Step { node, p: 0, rev }));
                }
            }
        }
    }

    fn neighbours(&self, x: u64, succ: bool) -> Result<Rc<[Step]>> {
        if self.sink(x, succ) {
            return Ok(Rc::from(Vec::new()));
        }
        if self.blocked(x)? {
            self.skipped_hubs.set(self.skipped_hubs.get() + 1);
            return Ok(Rc::from(Vec::new()));
        }
        if let Some(n) = self.cache.borrow().get(&(x, succ)) {
            return Ok(n.clone());
        }
        let mut out = Vec::new();
        self.expand_all(&[x], succ, &mut out)?;
        let steps: Rc<[Step]> = out.into_iter().map(|(_, s)| s).collect();
        self.charge
            .add(steps.len() as u64 * STEP_BYTES + NODE_BYTES)?;
        self.cache.borrow_mut().insert((x, succ), steps.clone());
        Ok(steps)
    }

    fn neighbours_charged(
        &self,
        x: u64,
        succ: bool,
        work: &mut Charge<'a>,
        outer_bytes: u64,
    ) -> Result<Rc<[Step]>> {
        if self.sink(x, succ) {
            return Ok(Rc::from(Vec::new()));
        }
        if self.blocked(x)? {
            self.skipped_hubs.set(self.skipped_hubs.get() + 1);
            return Ok(Rc::from(Vec::new()));
        }
        if let Some(n) = self.cache.borrow().get(&(x, succ)) {
            return Ok(n.clone());
        }
        let mut out = Vec::new();
        self.expand_one_all_charged(x, succ, &mut out, work, outer_bytes)?;
        let rc_bytes = (out.len() as u64)
            .saturating_mul(size_of::<Step>() as u64)
            .saturating_add((2 * size_of::<usize>()) as u64);
        self.charge.add(rc_bytes.saturating_add(NODE_BYTES))?;
        let steps: Rc<[Step]> = out.into_iter().map(|(_, s)| s).collect();
        work.resize(outer_bytes)?;
        self.cache.borrow_mut().insert((x, succ), steps.clone());
        Ok(steps)
    }

    fn weight(&self, e: &Edge) -> Result<f64> {
        if let Some(w) = self.spec.fixed_weight() {
            return Ok(w);
        }
        let key = e.triple();
        if let Some(&x) = self.weights.borrow().get(&key) {
            return Ok(x);
        }
        let x = lookup_weight_shared(self.ctx, self.spec, self.spec.weight.flatten(), key, true)?;
        self.charge.add(NODE_BYTES)?;
        self.weights.borrow_mut().insert(key, x);
        Ok(x)
    }

    fn path_cost(&self, edges: &[Edge]) -> Result<f64> {
        Ok(self.exact_cost(edges, |x| x)?.hi)
    }

    fn bidirectional(&self, s: u64, t: u64, all: bool, cap: usize) -> Result<Vec<Vec<Edge>>> {
        let tt = if s == t { VIRT } else { t };
        let real = |x: u64| if x == VIRT { s } else { x };
        Ok(self
            .bidi(s, tt, s, all, cap, None, self.spec.max_len)?
            .into_iter()
            .map(|p| p.into_iter().map(|e| e.map(real)).collect())
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn bidi(
        &self,
        s: u64,
        tt: u64,
        virt: u64,
        all: bool,
        cap: usize,
        bans: Option<&Bans<'_, FxHashSet<u64>, FxHashSet<Edge>>>,
        max: Option<u32>,
    ) -> Result<Vec<Vec<Edge>>> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        let Some((f, b, meet)) =
            bidi_core(&mut backend, s, tt, virt, all, bans, max, &mut noop, 0)?
        else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for m in meet {
            let left = cap.saturating_sub(out.len());
            if left == 0 {
                break;
            }
            let fp = f.collect_paths(self.ctx, m, all, left, None, None)?;
            let bp = b.collect_paths(self.ctx, m, all, left, None, None)?;
            'combine: for a in &fp {
                for z in &bp {
                    let mut e: Vec<Edge> = a.iter().chain(z).copied().collect();
                    e.shrink_to_fit();
                    out.push(e);
                    if out.len() >= cap {
                        break 'combine;
                    }
                }
            }
            if !all {
                break;
            }
        }
        Ok(out)
    }

    fn bfs(
        &self,
        root: u64,
        forward: bool,
        targets: Option<&FxHashSet<u64>>,
        all: bool,
        close: bool,
    ) -> Result<ChargedTree> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        bfs_core(
            &mut backend,
            root,
            forward,
            targets.map(|ts| ts.iter().copied()),
            all,
            close,
            &mut noop,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dijkstra(
        &self,
        root: u64,
        forward: bool,
        targets: Option<&FxHashSet<u64>>,
        all: bool,
        close: bool,
        banned_nodes: Option<&FxHashSet<u64>>,
        banned_edges: Option<&FxHashSet<Edge>>,
        virt: u64,
    ) -> Result<(ChargedTree, HbMap<u64, Cost>)> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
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
            &mut noop,
            0,
        )
    }

    fn dijkstra_pair(
        &self,
        s: u64,
        t: u64,
        banned_nodes: Option<&FxHashSet<u64>>,
        banned_edges: Option<&FxHashSet<Edge>>,
    ) -> Result<Option<(Vec<Edge>, f64)>> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        dijkstra_pair_core(&mut backend, s, t, banned_nodes, banned_edges, &mut noop, 0)
    }

    fn dijkstra_pair_all(
        &self,
        s: u64,
        t: u64,
        all: bool,
        emit: &mut dyn FnMut(Vec<Edge>) -> Result<bool>,
    ) -> Result<bool> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        match dijkstra_pair_all_core(&mut backend, s, t, all, &mut noop, 0)? {
            BidiWeightedSearch::Empty => Ok(true),
            BidiWeightedSearch::FallbackSingleSource => Ok(false),
            BidiWeightedSearch::One(p) => {
                emit(p)?;
                Ok(true)
            }
            BidiWeightedSearch::All {
                tt,
                trees,
                dist,
                tops,
                at_end_matches,
                joins,
            } => {
                let real = |x: u64| if x == VIRT { s } else { x };
                let to_real =
                    |p: Vec<Edge>| -> Vec<Edge> { p.into_iter().map(|e| e.map(real)).collect() };
                let region = |i: usize, x: u64| dist[i].get(&x).is_some_and(|&c| c < tops[i]);
                let check = || self.ctx.check();
                let prunes = [
                    self.prune_ranks(&trees[0], true, all)?,
                    self.prune_ranks(&trees[1], true, all)?,
                ];
                let cap = |left: usize| if all { left } else { left.min(1) };
                if at_end_matches {
                    let left = self.left.get();
                    for p in trees[0].collect_paths(
                        self.ctx,
                        tt,
                        all,
                        cap(left),
                        Some(&dist[0]),
                        prunes[0].as_ref(),
                    )? {
                        if !emit(to_real(p))? {
                            return Ok(true);
                        }
                    }
                }
                let mut back: FxHashMap<u64, Rc<[Vec<Edge>]>> = FxHashMap::default();
                let mut joined = Budget {
                    steps: 0,
                    check: &check,
                };
                let mut i = 0;
                while i < joins.len() {
                    let u = joins[i].0.from;
                    let left = self.left.get();
                    if left == 0 {
                        return Ok(true);
                    }
                    let front = trees[0].collect_paths(
                        self.ctx,
                        u,
                        all,
                        cap(left),
                        Some(&dist[0]),
                        prunes[0].as_ref(),
                    )?;
                    while i < joins.len() && joins[i].0.from == u {
                        let e = joins[i].0;
                        i += 1;
                        let v = e.to;
                        let halves = match back.get(&v) {
                            Some(h) => h.clone(),
                            None => {
                                let mut h = trees[1].collect_paths(
                                    self.ctx,
                                    v,
                                    all,
                                    cap(left),
                                    Some(&dist[1]),
                                    prunes[1].as_ref(),
                                )?;
                                // a half that enters the forward region belongs to another split
                                h.retain(|p| p.iter().all(|x| !region(0, x.to)));
                                self.charge
                                    .add(h.iter().map(|p| p.len() as u64 * 32 + 24).sum())?;
                                let h: Rc<[Vec<Edge>]> = h.into();
                                back.insert(v, h.clone());
                                h
                            }
                        };
                        if !join_halves(&front, e, &halves, &mut joined, &mut |p| emit(to_real(p)))?
                        {
                            return Ok(true);
                        }
                    }
                }
                Ok(true)
            }
        }
    }

    pub(super) fn dijkstra_bounded(
        &self,
        root: u64,
        forward: bool,
        max_len: u32,
    ) -> Result<(BoundedTreeOutcome, Charge<'a>)> {
        let mut work = self.ctx.charge(0)?;
        let mut backend = EngineChargedBackend(self);
        let outcome = dijkstra_bounded_core(&mut backend, root, forward, max_len, &mut work, 0)?;
        Ok((outcome, work))
    }

    #[allow(clippy::too_many_arguments)]
    fn dijkstra_pair_bounded(
        &self,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: Option<&FxHashSet<u64>>,
        banned_edges: Option<&FxHashSet<Edge>>,
        max_len: u32,
        prefix: PrefixCost,
    ) -> Result<Option<(Vec<Edge>, Charge<'a>)>> {
        let mut work = self.ctx.charge(0)?;
        let mut backend = EngineChargedBackend(self);
        let res = dijkstra_pair_bounded_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            prefix,
            &mut work,
            0,
        )?;
        Ok(res.map(|p| (p, work)))
    }

    #[allow(clippy::too_many_arguments)]
    fn dijkstra_pair_bounded_forward(
        &self,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: Option<&FxHashSet<u64>>,
        banned_edges: Option<&FxHashSet<Edge>>,
        max_len: u32,
        init_cost: Cost,
        bwd_dist: Option<&HbMap<u64, u32>>,
    ) -> Result<Option<(Vec<Edge>, Charge<'a>)>> {
        let mut work = self.ctx.charge(0)?;
        let mut backend = EngineChargedBackend(self);
        let res = dijkstra_pair_bounded_forward_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            init_cost,
            bwd_dist,
            &mut work,
            0,
        )?;
        Ok(res.map(|p| (p, work)))
    }

    #[allow(clippy::too_many_arguments)]
    fn spur(
        &self,
        from: u64,
        to: u64,
        virt: u64,
        banned_nodes: &FxHashSet<u64>,
        banned_edges: &FxHashSet<Edge>,
        budget: Option<u32>,
        prefix: PrefixCost,
    ) -> Result<Option<SpurPath<'a>>> {
        if self.spec.weighted()
            && let Some(max) = budget
        {
            return Ok(self
                .dijkstra_pair_bounded(
                    from,
                    to,
                    virt,
                    Some(banned_nodes),
                    Some(banned_edges),
                    max,
                    prefix,
                )?
                .map(|(p, work)| (p, 0.0, Some(work))));
        }
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        Ok(spur_unbounded_core(
            &mut backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            budget,
            &mut noop,
            0,
        )?
        .map(|(p, c)| (p, c, None)))
    }

    fn exact_cost(&self, edges: &[Edge], real: impl Fn(u64) -> u64) -> Result<Cost> {
        if !self.spec.weighted() {
            return Ok(Cost::of(edges.len() as f64));
        }
        let mut c = Cost::ZERO;
        for e in edges {
            c = c.add(Cost::of(self.weight(&e.map(&real))?));
        }
        Ok(c)
    }

    fn yen(
        &self,
        s: u64,
        t: u64,
        mut accept: impl FnMut(&[Edge], Cost) -> Result<bool>,
    ) -> Result<()> {
        let tt = if s == t { VIRT } else { t };
        let real = |x: u64| if x == VIRT { s } else { x };
        let max = self.spec.max_len;
        let none_n = FxHashSet::default();
        let none_e = FxHashSet::default();
        let budget = max;
        let init_prefix = PrefixCost::zero(budget.unwrap_or(0));
        let Some((first, _, first_charge)) =
            self.spur(s, tt, s, &none_n, &none_e, budget, init_prefix)?
        else {
            return Ok(());
        };
        let _first_charge = first_charge;
        let first_cost = self.exact_cost(&first, real)?;
        let mut seen: FxHashSet<Vec<Edge>> = FxHashSet::default();
        seen.insert(first.clone());
        let mut trie_charge = self.ctx.charge(0)?;
        let mut prefix_trie = YenPrefixTrie::default();
        let mut trie_bytes = prefix_trie.insert_from(self.ctx, 0, &first, &mut trie_charge, 0)?;
        trie_charge.resize(trie_bytes)?;
        let mut cur = first;
        let mut cost = first_cost;
        let mut dev_idx = 0usize;
        let mut dev_node = 0usize;
        let mut heap: BinaryHeap<Reverse<(Cost, usize, u64)>> = BinaryHeap::new();
        let mut cands: FxHashMap<u64, (Vec<Edge>, Cost, usize, usize)> = FxHashMap::default();
        let mut seq = 0u64;
        let mut banned_nodes: FxHashSet<u64> = FxHashSet::default();
        let mut banned_edges: FxHashSet<Edge> = FxHashSet::default();
        loop {
            let mut real_edges = Vec::with_capacity(cur.len());
            for (idx, e) in cur.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    self.ctx.check()?;
                }
                real_edges.push(e.map(real));
            }
            if !accept(&real_edges, cost)? {
                return Ok(());
            }
            if budget.is_none_or(|m| (dev_idx as u32) < m) && dev_idx < cur.len() {
                let mut nodes = Vec::with_capacity(cur.len().saturating_add(1));
                nodes.push(s);
                for (idx, e) in cur.iter().enumerate() {
                    if idx.is_multiple_of(4096) {
                        self.ctx.check()?;
                    }
                    nodes.push(e.to);
                }
                let track_prefix = self.spec.weighted() && budget.is_some();
                let mut prefix_cost = Cost::ZERO;
                let (mut prefix_wmin, mut prefix_wmax) = (f64::INFINITY, 0.0f64);
                if track_prefix {
                    for (idx, edge) in cur[..dev_idx].iter().enumerate() {
                        if idx.is_multiple_of(4096) {
                            self.ctx.check()?;
                        }
                        let w = self.weight(&edge.map(real))?;
                        if w > 0.0 {
                            prefix_wmin = prefix_wmin.min(w);
                            prefix_wmax = prefix_wmax.max(w);
                        }
                        prefix_cost = prefix_cost.add(Cost::of(w));
                    }
                }
                banned_nodes.clear();
                for (idx, &nd) in nodes[..dev_idx].iter().enumerate() {
                    if idx.is_multiple_of(4096) {
                        self.ctx.check()?;
                    }
                    banned_nodes.insert(nd);
                }
                let mut trie_node = dev_node;
                for i in dev_idx..cur.len() {
                    self.ctx.check()?;
                    let step_budget = match budget {
                        Some(m) if m <= i as u32 => break,
                        Some(m) => Some(m - i as u32),
                        None => None,
                    };
                    if i > dev_idx && track_prefix {
                        let w = self.weight(&cur[i - 1].map(real))?;
                        if w > 0.0 {
                            prefix_wmin = prefix_wmin.min(w);
                            prefix_wmax = prefix_wmax.max(w);
                        }
                        prefix_cost = prefix_cost.add(Cost::of(w));
                    }
                    prefix_trie.fill_banned_edges_fx(self.ctx, trie_node, &mut banned_edges)?;
                    let prefix = PrefixCost {
                        cost: prefix_cost,
                        wmin: prefix_wmin,
                        wmax: prefix_wmax,
                        total_max_len: budget.unwrap_or(0),
                    };
                    if let Some((sp, _, sp_charge)) = self.spur(
                        nodes[i],
                        tt,
                        s,
                        &banned_nodes,
                        &banned_edges,
                        step_budget,
                        prefix,
                    )? {
                        let mut path = cur[..i].to_vec();
                        path.extend(sp);
                        if seen.insert(path.clone()) {
                            let len = path.len();
                            let c = self.exact_cost(&path, real)?;
                            cands.insert(seq, (path, c, i, trie_node));
                            heap.push(Reverse((c, len, seq)));
                            seq += 1;
                            self.charge.add(len as u64 * 32)?;
                        }
                        drop(sp_charge);
                    }
                    if i + 1 < cur.len() {
                        banned_nodes.insert(nodes[i]);
                        trie_node = prefix_trie
                            .child(trie_node, cur[i])
                            .expect("accepted path edge in prefix trie");
                    }
                }
            }
            let Some(Reverse((_, _, id))) = heap.pop() else {
                return Ok(());
            };
            let (next_edges, next_cost, next_dev_idx, next_dev_node) = cands.remove(&id).unwrap();
            trie_bytes = prefix_trie.insert_from(
                self.ctx,
                next_dev_node,
                &next_edges[next_dev_idx..],
                &mut trie_charge,
                trie_bytes,
            )?;
            trie_charge.resize(trie_bytes)?;
            cur = next_edges;
            cost = next_cost;
            dev_idx = next_dev_idx;
            dev_node = next_dev_node;
        }
    }

    fn all_paths(
        &self,
        root: u64,
        forward: bool,
        targets: Option<&FxHashSet<u64>>,
        emit: &mut dyn FnMut(&[Edge], u64) -> Result<bool>,
    ) -> Result<()> {
        let max = self.spec.max_len.unwrap_or(0);
        let min = self.spec.min_len;
        let close = targets.is_none_or(|t| t.contains(&root));
        if min == 0 && close && !emit(&[], root)? {
            return Ok(());
        }
        if max == 0 {
            return Ok(());
        }
        let dist: Option<FxHashMap<u64, u32>> = match targets {
            None => None,
            Some(ts) => {
                let mut d: FxHashMap<u64, u32> = ts.iter().map(|&t| (t, 0)).collect();
                let mut frontier: Vec<u64> = ts.iter().copied().collect();
                frontier.sort_unstable();
                self.set_roots(&frontier);
                let mut level = 0;
                while !frontier.is_empty() && level < max {
                    let mut found = Vec::new();
                    self.expand(&frontier, !forward, &mut found)?;
                    level += 1;
                    let mut next = Vec::new();
                    for (_, st) in found {
                        if let std::collections::hash_map::Entry::Vacant(v) = d.entry(st.node) {
                            v.insert(level);
                            next.push(st.node);
                        }
                    }
                    self.visit(next.len() as u64)?;
                    next.sort_unstable();
                    frontier = next;
                }
                Some(d)
            }
        };
        self.set_roots(&[root]);
        let is_target = |y: u64| targets.is_none_or(|t| t.contains(&y));
        let mut on_path: FxHashSet<u64> = FxHashSet::default();
        on_path.insert(root);
        let mut stack: Vec<(u64, Rc<[Step]>, usize)> =
            vec![(root, self.neighbours(root, forward)?, 0)];
        let mut edges: Vec<Edge> = Vec::new();
        let mut ordered: Vec<Edge> = Vec::new();
        let mut steps = 0u64;
        while let Some(top) = stack.last_mut() {
            let (x, ns, i) = (top.0, top.1.clone(), top.2);
            if i >= ns.len() {
                stack.pop();
                on_path.remove(&x);
                edges.pop();
                continue;
            }
            top.2 += 1;
            let st = ns[i];
            let y = st.node;
            let len = edges.len() as u32 + 1;
            let closing = close && y == root;
            if !closing && on_path.contains(&y) {
                continue;
            }
            if !closing
                && let Some(d) = &dist
                && d.get(&y).is_none_or(|&k| k > max - len)
            {
                continue;
            }
            steps += 1;
            if steps.is_multiple_of(1024) {
                self.visit(1024)?;
                self.ctx.check()?;
            }
            let e = Edge::oriented(x, y, st, forward);
            edges.push(e);
            if (closing || is_target(y)) && len >= min {
                ordered.clear();
                if forward {
                    ordered.extend_from_slice(&edges);
                } else {
                    ordered.extend(edges.iter().rev());
                }
                if !emit(&ordered, y)? {
                    return Ok(());
                }
            }
            if closing || len >= max {
                edges.pop();
                continue;
            }
            on_path.insert(y);
            stack.push((y, self.neighbours(y, forward)?, 0));
        }
        Ok(())
    }

    fn take(&self) -> bool {
        let l = self.left.get();
        if l == 0 {
            return false;
        }
        self.left.set(l - 1);
        true
    }

    fn full(&self) -> bool {
        self.left.get() == 0
    }
}

/// What a group of searches looks for.
#[derive(Default)]
struct Targets {
    any: bool,
    set: BTreeSet<u64>,
}

/// Run a path search: over the rows of `input` when the leaf reads its group.
pub fn run(
    ctx: &Ctx,
    spec: &PathSearchSpec,
    input: Option<Table>,
    edges: Option<Table>,
    vars: &[VarId],
) -> Result<(Table, serde_json::Map<String, serde_json::Value>)> {
    let input = input.unwrap_or_else(Table::unit);
    let col = |e: &PathEnd| match e {
        PathEnd::Var(v) => input.col_of(*v),
        PathEnd::Const(_) => None,
    };
    let (sc, tc) = (col(&spec.source), col(&spec.target));
    let end_of = |e: &PathEnd, c: Option<usize>, i: usize| -> Option<u64> {
        match (e, c) {
            (PathEnd::Const(id), _) => Some(id.0),
            (PathEnd::Var(_), Some(c)) => {
                let x = input.cols[c][i];
                (!x.is_undef()).then_some(x.0)
            }
            (PathEnd::Var(_), None) => None,
        }
    };
    let keys: Vec<(Option<u64>, Option<u64>)> = (0..input.len())
        .map(|i| (end_of(&spec.source, sc, i), end_of(&spec.target, tc, i)))
        .collect();
    let mut forward: BTreeMap<u64, Targets> = BTreeMap::new();
    let mut backward: BTreeSet<u64> = BTreeSet::new();
    for k in &keys {
        match *k {
            (Some(s), Some(t)) => {
                forward.entry(s).or_default().set.insert(t);
            }
            (Some(s), None) => forward.entry(s).or_default().any = true,
            (None, Some(t)) => {
                backward.insert(t);
            }
            (None, None) => {
                return Err(bad(
                    "a row binds neither the source nor the target; bind one of them",
                ));
            }
        }
    }
    let eng = Engine::new(ctx, spec, edges.as_ref())?;
    drop(edges);
    let mut found: Vec<Found> = Vec::new();
    let mut by_pair: FxHashMap<(u64, u64), Vec<u32>> = FxHashMap::default();
    let mut by_source: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    let mut by_target: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
    let weighted = spec.weighted();
    let all = matches!(spec.algorithm, Algorithm::AllShortest);
    let (want_pairs, want_sources) = (Cell::new(true), Cell::new(true));
    let need_edges = spec.per_edge() || weighted;
    let by_level = !need_edges && !all;
    let mut add = |found: &mut Vec<Found>,
                   start: u64,
                   end: u64,
                   edges: Vec<Edge>,
                   len: Option<usize>,
                   fwd: bool,
                   mut edge_charge: Option<Charge<'_>>|
     -> Result<bool> {
        if !eng.take() {
            return Ok(false);
        }
        let cost = eng.path_cost(&edges)?;
        let i = found.len() as u32;
        let len = len.unwrap_or(edges.len());
        let edges = if need_edges { edges } else { Vec::new() };
        let need = (edges.len() as u64).saturating_mul(32).saturating_add(64);
        if let Some(ref ec) = edge_charge {
            ec.resize(need)?;
            eng.charge.adopt_charge(&mut edge_charge)?;
        } else {
            eng.charge.add(need)?;
        }
        found.push(Found {
            start,
            end,
            edges,
            len,
            cost,
        });
        if fwd {
            if want_pairs.get() {
                by_pair.entry((start, end)).or_default().push(i);
            }
            if want_sources.get() {
                by_source.entry(start).or_default().push(i);
            }
        } else {
            by_target.entry(end).or_default().push(i);
        }
        Ok(true)
    };
    let cap = |eng: &Engine| eng.left.get();
    let bounded_weighted_shortest =
        weighted && spec.max_len.is_some() && matches!(spec.algorithm, Algorithm::Shortest);
    let yen_all_shortest =
        weighted && spec.max_len.is_some() && matches!(spec.algorithm, Algorithm::AllShortest);
    'sources: for (&s, targets) in &forward {
        if eng.full() {
            break;
        }
        let tset: FxHashSet<u64> = targets.set.iter().copied().collect();
        want_pairs.set(!targets.set.is_empty());
        want_sources.set(targets.any);
        match spec.algorithm {
            Algorithm::Shortest if bounded_weighted_shortest => {
                let max = spec.max_len.unwrap();
                if targets.any {
                    eng.begin();
                    if spec.min_len == 0 && !add(&mut found, s, s, Vec::new(), None, true, None)? {
                        break 'sources;
                    }
                    if eng.full() {
                        break 'sources;
                    }
                    let (outcome, tree_charge) = eng.dijkstra_bounded(s, true, max)?;
                    let BoundedTreeOutcome::Tree((order, parent)) = outcome else {
                        unreachable!("forward bounded Dijkstra never takes reverse wide fallback");
                    };
                    let _tree_charge = tree_charge;
                    for (m, l) in order {
                        if eng.full() {
                            break 'sources;
                        }
                        if spec.min_len == 0 && m == VIRT {
                            continue;
                        }
                        let end = if m == VIRT { s } else { m };
                        let edge_charge = eng.charge.part();
                        edge_charge.resize(vec_bytes::<Edge>(l as usize))?;
                        let p = reconstruct_bounded(eng.ctx, s, true, &parent, m, l)?;
                        if !add(&mut found, s, end, p, None, true, Some(edge_charge))? {
                            break 'sources;
                        }
                    }
                } else {
                    for &t in &targets.set {
                        if eng.full() {
                            break 'sources;
                        }
                        eng.begin();
                        if spec.min_len == 0 && s == t {
                            if !add(&mut found, s, t, Vec::new(), None, true, None)? {
                                break 'sources;
                            }
                            continue;
                        }
                        let tt = if s == t { VIRT } else { t };
                        let real = |x: u64| if x == VIRT { s } else { x };
                        if let Some((mut p, path_charge)) = eng.dijkstra_pair_bounded(
                            s,
                            tt,
                            s,
                            None,
                            None,
                            max,
                            PrefixCost::zero(max),
                        )? {
                            for e in &mut p {
                                *e = e.map(real);
                            }
                            if !add(&mut found, s, t, p, None, true, Some(path_charge))? {
                                break 'sources;
                            }
                        }
                    }
                }
            }
            Algorithm::AllShortest if yen_all_shortest => {
                if targets.any {
                    return Err(bad(
                        "path:maxLength with path:weight needs a bound target in path:allShortest",
                    ));
                }
                for &t in &targets.set {
                    if eng.full() {
                        break 'sources;
                    }
                    eng.begin();
                    if spec.min_len == 0 && s == t {
                        if !add(&mut found, s, t, Vec::new(), None, true, None)? {
                            break 'sources;
                        }
                        continue;
                    }
                    let mut best: Option<Cost> = None;
                    let mut out = Vec::new();
                    eng.yen(s, t, |p, c| {
                        if let Some(b) = best
                            && c > b
                        {
                            return Ok(false);
                        }
                        if p.len() as u32 > spec.max_len.unwrap() || (p.len() as u32) < spec.min_len
                        {
                            return Ok(true);
                        }
                        if best.is_none() {
                            best = Some(c);
                        }
                        out.push(p.to_vec());
                        Ok(out.len() < cap(&eng))
                    })?;
                    for p in out {
                        if !add(&mut found, s, t, p, None, true, None)? {
                            break 'sources;
                        }
                    }
                }
            }
            Algorithm::Shortest | Algorithm::AllShortest => {
                let single = !targets.any && targets.set.len() == 1;
                if single && !weighted {
                    let t = *targets.set.first().unwrap();
                    eng.begin();
                    if spec.min_len == 0 && s == t {
                        add(&mut found, s, t, Vec::new(), None, true, None)?;
                        continue;
                    }
                    for p in eng.bidirectional(s, t, all, if all { cap(&eng) } else { 1 })? {
                        if !add(&mut found, s, t, p, None, true, None)? {
                            break 'sources;
                        }
                    }
                    continue;
                }
                let t0 = targets.set.first().copied();
                let both_ends = single && weighted && (all || t0 == Some(s));
                if both_ends {
                    let t = t0.unwrap();
                    eng.begin();
                    if spec.min_len == 0 && s == t {
                        if !add(&mut found, s, t, Vec::new(), None, true, None)? {
                            break 'sources;
                        }
                        continue;
                    }
                    let mut stop = false;
                    let answered = eng.dijkstra_pair_all(s, t, all, &mut |p| {
                        let more = add(&mut found, s, t, p, None, true, None)?;
                        stop = !more;
                        Ok(more && all)
                    })?;
                    if stop {
                        break 'sources;
                    }
                    if answered {
                        continue;
                    }
                }
                if single && weighted && !both_ends {
                    let t = t0.unwrap();
                    eng.begin();
                    if let Some((p, _)) = eng.dijkstra_pair(s, t, None, None)?
                        && !add(&mut found, s, t, p, None, true, None)?
                    {
                        break 'sources;
                    }
                    continue;
                }
                if !both_ends {
                    eng.begin();
                }
                let close = targets.any || tset.contains(&s);
                let (tree, cost) = if weighted {
                    let (tree, cost) = eng.dijkstra(
                        s,
                        true,
                        (!targets.any).then_some(&tset),
                        all,
                        close,
                        None,
                        None,
                        s,
                    )?;
                    (tree, Some(cost))
                } else {
                    let tree = eng.bfs(s, true, (!targets.any).then_some(&tset), all, close)?;
                    (tree, None)
                };
                let rank = eng.prune_ranks(&tree, cost.is_some(), all)?;
                let mut ends: Vec<u64> = if targets.any {
                    tree.order.iter().map(|e| e.0).collect()
                } else {
                    targets
                        .set
                        .iter()
                        .map(|&t| if t == s { VIRT } else { t })
                        .collect()
                };
                if spec.min_len == 0 && close {
                    ends.retain(|&m| m != VIRT);
                    if !add(&mut found, s, s, Vec::new(), None, true, None)? {
                        break 'sources;
                    }
                }
                for m in ends {
                    let end = if m == VIRT { s } else { m };
                    if by_level && !weighted {
                        if let Some(&(_, level)) = tree.first.get(&m)
                            && !add(
                                &mut found,
                                s,
                                end,
                                Vec::new(),
                                Some(level as usize),
                                true,
                                None,
                            )?
                        {
                            break 'sources;
                        }
                        continue;
                    }
                    let n = if all { cap(&eng) } else { 1 };
                    for p in tree.collect_paths(eng.ctx, m, all, n, cost.as_ref(), rank.as_ref())? {
                        let p = p
                            .into_iter()
                            .map(|e| e.map(|x| if x == VIRT { s } else { x }))
                            .collect();
                        if !add(&mut found, s, end, p, None, true, None)? {
                            break 'sources;
                        }
                    }
                }
            }
            Algorithm::KShortest => {
                if targets.any {
                    return Err(bad("path:kShortest needs a bound target"));
                }
                for &t in &targets.set {
                    if eng.full() {
                        break 'sources;
                    }
                    eng.begin();
                    let mut n = 0usize;
                    if spec.min_len == 0 && s == t {
                        if !add(&mut found, s, t, Vec::new(), None, true, None)? {
                            break 'sources;
                        }
                        n += 1;
                    }
                    if eng.full() {
                        break 'sources;
                    }
                    if n >= spec.k {
                        continue;
                    }
                    let mut out = Vec::new();
                    let max = spec.max_len.unwrap_or(u32::MAX);
                    eng.yen(s, t, |p, _| {
                        let len = p.len() as u32;
                        if len >= spec.min_len && len <= max {
                            out.push(p.to_vec());
                            n += 1;
                        }
                        Ok(n < spec.k && out.len() < cap(&eng))
                    })?;
                    for p in out {
                        if !add(&mut found, s, t, p, None, true, None)? {
                            break 'sources;
                        }
                    }
                }
            }
            Algorithm::All => {
                eng.begin();
                let mut stop = false;
                eng.all_paths(s, true, (!targets.any).then_some(&tset), &mut |p, end| {
                    if !add(&mut found, s, end, p.to_vec(), None, true, None)? {
                        stop = true;
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                if stop {
                    break 'sources;
                }
            }
        }
    }
    'targets: for &t in &backward {
        if eng.full() {
            break;
        }
        eng.begin();
        match spec.algorithm {
            Algorithm::KShortest => return Err(bad("path:kShortest needs a bound source")),
            Algorithm::Shortest | Algorithm::AllShortest => {
                if yen_all_shortest {
                    return Err(bad(
                        "path:maxLength with path:weight needs a bound source in path:allShortest",
                    ));
                }
                if bounded_weighted_shortest {
                    if spec.min_len == 0 && !add(&mut found, t, t, Vec::new(), None, false, None)? {
                        break 'targets;
                    }
                    if eng.full() {
                        break 'targets;
                    }
                    let max = spec.max_len.unwrap();
                    match eng.dijkstra_bounded(t, false, max)? {
                        (BoundedTreeOutcome::Tree((order, parent)), tree_charge) => {
                            let _tree_charge = tree_charge;
                            for (m, l) in order {
                                if eng.full() {
                                    break 'targets;
                                }
                                if spec.min_len == 0 && m == VIRT {
                                    continue;
                                }
                                let start = if m == VIRT { t } else { m };
                                let edge_charge = eng.charge.part();
                                edge_charge.resize(vec_bytes::<Edge>(l as usize))?;
                                let p = reconstruct_bounded(eng.ctx, t, false, &parent, m, l)?;
                                if !add(&mut found, start, t, p, None, false, Some(edge_charge))? {
                                    break 'targets;
                                }
                            }
                        }
                        (
                            BoundedTreeOutcome::ReverseWide {
                                order,
                                parent,
                                bwd_dist,
                                alternatives,
                            },
                            tree_charge,
                        ) => {
                            let _tree_charge = tree_charge;
                            let mut ancestry = None;
                            for (m, l) in order {
                                if eng.full() {
                                    break 'targets;
                                }
                                if spec.min_len == 0 && m == VIRT {
                                    continue;
                                }
                                let start = if m == VIRT { t } else { m };
                                if !alternatives.chain_has_multi(
                                    eng.ctx,
                                    &mut ReverseHopTree {
                                        parent: &parent,
                                        dist: &bwd_dist,
                                        ancestry: &mut ancestry,
                                        charge_index: &|bytes| eng.ctx.charge(bytes),
                                    },
                                    m,
                                    l,
                                    max,
                                )? {
                                    let edge_charge = eng.charge.part();
                                    edge_charge.resize(vec_bytes::<Edge>(l as usize))?;
                                    let p = reconstruct_bounded(eng.ctx, t, false, &parent, m, l)?;
                                    if !add(
                                        &mut found,
                                        start,
                                        t,
                                        p,
                                        None,
                                        false,
                                        Some(edge_charge),
                                    )? {
                                        break 'targets;
                                    }
                                    continue;
                                }
                                let to = if m == VIRT { VIRT } else { t };
                                let real = |x: u64| if x == VIRT { start } else { x };
                                if let Some((mut p, path_charge)) = eng
                                    .dijkstra_pair_bounded_forward(
                                        start,
                                        to,
                                        start,
                                        None,
                                        None,
                                        max,
                                        Cost::ZERO,
                                        Some(&bwd_dist),
                                    )?
                                {
                                    for e in &mut p {
                                        *e = e.map(real);
                                    }
                                    if !add(
                                        &mut found,
                                        start,
                                        t,
                                        p,
                                        None,
                                        false,
                                        Some(path_charge),
                                    )? {
                                        break 'targets;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                let (tree, cost) = if weighted {
                    let (tree, cost) = eng.dijkstra(t, false, None, all, true, None, None, t)?;
                    (tree, Some(cost))
                } else {
                    let tree = eng.bfs(t, false, None, all, true)?;
                    (tree, None)
                };
                let rank = eng.prune_ranks(&tree, cost.is_some(), all)?;
                if spec.min_len == 0 && !add(&mut found, t, t, Vec::new(), None, false, None)? {
                    break 'targets;
                }
                let mut starts: Vec<u64> = tree.order.iter().map(|e| e.0).collect();
                if spec.min_len == 0 {
                    starts.retain(|&m| m != VIRT);
                }
                for m in starts {
                    let start = if m == VIRT { t } else { m };
                    if by_level && !weighted {
                        if let Some(&(_, level)) = tree.first.get(&m)
                            && !add(
                                &mut found,
                                start,
                                t,
                                Vec::new(),
                                Some(level as usize),
                                false,
                                None,
                            )?
                        {
                            break 'targets;
                        }
                        continue;
                    }
                    let n = if all { cap(&eng) } else { 1 };
                    for p in tree.collect_paths(eng.ctx, m, all, n, cost.as_ref(), rank.as_ref())? {
                        let p = p
                            .into_iter()
                            .map(|e| e.map(|x| if x == VIRT { t } else { x }))
                            .collect();
                        if !add(&mut found, start, t, p, None, false, None)? {
                            break 'targets;
                        }
                    }
                }
            }
            Algorithm::All => {
                let mut stop = false;
                eng.all_paths(t, false, None, &mut |p, start| {
                    if !add(&mut found, start, t, p.to_vec(), None, false, None)? {
                        stop = true;
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                if stop {
                    break 'targets;
                }
            }
        }
    }

    let per_edge = spec.per_edge();
    let mut out = Table::new(vars.to_vec());
    let in_cols: Vec<Option<usize>> = vars.iter().map(|v| input.col_of(*v)).collect();
    let pos = |v: Option<VarId>| v.and_then(|v| vars.iter().position(|x| *x == v));
    let (src_c, tgt_c) = (
        match spec.source {
            PathEnd::Var(v) => pos(Some(v)),
            _ => None,
        },
        match spec.target {
            PathEnd::Var(v) => pos(Some(v)),
            _ => None,
        },
    );
    let (pi_c, ei_c, es_c, ep_c, eo_c, len_c, cost_c) = (
        pos(spec.path_index),
        pos(spec.edge_index),
        pos(spec.edge_s),
        pos(spec.edge_p),
        pos(spec.edge_o),
        pos(spec.length),
        pos(spec.cost),
    );
    let edge_c = pos(spec.edge);
    let mut terms: FxHashMap<(u64, u64, u64), Id> = FxHashMap::default();
    let mut triple_term = |(s, p, o): (u64, u64, u64)| -> Result<Id> {
        if let Some(&id) = terms.get(&(s, p, o)) {
            return Ok(id);
        }
        let decode = ctx.charge(0)?;
        let parts = (
            ctx.term_checked_into(Id(s), &decode)?,
            ctx.term_checked_into(Id(p), &decode)?,
            ctx.term_checked_into(Id(o), &decode)?,
        );
        let id =
            match parts {
                (Some(s), Some(Term::NamedNode(p)), Some(o)) => match s {
                    Term::NamedNode(n) => ctx.intern_term(&Term::Triple(Box::new(
                        oxrdf::Triple::new(oxrdf::NamedOrBlankNode::NamedNode(n), p, o),
                    ))),
                    Term::BlankNode(b) => ctx.intern_term(&Term::Triple(Box::new(
                        oxrdf::Triple::new(oxrdf::NamedOrBlankNode::BlankNode(b), p, o),
                    ))),
                    _ => Id::UNDEF,
                },
                _ => Id::UNDEF,
            };
        drop(decode);
        ctx.check()?;
        terms.insert((s, p, o), id);
        Ok(id)
    };
    let int = |n: usize| Id::from_i64(n as i64).unwrap_or(Id::UNDEF);
    let cost_id = |f: &Found| -> Id {
        if weighted {
            Id::from_f64(f.cost).unwrap_or_else(|| ctx.intern_value(&Value::Double(f.cost.into())))
        } else {
            int(f.len)
        }
    };
    let empty: Vec<u32> = Vec::new();
    let mut row = vec![Id::UNDEF; vars.len()];
    let mut path_row = vec![Id::UNDEF; vars.len()];
    let mut r = vec![Id::UNDEF; vars.len()];
    for (i, key) in keys.iter().enumerate() {
        if i % 1024 == 0 {
            ctx.check()?;
            ctx.check_output(out.len(), out.width())?;
        }
        let ids = match *key {
            (Some(s), Some(t)) => by_pair.get(&(s, t)).unwrap_or(&empty),
            (Some(s), None) => by_source.get(&s).unwrap_or(&empty),
            (None, Some(t)) => by_target.get(&t).unwrap_or(&empty),
            (None, None) => &empty,
        };
        for (j, c) in in_cols.iter().enumerate() {
            row[j] = c.map_or(Id::UNDEF, |c| input.cols[c][i]);
        }
        for &pid in ids {
            let f = &found[pid as usize];
            path_row.fill(Id::UNDEF);
            let set = |c: Option<usize>, id: Id, r: &mut Vec<Id>| {
                if let Some(c) = c {
                    r[c] = id;
                }
            };
            set(src_c, Id(f.start), &mut path_row);
            set(tgt_c, Id(f.end), &mut path_row);
            set(pi_c, int(pid as usize), &mut path_row);
            set(len_c, int(f.len), &mut path_row);
            set(cost_c, cost_id(f), &mut path_row);
            let n_rows = if per_edge { f.edges.len().max(1) } else { 1 };
            for k in 0..n_rows {
                r.copy_from_slice(&path_row);
                if per_edge && let Some(e) = f.edges.get(k) {
                    let (s, p, o) = e.triple();
                    set(ei_c, int(k), &mut r);
                    set(es_c, Id(s), &mut r);
                    set(ep_c, Id(p), &mut r);
                    set(eo_c, Id(o), &mut r);
                    if edge_c.is_some() {
                        set(edge_c, triple_term((s, p, o))?, &mut r);
                    }
                }
                let mut ok = true;
                for j in 0..vars.len() {
                    match (row[j].is_undef(), r[j].is_undef()) {
                        (_, true) => r[j] = row[j],
                        (true, false) => {}
                        (false, false) => ok &= row[j] == r[j],
                    }
                }
                if ok {
                    out.push_row(&r);
                }
            }
        }
    }
    let mut counters = serde_json::Map::new();
    counters.insert("searches".into(), eng.searches.get().into());
    counters.insert("visited".into(), eng.visited_total.get().into());
    counters.insert("paths".into(), (found.len() as u64).into());
    if eng.sweeps.get() > 0 {
        counters.insert("sweeps".into(), eng.sweeps.get().into());
    }
    if spec.max_degree.is_some() {
        counters.insert("skippedHubs".into(), eng.skipped_hubs.get().into());
    }
    Ok((out, counters))
}

#[cfg(test)]
mod yen_lawler_tests {
    use super::*;
    use crate::error::Error;
    use crate::io::Source;
    use crate::sparql::pathsearch::{
        ChargedPatternEdges, DEFAULT_MAX_VISITED, Direction, GraphFilter, PathSearchSpec,
        RDF_REIFIES, YenJob,
    };
    use crate::sparql::{CursorOptions, QueryExecution, QueryOptions, query, query_cursor};
    use crate::store::{Snapshot, Store, StoreOptions};
    use oxrdfio::RdfFormat;
    use std::sync::Arc;

    const EX: &str = "http://example.org/";
    const PATH_NS: &str = super::super::NS;

    fn load_ttl(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    /// Pre-EXT-01 reference Yen implementation (re-explores every prefix `0..cur.len()` and
    /// scans all accepted paths `a` on every step) used as an exact differential oracle.
    fn classic_yen_oracle(
        eng: &Engine<'_>,
        s: u64,
        t: u64,
        limit: usize,
    ) -> Result<Vec<(Vec<Edge>, Cost)>> {
        let tt = if s == t { VIRT } else { t };
        let real = |x: u64| if x == VIRT { s } else { x };
        let budget = eng.spec.max_len;
        let none_n = FxHashSet::default();
        let none_e = FxHashSet::default();
        let init_prefix = PrefixCost::zero(budget.unwrap_or(0));
        let Some((first, _, _)) = eng.spur(s, tt, s, &none_n, &none_e, budget, init_prefix)? else {
            return Ok(Vec::new());
        };
        let first_cost = eng.exact_cost(&first, real)?;
        let mut a: Vec<(Vec<Edge>, Cost)> = vec![(first, first_cost)];
        let mut seen: FxHashSet<Vec<Edge>> = FxHashSet::default();
        seen.insert(a[0].0.clone());
        let mut heap: BinaryHeap<Reverse<(Cost, usize, u64)>> = BinaryHeap::new();
        let mut cands: FxHashMap<u64, (Vec<Edge>, Cost)> = FxHashMap::default();
        let mut seq = 0u64;
        let mut out = Vec::new();
        loop {
            let (cur, cost) = a.last().cloned().unwrap();
            let real_edges: Vec<Edge> = cur.iter().map(|e| e.map(real)).collect();
            out.push((real_edges, cost));
            if out.len() >= limit {
                return Ok(out);
            }
            let nodes: Vec<u64> = std::iter::once(s).chain(cur.iter().map(|e| e.to)).collect();
            let track_prefix = eng.spec.weighted() && budget.is_some();
            let mut prefix_cost = Cost::ZERO;
            let (mut prefix_wmin, mut prefix_wmax) = (f64::INFINITY, 0.0f64);
            for i in 0..cur.len() {
                let step_budget = match budget {
                    Some(m) if m <= i as u32 => break,
                    Some(m) => Some(m - i as u32),
                    None => None,
                };
                if i > 0 && track_prefix {
                    let w = eng.weight(&cur[i - 1].map(real))?;
                    if w > 0.0 {
                        prefix_wmin = prefix_wmin.min(w);
                        prefix_wmax = prefix_wmax.max(w);
                    }
                    prefix_cost = prefix_cost.add(Cost::of(w));
                }
                let root = &cur[..i];
                let mut banned_edges = FxHashSet::default();
                for (p, _) in &a {
                    if p.len() > i && p[..i] == *root {
                        banned_edges.insert(p[i]);
                    }
                }
                let banned_nodes: FxHashSet<u64> = nodes[..i].iter().copied().collect();
                let prefix = PrefixCost {
                    cost: prefix_cost,
                    wmin: prefix_wmin,
                    wmax: prefix_wmax,
                    total_max_len: budget.unwrap_or(0),
                };
                if let Some((sp, _, _)) = eng.spur(
                    nodes[i],
                    tt,
                    s,
                    &banned_nodes,
                    &banned_edges,
                    step_budget,
                    prefix,
                )? {
                    let mut path = root.to_vec();
                    path.extend(sp);
                    if seen.insert(path.clone()) {
                        let len = path.len();
                        let c = eng.exact_cost(&path, real)?;
                        cands.insert(seq, (path, c));
                        heap.push(Reverse((c, len, seq)));
                        seq += 1;
                    }
                }
            }
            let Some(Reverse((_, _, id))) = heap.pop() else {
                return Ok(out);
            };
            a.push(cands.remove(&id).unwrap());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_spec(
        snap: &Snapshot,
        alg: Algorithm,
        s_iri: &str,
        t_iri: &str,
        preds: &[(String, Direction)],
        weight_pred: Option<&str>,
        min_len: u32,
        max_len: Option<u32>,
        k: usize,
    ) -> PathSearchSpec {
        let s_id = snap.lookup_iri(s_iri).unwrap();
        let t_id = snap.lookup_iri(t_iri).unwrap();
        let pred_ids: Vec<u64> = preds
            .iter()
            .filter_map(|(iri, _)| snap.lookup_iri(iri).map(|id| id.0))
            .collect();
        let dirs: Vec<Direction> = preds
            .iter()
            .filter(|(iri, _)| snap.lookup_iri(iri).is_some())
            .map(|(_, d)| *d)
            .collect();
        PathSearchSpec {
            algorithm: alg,
            source: PathEnd::Const(s_id),
            target: PathEnd::Const(t_id),
            predicates: Some(pred_ids),
            directions: dirs,
            direction: Direction::Forward,
            exclude: Vec::new(),
            max_degree: None,
            edge_pattern: None,
            min_len,
            max_len,
            k,
            limit: None,
            max_visited: DEFAULT_MAX_VISITED,
            weight: weight_pred.map(|w| snap.lookup_iri(w).map(|id| id.0)),
            default_weight: 1.0,
            reifies: snap.lookup_iri(RDF_REIFIES).map(|id| id.0),
            path_index: Some(0),
            edge_index: Some(1),
            edge_s: Some(2),
            edge_p: Some(3),
            edge_o: Some(4),
            edge: None,
            length: Some(5),
            cost: Some(6),
            graph: GraphFilter::Default,
        }
    }

    /// Asserts exact bit-for-bit equality (same paths, same edges, same tie order, same costs)
    /// between the pre-EXT-01 classic oracle, eager Lawler `Engine::yen`, and resumable `YenJob`.
    fn assert_yen_tri_parity(
        store: &Store,
        spec: &PathSearchSpec,
        s_iri: &str,
        t_iri: &str,
        limit: usize,
    ) -> Vec<(Vec<Edge>, Cost)> {
        let snap = store.snapshot();
        let ctx = Arc::new(Ctx::new(snap.clone()));
        let s = snap.lookup_iri(s_iri).unwrap().0;
        let t = snap.lookup_iri(t_iri).unwrap().0;

        let eng_oracle = Engine::new(&ctx, spec, None).unwrap();
        let want = classic_yen_oracle(&eng_oracle, s, t, limit).unwrap();

        let eng_lawler = Engine::new(&ctx, spec, None).unwrap();
        let mut got_eager = Vec::new();
        eng_lawler
            .yen(s, t, |edges, cost| {
                got_eager.push((edges.to_vec(), cost));
                Ok(got_eager.len() < limit)
            })
            .unwrap();
        assert_eq!(
            got_eager, want,
            "eager Lawler Yen diverged from classic Yen oracle"
        );

        // Verify resumable YenJob matches eager & classic oracle on the filtered result set.
        let mut charge = super::super::super::ctx::OwnedCharge::new(&ctx, 0).unwrap();
        let mut search =
            super::super::SearchContext::open(&ctx, spec, ChargedPatternEdges::new(), &mut charge)
                .unwrap();
        let mut job = YenJob::open(spec, &mut search, s, t);
        let mut got_job = Vec::new();
        while let Some(found) = job
            .next_path(&ctx, spec, &mut search, &mut charge, 0)
            .unwrap()
        {
            got_job.push((found.edges, found.len, found.cost));
        }
        let mut expected_job = Vec::new();
        if spec.min_len == 0 && s == t {
            expected_job.push((Vec::new(), 0usize, 0.0f64));
        }
        let mut best: Option<Cost> = None;
        for (edges, cost) in &want {
            let len_u32 = edges.len() as u32;
            match spec.algorithm {
                Algorithm::AllShortest => {
                    if spec.min_len == 0 && s == t {
                        break;
                    }
                    if let Some(b) = best
                        && *cost > b
                    {
                        break;
                    }
                    if len_u32 < spec.min_len || spec.max_len.is_some_and(|m| len_u32 > m) {
                        continue;
                    }
                    if best.is_none() {
                        best = Some(*cost);
                    }
                    expected_job.push((edges.clone(), edges.len(), cost.hi));
                }
                Algorithm::KShortest => {
                    if expected_job.len() >= spec.k {
                        break;
                    }
                    if len_u32 < spec.min_len || spec.max_len.is_some_and(|m| len_u32 > m) {
                        continue;
                    }
                    expected_job.push((edges.clone(), edges.len(), cost.hi));
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(
            got_job, expected_job,
            "resumable YenJob diverged from classic Yen oracle"
        );
        want
    }

    fn run_query_rows_eager(store: &Store, sparql: &str) -> Vec<Vec<String>> {
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let res = query(store.snapshot(), sparql, &opts).unwrap();
        res.test_application_rows()
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|t| t.map_or_else(|| "UNDEF".into(), |v| v.to_string()))
                    .collect()
            })
            .collect()
    }

    fn run_query_rows_cursor(store: &Store, sparql: &str, batch_rows: usize) -> Vec<Vec<String>> {
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let copts = CursorOptions {
            batch_rows,
            ..Default::default()
        };
        let QueryExecution::Select(mut cur) =
            query_cursor(store.snapshot(), sparql, &opts, &copts).unwrap()
        else {
            panic!("expected Select cursor");
        };
        let mut out = Vec::new();
        while let Some(batch) = cur.next_batch().unwrap() {
            for r in 0..batch.len() {
                let mut row = Vec::with_capacity(batch.width());
                for c in 0..batch.width() {
                    let term = batch.term(r, c).unwrap();
                    row.push(term.map_or_else(|| "UNDEF".into(), |t| t.as_term().to_string()));
                }
                out.push(row);
            }
        }
        out
    }

    fn assert_simple_path(edges: &[Edge], s: u64, t: u64) {
        if edges.is_empty() {
            assert_eq!(s, t);
            return;
        }
        assert_eq!(edges[0].from, s, "path must start at s");
        assert_eq!(edges.last().unwrap().to, t, "path must end at t");
        let mut visited: FxHashSet<u64> = FxHashSet::default();
        visited.insert(s);
        for (idx, e) in edges.iter().enumerate() {
            if idx > 0 {
                assert_eq!(edges[idx - 1].to, e.from, "path edges must connect");
            }
            if idx + 1 < edges.len() {
                assert!(
                    visited.insert(e.to),
                    "non-simple path repeated internal vertex {}: {:?}",
                    e.to,
                    edges
                );
            } else if s != t {
                assert!(
                    visited.insert(e.to),
                    "non-simple path repeated target vertex {}: {:?}",
                    e.to,
                    edges
                );
            }
        }
    }

    #[test]
    fn yen_deterministic_tie_order_matches_classic_oracle_and_cursor() {
        // Multi-layer diamond lattice with many tied costs, zero-weight shortcuts, and
        // equal-cost paths of different hop lengths.
        let ttl = format!(
            "@prefix ex: <{EX}> .
             ex:s ex:e ex:a1 {{| ex:w 1.0 |}} ;
                  ex:e ex:a2 {{| ex:w 1.0 |}} ;
                  ex:e ex:a3 {{| ex:w 0.0 |}} .
             ex:a3 ex:e ex:a1 {{| ex:w 1.0 |}} ;
                   ex:e ex:a2 {{| ex:w 1.0 |}} .
             ex:a1 ex:e ex:b1 {{| ex:w 1.0 |}} ;
                   ex:e ex:b2 {{| ex:w 1.0 |}} ;
                   ex:e ex:a2 {{| ex:w 0.0 |}} .
             ex:a2 ex:e ex:b1 {{| ex:w 1.0 |}} ;
                   ex:e ex:b2 {{| ex:w 1.0 |}} ;
                   ex:e ex:a1 {{| ex:w 0.0 |}} .
             ex:b1 ex:e ex:t {{| ex:w 1.0 |}} ;
                   ex:e ex:b2 {{| ex:w 0.0 |}} .
             ex:b2 ex:e ex:t {{| ex:w 1.0 |}} ;
                   ex:e ex:b1 {{| ex:w 0.0 |}} ."
        );
        let store = load_ttl(&ttl);
        let snap = store.snapshot();
        let s_id = snap.lookup_iri(&format!("{EX}s")).unwrap().0;
        let t_id = snap.lookup_iri(&format!("{EX}t")).unwrap().0;

        // Weighted kShortest (unbounded and bounded) + weighted allShortest with maxLength.
        let s_iri = format!("{EX}s");
        let t_iri = format!("{EX}t");
        let w_iri = format!("{EX}w");
        let preds = vec![(format!("{EX}e"), Direction::Forward)];
        for (alg, max_len, k) in [
            (Algorithm::KShortest, None, 30),
            (Algorithm::KShortest, Some(4), 30),
            (Algorithm::AllShortest, Some(5), 100),
        ] {
            let spec = make_spec(
                &snap,
                alg,
                &s_iri,
                &t_iri,
                &preds,
                Some(&w_iri),
                1,
                max_len,
                k,
            );
            let paths = assert_yen_tri_parity(&store, &spec, &s_iri, &t_iri, 40);
            assert!(paths.len() >= 10, "expected rich tie set");
            for w in paths.windows(2) {
                assert!(w[0].1 <= w[1].1, "costs must be non-decreasing");
            }
            for (edges, _) in &paths {
                assert_simple_path(edges, s_id, t_id);
            }
        }

        // End-to-end SPARQL eager vs resumable cursor (batch_rows=1 and batch_rows=8) exact order.
        let sparql = format!(
            "PREFIX ex: <{EX}>
             PREFIX path: <{PATH_NS}>
             SELECT ?pi ?ei ?es ?ep ?eo ?len ?cost WHERE {{
               SERVICE path:search {{
                 [] path:source ex:s ; path:target ex:t ;
                    path:predicate ex:e ; path:weight ex:w ;
                    path:algorithm path:kShortest ; path:k 25 ;
                    path:pathIndex ?pi ; path:edgeIndex ?ei ;
                    path:edgeSubject ?es ; path:edgePredicate ?ep ; path:edgeObject ?eo ;
                    path:length ?len ; path:cost ?cost .
               }}
             }}"
        );
        let eager = run_query_rows_eager(&store, &sparql);
        assert_eq!(eager, run_query_rows_cursor(&store, &sparql, 1));
        assert_eq!(eager, run_query_rows_cursor(&store, &sparql, 8));
        assert!(!eager.is_empty());
    }

    #[test]
    fn yen_parallel_edges_forward_and_bidirectional_match_oracle_and_cursor() {
        let ttl = format!(
            "@prefix ex: <{EX}> .
             ex:s ex:p1 ex:m {{| ex:w 1.0 |}} ;
                  ex:p2 ex:m {{| ex:w 1.0 |}} ;
                  ex:p3 ex:m {{| ex:w 2.5 |}} .
             ex:m ex:p1 ex:s {{| ex:w 1.0 |}} ;
                  ex:p1 ex:t {{| ex:w 1.0 |}} ;
                  ex:p2 ex:t {{| ex:w 1.5 |}} ;
                  ex:p3 ex:t {{| ex:w 1.0 |}} .
             ex:t ex:p1 ex:m {{| ex:w 1.0 |}} .
             ex:s ex:p1 ex:n {{| ex:w 1.0 |}} .
             ex:n ex:p2 ex:m {{| ex:w 0.5 |}} ;
                  ex:p1 ex:t {{| ex:w 2.0 |}} ;
                  ex:p2 ex:t {{| ex:w 2.0 |}} ."
        );
        let store = load_ttl(&ttl);
        let snap = store.snapshot();
        let s_iri = format!("{EX}s");
        let t_iri = format!("{EX}t");
        let w_iri = format!("{EX}w");

        // Multi-predicate parallel edges (unweighted + weighted) and bidirectional parallel edges.
        let pred_sets = [
            vec![
                (format!("{EX}p1"), Direction::Forward),
                (format!("{EX}p2"), Direction::Forward),
                (format!("{EX}p3"), Direction::Forward),
            ],
            vec![
                (format!("{EX}p1"), Direction::Both),
                (format!("{EX}p2"), Direction::Forward),
            ],
        ];
        for preds in pred_sets {
            for weight in [None, Some(w_iri.as_str())] {
                let spec = make_spec(
                    &snap,
                    Algorithm::KShortest,
                    &s_iri,
                    &t_iri,
                    &preds,
                    weight,
                    1,
                    Some(4),
                    30,
                );
                let paths = assert_yen_tri_parity(&store, &spec, &s_iri, &t_iri, 35);
                assert!(paths.len() >= 6);
            }
        }

        let sparql = format!(
            "PREFIX ex: <{EX}>
             PREFIX path: <{PATH_NS}>
             SELECT ?pi ?ei ?es ?ep ?eo ?cost WHERE {{
               SERVICE path:search {{
                 [] path:source ex:s ; path:target ex:t ;
                    path:predicate (ex:p1 path:both) ;
                    path:predicate ex:p2 ;
                    path:predicate ex:p3 ;
                    path:weight ex:w ;
                    path:algorithm path:kShortest ; path:k 20 ;
                    path:pathIndex ?pi ; path:edgeIndex ?ei ;
                    path:edgeSubject ?es ; path:edgePredicate ?ep ; path:edgeObject ?eo ;
                    path:cost ?cost .
               }}
             }}"
        );
        let eager = run_query_rows_eager(&store, &sparql);
        assert_eq!(eager, run_query_rows_cursor(&store, &sparql, 1));
    }

    #[test]
    fn yen_start_equals_target_virtual_endpoint_and_simple_cycles() {
        // Self-loop + multiple overlapping simple cycles + figure-8 chords that must NOT
        // produce non-simple walks.
        let ttl = format!(
            "@prefix ex: <{EX}> .
             ex:s ex:e ex:s {{| ex:w 3.0 |}} ;
                  ex:e ex:a {{| ex:w 1.0 |}} ;
                  ex:e ex:b {{| ex:w 1.0 |}} ;
                  ex:alt ex:a {{| ex:w 1.0 |}} .
             ex:a ex:e ex:s {{| ex:w 1.0 |}} ;
                  ex:e ex:b {{| ex:w 1.0 |}} ;
                  ex:e ex:c {{| ex:w 0.5 |}} .
             ex:b ex:e ex:s {{| ex:w 1.0 |}} ;
                  ex:e ex:a {{| ex:w 1.0 |}} ;
                  ex:e ex:c {{| ex:w 1.0 |}} .
             ex:c ex:e ex:s {{| ex:w 1.0 |}} ;
                  ex:e ex:a {{| ex:w 0.5 |}} ."
        );
        let store = load_ttl(&ttl);
        let snap = store.snapshot();
        let s_iri = format!("{EX}s");
        let w_iri = format!("{EX}w");
        let s_id = snap.lookup_iri(&s_iri).unwrap().0;
        let preds = vec![
            (format!("{EX}e"), Direction::Forward),
            (format!("{EX}alt"), Direction::Forward),
        ];

        for min_len in [0u32, 1u32] {
            for max_len in [None, Some(4u32)] {
                for weight in [None, Some(w_iri.as_str())] {
                    let spec = make_spec(
                        &snap,
                        Algorithm::KShortest,
                        &s_iri,
                        &s_iri,
                        &preds,
                        weight,
                        min_len,
                        max_len,
                        25,
                    );
                    let paths = assert_yen_tri_parity(&store, &spec, &s_iri, &s_iri, 30);
                    assert!(paths.len() >= 8);
                    for (edges, _) in &paths {
                        assert_simple_path(edges, s_id, s_id);
                    }
                }
            }
        }

        // End-to-end SPARQL eager vs resumable cursor for start == target with minLength 0 & 1.
        for min_len in [0, 1] {
            let sparql = format!(
                "PREFIX ex: <{EX}>
                 PREFIX path: <{PATH_NS}>
                 SELECT ?pi ?ei ?es ?ep ?eo ?len ?cost WHERE {{
                   SERVICE path:search {{
                     [] path:source ex:s ; path:target ex:s ;
                        path:predicate ex:e ; path:predicate ex:alt ;
                        path:weight ex:w ;
                        path:algorithm path:kShortest ; path:k 15 ;
                        path:minLength {min_len} ; path:maxLength 4 ;
                        path:pathIndex ?pi ; path:edgeIndex ?ei ;
                        path:edgeSubject ?es ; path:edgePredicate ?ep ; path:edgeObject ?eo ;
                        path:length ?len ; path:cost ?cost .
                   }}
                 }}"
            );
            let eager = run_query_rows_eager(&store, &sparql);
            assert_eq!(eager, run_query_rows_cursor(&store, &sparql, 1));
            assert!(!eager.is_empty());
        }
    }

    #[test]
    fn yen_length_limits_and_exact_weighted_prefix_accumulation() {
        // Mix of wide-ratio weights (1e-5 to 1e5) and precision-sensitive weights
        // (1.0 vs 1.000000000001) exercising exact forward PrefixCost accumulation over 0..dev_idx.
        let ttl = format!(
            "@prefix ex: <{EX}> .
             ex:s  ex:e ex:n1 {{| ex:w 100000.0 |}} ;
                   ex:e ex:m1 {{| ex:w 1.0 |}} .
             ex:n1 ex:e ex:n2 {{| ex:w 0.00001 |}} ;
                   ex:e ex:n3 {{| ex:w 0.00002 |}} .
             ex:n2 ex:e ex:n4 {{| ex:w 0.00001 |}} ;
                   ex:e ex:t  {{| ex:w 0.00003 |}} .
             ex:n3 ex:e ex:n4 {{| ex:w 0.00001 |}} ;
                   ex:e ex:t  {{| ex:w 0.00001 |}} .
             ex:n4 ex:e ex:t  {{| ex:w 0.00001 |}} .
             ex:m1 ex:e ex:m2 {{| ex:w 1.000000000001 |}} ;
                   ex:e ex:m3 {{| ex:w 1.0 |}} .
             ex:m2 ex:e ex:m4 {{| ex:w 1.0 |}} ;
                   ex:e ex:t  {{| ex:w 2.0 |}} .
             ex:m3 ex:e ex:m4 {{| ex:w 1.000000000001 |}} ;
                   ex:e ex:t  {{| ex:w 2.000000000001 |}} .
             ex:m4 ex:e ex:t  {{| ex:w 1.0 |}} ;
                   ex:e ex:m5 {{| ex:w 0.5 |}} .
             ex:m5 ex:e ex:t  {{| ex:w 0.5 |}} ."
        );
        let store = load_ttl(&ttl);
        let snap = store.snapshot();
        let s_iri = format!("{EX}s");
        let t_iri = format!("{EX}t");
        let w_iri = format!("{EX}w");
        let preds = vec![(format!("{EX}e"), Direction::Forward)];

        for (alg, min_len, max_len, k) in [
            (Algorithm::KShortest, 2, Some(4), 25),
            (Algorithm::KShortest, 3, Some(5), 25),
            (Algorithm::KShortest, 4, Some(4), 25),
            (Algorithm::AllShortest, 1, Some(4), 100),
            (Algorithm::AllShortest, 4, Some(5), 100),
        ] {
            let spec = make_spec(
                &snap,
                alg,
                &s_iri,
                &t_iri,
                &preds,
                Some(&w_iri),
                min_len,
                max_len,
                k,
            );
            let paths = assert_yen_tri_parity(&store, &spec, &s_iri, &t_iri, 30);
            assert!(!paths.is_empty());
        }

        // End-to-end SPARQL eager vs cursor for both kShortest and bounded weighted allShortest.
        for alg_clause in [
            "path:algorithm path:kShortest ; path:k 15 ; path:minLength 3 ; path:maxLength 5",
            "path:algorithm path:allShortest ; path:minLength 1 ; path:maxLength 5",
        ] {
            let sparql = format!(
                "PREFIX ex: <{EX}>
                 PREFIX path: <{PATH_NS}>
                 SELECT ?pi ?ei ?es ?ep ?eo ?len ?cost WHERE {{
                   SERVICE path:search {{
                     [] path:source ex:s ; path:target ex:t ;
                        path:predicate ex:e ; path:weight ex:w ;
                        {alg_clause} ;
                        path:pathIndex ?pi ; path:edgeIndex ?ei ;
                        path:edgeSubject ?es ; path:edgePredicate ?ep ; path:edgeObject ?eo ;
                        path:length ?len ; path:cost ?cost .
                   }}
                 }}"
            );
            let eager = run_query_rows_eager(&store, &sparql);
            assert_eq!(eager, run_query_rows_cursor(&store, &sparql, 1));
            assert!(!eager.is_empty());
        }
    }

    #[test]
    fn yen_ladder_shared_prefixes_and_prefix_trie_memory_charging() {
        // 8-rung ladder with 2^8 = 256 simple paths sharing long prefixes.
        let mut ttl = format!("@prefix ex: <{EX}> .\n");
        for i in 0..8 {
            let u = if i == 0 {
                "ex:s".to_string()
            } else {
                format!("ex:v{i}")
            };
            let v = if i == 7 {
                "ex:t".to_string()
            } else {
                format!("ex:v{}", i + 1)
            };
            ttl.push_str(&format!(
                "{u} ex:e ex:u{i} {{| ex:w 1.0 |}} ; ex:e ex:d{i} {{| ex:w 1.1 |}} .\n"
            ));
            ttl.push_str(&format!("ex:u{i} ex:e {v} {{| ex:w 1.0 |}} .\n"));
            ttl.push_str(&format!("ex:d{i} ex:e {v} {{| ex:w 1.0 |}} .\n"));
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();
        let s_iri = format!("{EX}s");
        let t_iri = format!("{EX}t");
        let w_iri = format!("{EX}w");
        let s_id = snap.lookup_iri(&s_iri).unwrap().0;
        let t_id = snap.lookup_iri(&t_iri).unwrap().0;
        let preds = vec![(format!("{EX}e"), Direction::Forward)];

        let spec = make_spec(
            &snap,
            Algorithm::KShortest,
            &s_iri,
            &t_iri,
            &preds,
            Some(&w_iri),
            1,
            None,
            40,
        );
        let paths = assert_yen_tri_parity(&store, &spec, &s_iri, &t_iri, 40);
        assert_eq!(paths.len(), 40);
        for (edges, _) in &paths {
            assert_simple_path(edges, s_id, t_id);
        }

        // Verify YenJob retained_bytes accounts for the prefix trie and enforces tight memory limits.
        let ctx = Arc::new(Ctx::new(snap.clone()));
        let mut charge = super::super::super::ctx::OwnedCharge::new(&ctx, 0).unwrap();
        let mut search =
            super::super::SearchContext::open(&ctx, &spec, ChargedPatternEdges::new(), &mut charge)
                .unwrap();
        let mut job = YenJob::open(&spec, &mut search, s_id, t_id);
        let mut count = 0usize;
        while job
            .next_path(&ctx, &spec, &mut search, &mut charge, 0)
            .unwrap()
            .is_some()
        {
            count += 1;
        }
        assert_eq!(count, 40);
        let retained_after_40 = job.retained_bytes();
        assert!(
            retained_after_40 > 0,
            "YenJob must retain and charge prefix trie + candidate state"
        );

        // With a memory cap below retained_after_40, YenJob must refuse cleanly with BudgetExceeded.
        let mut tight_ctx = Ctx::new(snap);
        tight_ctx.mem_limit = tight_ctx.live_bytes() + (retained_after_40 / 2).max(1024);
        let tight_ctx = Arc::new(tight_ctx);
        let mut tight_charge = super::super::super::ctx::OwnedCharge::new(&tight_ctx, 0).unwrap();
        let mut tight_search = super::super::SearchContext::open(
            &tight_ctx,
            &spec,
            ChargedPatternEdges::new(),
            &mut tight_charge,
        )
        .unwrap();
        let mut tight_job = YenJob::open(&spec, &mut tight_search, s_id, t_id);
        let mut hit_budget = false;
        loop {
            match tight_job.next_path(&tight_ctx, &spec, &mut tight_search, &mut tight_charge, 0) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(Error::BudgetExceeded { .. }) => {
                    hit_budget = true;
                    break;
                }
                Err(other) => panic!("unexpected error under tight memory cap: {other}"),
            }
        }
        assert!(hit_budget, "tight memory cap must trigger BudgetExceeded");
    }

    #[test]
    fn eager_yen_trie_pre_admits_map_and_high_degree_branch_growth() {
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();

        // 1. Map and node-vector growth: charge matches retained_bytes exactly across
        //    hundreds of distinct nodes and captures transient reallocation peaks.
        let ctx = Ctx::new(snap.clone());
        let baseline = ctx.live_bytes();
        let mut trie_charge = ctx.charge(0).unwrap();
        let mut trie = YenPrefixTrie::default();
        let mut trie_bytes = 0u64;
        let chain: Vec<Edge> = (0..512u64)
            .map(|i| Edge {
                from: i + 1,
                to: i + 2,
                p: 1,
                rev: false,
            })
            .collect();
        trie_bytes = trie
            .insert_from(&ctx, 0, &chain, &mut trie_charge, trie_bytes)
            .unwrap();
        trie_charge.resize(trie_bytes).unwrap();
        assert_eq!(trie_bytes, trie.retained_bytes());
        assert_eq!(ctx.live_bytes(), baseline + trie.retained_bytes());
        assert!(
            ctx.mem_peak() > ctx.live_bytes(),
            "capacity-aware pre-admission must admit old + new buffers during growth (peak={}, live={})",
            ctx.mem_peak(),
            ctx.live_bytes()
        );

        // 2. High-degree branch-vector growth at node 0: exercises `extra_edges` map
        //    first allocation, branch `Vec<Edge>` first allocation, and repeated doublings.
        let mut prev_bytes = trie_bytes;
        for i in 0..512u64 {
            let branch = [Edge {
                from: 1,
                to: 10_000 + i,
                p: 2 + i,
                rev: false,
            }];
            trie_bytes = trie
                .insert_from(&ctx, 0, &branch, &mut trie_charge, trie_bytes)
                .unwrap();
            trie_charge.resize(trie_bytes).unwrap();
            assert_eq!(trie_bytes, trie.retained_bytes());
            assert_eq!(ctx.live_bytes(), baseline + trie_bytes);
        }
        assert!(
            trie_bytes > prev_bytes,
            "high-degree branch vector growth must increase admitted bytes"
        );
        prev_bytes = trie_bytes;
        drop(trie_charge);
        assert_eq!(ctx.live_bytes(), baseline);

        // 3. Tight memory limit refuses BEFORE a map or branch-vector growth allocates,
        //    leaving the trie cleanly bounded.
        let mut tight = Ctx::new(snap);
        tight.mem_limit = tight.live_bytes() + (prev_bytes / 3).max(4096);
        let mut tight_charge = tight.charge(0).unwrap();
        let mut tight_trie = YenPrefixTrie::default();
        let mut tight_bytes = 0u64;
        let mut refused = false;
        for i in 0..512u64 {
            let branch = [Edge {
                from: 1,
                to: 20_000 + i,
                p: 3 + i,
                rev: false,
            }];
            match tight_trie.insert_from(&tight, 0, &branch, &mut tight_charge, tight_bytes) {
                Ok(next) => {
                    tight_bytes = next;
                    tight_charge.resize(tight_bytes).unwrap();
                    assert!(tight.live_bytes() <= tight.mem_limit);
                }
                Err(Error::BudgetExceeded(_)) => {
                    refused = true;
                    break;
                }
                Err(other) => panic!("unexpected error during tight trie growth: {other}"),
            }
        }
        assert!(
            refused,
            "tight memory cap must refuse eager trie growth before exceeding mem_limit"
        );
    }

    #[test]
    fn eager_yen_trie_insert_and_fill_banned_edges_poll_cancellation() {
        use std::sync::atomic::Ordering;

        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();

        // 1. Long path insertion polls across chunks and aborts immediately when cancelled.
        let ctx = Ctx::new(snap.clone());
        let mut charge = ctx.charge(0).unwrap();
        let mut trie = YenPrefixTrie::default();
        let long_path: Vec<Edge> = (0..10_000u64)
            .map(|i| Edge {
                from: i + 1,
                to: i + 2,
                p: 1,
                rev: false,
            })
            .collect();
        let c0 = super::super::super::ctx::CHECKS.with(Cell::get);
        let bytes = trie
            .insert_from(&ctx, 0, &long_path, &mut charge, 0)
            .unwrap();
        let insert_polls = super::super::super::ctx::CHECKS.with(Cell::get) - c0;
        assert!(
            insert_polls >= 3,
            "inserting 10,000-edge path into trie must poll >= 3 times, got {insert_polls}"
        );
        charge.resize(bytes).unwrap();

        let cancel_ctx = Ctx::new(snap.clone());
        cancel_ctx.cancel.store(true, Ordering::Relaxed);
        let mut cancel_charge = cancel_ctx.charge(0).unwrap();
        let mut cancel_trie = YenPrefixTrie::default();
        let c1 = super::super::super::ctx::CHECKS.with(Cell::get);
        assert!(matches!(
            cancel_trie.insert_from(&cancel_ctx, 0, &long_path, &mut cancel_charge, 0),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            super::super::super::ctx::CHECKS.with(Cell::get) - c1,
            1,
            "cancelled trie insertion must abort on the first poll"
        );

        // 2. High-degree branch node `fill_banned_edges_fx` polls across chunks and aborts
        //    immediately when cancelled.
        let bctx = Ctx::new(snap);
        let mut bcharge = bctx.charge(0).unwrap();
        let mut btrie = YenPrefixTrie::default();
        let mut bbytes = 0u64;
        for i in 0..9_000u64 {
            let edge = [Edge {
                from: 1,
                to: 100 + i,
                p: 1,
                rev: false,
            }];
            bbytes = btrie
                .insert_from(&bctx, 0, &edge, &mut bcharge, bbytes)
                .unwrap();
        }
        bcharge.resize(bbytes).unwrap();

        let mut banned = FxHashSet::default();
        let c2 = super::super::super::ctx::CHECKS.with(Cell::get);
        btrie.fill_banned_edges_fx(&bctx, 0, &mut banned).unwrap();
        let fill_polls = super::super::super::ctx::CHECKS.with(Cell::get) - c2;
        assert_eq!(banned.len(), 9_000);
        assert!(
            fill_polls >= 3,
            "filling 9,000 banned edges must poll >= 3 times, got {fill_polls}"
        );

        bctx.cancel.store(true, Ordering::Relaxed);
        let c3 = super::super::super::ctx::CHECKS.with(Cell::get);
        assert!(matches!(
            btrie.fill_banned_edges_fx(&bctx, 0, &mut banned),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            super::super::super::ctx::CHECKS.with(Cell::get) - c3,
            1,
            "cancelled fill_banned_edges_fx must abort on the first poll"
        );
    }
}
