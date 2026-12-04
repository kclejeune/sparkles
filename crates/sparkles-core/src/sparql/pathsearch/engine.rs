//! Eager/batch path-search engine (`Engine<'a>`) and `pub fn run(...)` entrypoint
//! (used for `path:limit` searches and direct callers). Delegates BFS, Dijkstra, and
//! length-bounded Dijkstra cores to [`super::algorithms`].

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
    Algorithm, Bans, BoundedTreeOutcome, Budget, ChargedTree, Cost, DegreeCount, Edge, Found,
    HUB_BYTES, HbMap, Lane, NODE_BYTES, Neighbours, NoopCharge, PathSearchSpec, PatternEdges,
    PrefixCost, RANK_BYTES, ReverseHopTree, STEP_BYTES, Side, SpurPath, Step, VIRT, bad,
    degree_count, join_halves, push_vec, reconstruct_bounded, scan_lane_charged, vec_bytes,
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
        let sinks = populate_lanes(ctx, spec, &mut succ, &mut pred)?;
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
                scan_lane_charged(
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
                    None::<(&mut NoopCharge, u64)>,
                )?;
            }
            if !succ && (s.lane.pattern || s.lane.subject_side) {
                filter_non_literal_predecessors(self.ctx, out, start)?;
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
                filter_non_literal_predecessors(self.ctx, out, start)?;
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
        targets: Option<&[u64]>,
        all: bool,
        close: bool,
    ) -> Result<ChargedTree> {
        let mut backend = EngineUnboundedBackend(self);
        let mut noop = NoopCharge;
        bfs_core(
            &mut backend,
            root,
            forward,
            targets,
            all,
            close,
            &mut noop,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dijkstra(
        &self,
        root: u64,
        forward: bool,
        targets: Option<&[u64]>,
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
            targets,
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
        let mut a: Vec<(Vec<Edge>, Cost)> = vec![(first, first_cost)];
        let mut seen: FxHashSet<Vec<Edge>> = FxHashSet::default();
        seen.insert(a[0].0.clone());
        let mut heap: BinaryHeap<Reverse<(Cost, usize, u64)>> = BinaryHeap::new();
        let mut cands: FxHashMap<u64, (Vec<Edge>, Cost)> = FxHashMap::default();
        let mut seq = 0u64;
        loop {
            let (cur, cost) = a.last().cloned().unwrap();
            let real_edges: Vec<Edge> = cur.iter().map(|e| e.map(real)).collect();
            if !accept(&real_edges, cost)? {
                return Ok(());
            }
            let nodes: Vec<u64> = std::iter::once(s).chain(cur.iter().map(|e| e.to)).collect();
            let track_prefix = self.spec.weighted() && budget.is_some();
            let mut prefix_cost = Cost::ZERO;
            let (mut prefix_wmin, mut prefix_wmax) = (f64::INFINITY, 0.0f64);
            for i in 0..cur.len() {
                let step_budget = match budget {
                    Some(m) if m <= i as u32 => break,
                    Some(m) => Some(m - i as u32),
                    None => None,
                };
                if i > 0 && track_prefix {
                    let w = self.weight(&cur[i - 1].map(real))?;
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
                if let Some((sp, _, sp_charge)) = self.spur(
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
                        let c = self.exact_cost(&path, real)?;
                        cands.insert(seq, (path, c));
                        heap.push(Reverse((c, len, seq)));
                        seq += 1;
                        self.charge.add(len as u64 * 32)?;
                    }
                    drop(sp_charge);
                }
            }
            let Some(Reverse((_, _, id))) = heap.pop() else {
                return Ok(());
            };
            a.push(cands.remove(&id).unwrap());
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
        let tvec: Vec<u64> = targets.set.iter().copied().collect();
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
                        (!targets.any).then_some(tvec.as_slice()),
                        all,
                        close,
                        None,
                        None,
                        s,
                    )?;
                    (tree, Some(cost))
                } else {
                    let tree = eng.bfs(
                        s,
                        true,
                        (!targets.any).then_some(tvec.as_slice()),
                        all,
                        close,
                    )?;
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
