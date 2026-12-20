//! Core path-search types: steps, edges, trees, double-double costs, Pareto frontiers,
//! index lanes, and bounded-path reconstruction.

use super::{ChargedBoundedTree, HbMap, ReverseAlternatives, VIRT, WIDE_WEIGHTS};
use crate::error::Result;
use crate::id::Id;
use crate::index::Perm;
use crate::sparql::ctx::{Charge, Ctx};
use crate::sparql::plan::GraphFilter;
use crate::sparql::table::{Table, VarId};
use rustc_hash::FxHashMap;
#[cfg(test)]
use rustc_hash::FxHashSet;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::rc::Rc;

/// A neighbour: the node, the edge's predicate, and whether the stored triple runs
/// against the path (its subject is the later node).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Step {
    pub(super) node: u64,
    pub(super) p: u64,
    pub(super) rev: bool,
}

/// The number of edges a scan read.
pub(super) struct Count(pub(super) usize);

/// An edge of a path, from `from` to `to` in path order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Edge {
    pub(super) from: u64,
    pub(super) to: u64,
    pub(super) p: u64,
    pub(super) rev: bool,
}

impl Edge {
    /// Construct an edge oriented in path order between expanded node `u` and step `st`
    /// landing at `y` (`u -> y` when `forward`, `y -> u` when backward).
    #[inline]
    pub(super) fn oriented(u: u64, y: u64, st: Step, forward: bool) -> Edge {
        let (from, to) = if forward { (u, y) } else { (y, u) };
        Edge {
            from,
            to,
            p: st.p,
            rev: st.rev,
        }
    }

    /// The stored triple.
    pub(super) fn triple(&self) -> (u64, u64, u64) {
        if self.rev {
            (self.to, self.p, self.from)
        } else {
            (self.from, self.p, self.to)
        }
    }
    pub(super) fn map(self, f: impl Fn(u64) -> u64) -> Edge {
        Edge {
            from: f(self.from),
            to: f(self.to),
            ..self
        }
    }
}

/// A link of a search tree: the node one edge nearer the root.
#[derive(Clone, Copy, Debug)]
pub(super) struct Parent {
    pub(super) node: u64,
    pub(super) p: u64,
    pub(super) rev: bool,
}

/// The parents of the nodes a search reached. In a forward tree a parent precedes its
/// node on the path, in a backward tree it follows it.
#[cfg(test)]
pub(super) struct Tree {
    pub(super) root: u64,
    pub(super) forward: bool,
    /// node → (first parent, BFS level)
    pub(super) first: FxHashMap<u64, (Parent, u32)>,
    /// further parents of the same level or cost
    pub(super) extra: FxHashMap<u64, Vec<Parent>>,
    /// the nodes reached, with their level, in the order the search finished them: by
    /// level and id (breadth first) or by cost (Dijkstra)
    pub(super) order: Vec<(u64, u32)>,
}

/// The work of one path enumeration, checked against the query's deadline and
/// cancellation every 4096 units.
pub(super) struct Budget<'c> {
    pub(super) steps: u64,
    pub(super) check: &'c dyn Fn() -> Result<()>,
}

impl Budget<'_> {
    pub(super) fn tick(&mut self) -> Result<()> {
        self.steps += 1;
        if self.steps.is_multiple_of(4096) {
            (self.check)()?;
        }
        Ok(())
    }
}

/// What `Tree::paths` needs to skip parents that cannot reach the root: the cost of
/// each node and the position at which the search settled it.
#[cfg(test)]
pub(super) struct Prune<'a> {
    pub(super) cost: &'a FxHashMap<u64, Cost>,
    pub(super) rank: FxHashMap<u64, u32>,
}

#[cfg(test)]
impl Tree {
    pub(super) fn new(root: u64, forward: bool) -> Tree {
        Tree {
            root,
            forward,
            first: FxHashMap::default(),
            extra: FxHashMap::default(),
            order: Vec::new(),
        }
    }
    /// The position of each node in the order the search settled it.
    pub(super) fn ranks(&self) -> FxHashMap<u64, u32> {
        self.order
            .iter()
            .enumerate()
            .map(|(i, &(n, _))| (n, i as u32))
            .collect()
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

    /// The paths between the root and `m` through the recorded parents, at most `cap`,
    /// each in path order.
    pub(super) fn paths(
        &self,
        m: u64,
        all: bool,
        cap: usize,
        prune: Option<&Prune>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<Vec<Edge>>> {
        // with one parent per node the parents form a tree, and every one reaches the root
        let prune = prune.filter(|_| all);
        let rank_of = |n: u64| prune.and_then(|p| p.rank.get(&n).copied()).unwrap_or(0);
        let mut out = Vec::new();
        if cap == 0 || !self.contains(m) {
            return Ok(out);
        }
        let mut stack: Vec<(u64, usize)> = vec![(m, 0)];
        // low[j] is the least rank of the nodes stack[0..=j]
        let mut low: Vec<u32> = vec![rank_of(m)];
        let mut links: Vec<(u64, Parent)> = Vec::new();
        // zero-weight edges can make nodes parents of each other, so a parent already
        // on the path is skipped
        let mut on: FxHashSet<u64> = FxHashSet::default();
        on.insert(m);
        let mut budget = Budget { steps: 0, check };
        while let Some(top) = stack.last_mut() {
            budget.tick()?;
            let x = top.0;
            if x == self.root {
                let edges: Vec<Edge> = if self.forward {
                    links
                        .iter()
                        .rev()
                        .map(|(x, q)| Edge {
                            from: q.node,
                            to: *x,
                            p: q.p,
                            rev: q.rev,
                        })
                        .collect()
                } else {
                    links
                        .iter()
                        .map(|(x, q)| Edge {
                            from: *x,
                            to: q.node,
                            p: q.p,
                            rev: q.rev,
                        })
                        .collect()
                };
                out.push(edges);
                stack.pop();
                low.pop();
                links.pop();
                on.remove(&x);
                if out.len() >= cap {
                    break;
                }
                continue;
            }
            let i = top.1;
            top.1 += 1;
            match self.parent_at(x, i, all) {
                Some(q) if on.contains(&q.node) && q.node != self.root => {}
                Some(q) => {
                    let low_top = low.last().copied().unwrap_or(0);
                    if let Some(pr) = prune
                        && !self.escapes(x, q.node, &on, low_top, pr, &mut budget)?
                    {
                        continue;
                    }
                    links.push((x, q));
                    stack.push((q.node, 0));
                    low.push(low_top.min(rank_of(q.node)));
                    on.insert(q.node);
                }
                None => {
                    stack.pop();
                    low.pop();
                    links.pop();
                    on.remove(&x);
                }
            }
        }
        Ok(out)
    }

    /// Whether parent `q` of `x` reaches the root through recorded parents without a
    /// node of `on`. A parent the search settled before every node on the path, whose
    /// least rank is `low`, escapes at once, because its first parents were settled
    /// still earlier. Costs never rise toward the root, so a cheaper parent escapes at
    /// once too, through its first parents. Otherwise the recorded parents are searched,
    /// and each parent the search examines counts against the deadline.
    fn escapes(
        &self,
        x: u64,
        q: u64,
        on: &FxHashSet<u64>,
        low: u32,
        pr: &Prune,
        budget: &mut Budget<'_>,
    ) -> Result<bool> {
        let cost = pr.cost;
        if q == self.root {
            return Ok(true);
        }
        // first parents were settled before their nodes, so the chain of first parents
        // from a node settled before every node on the path stays off the path
        if pr.rank.get(&q).is_some_and(|&r| r < low) {
            return Ok(true);
        }
        let (Some(&c), Some(&cq)) = (cost.get(&x), cost.get(&q)) else {
            return Ok(true);
        };
        if cq < c {
            return Ok(true);
        }
        let mut seen: FxHashSet<u64> = FxHashSet::default();
        seen.insert(q);
        let mut todo = vec![q];
        while let Some(z) = todo.pop() {
            let mut i = 0;
            while let Some(p) = self.parent_at(z, i, true) {
                i += 1;
                budget.tick()?;
                let y = p.node;
                if y == self.root {
                    return Ok(true);
                }
                if on.contains(&y) {
                    continue;
                }
                match cost.get(&y) {
                    Some(&cy) if cy < c => return Ok(true),
                    None => return Ok(true),
                    _ => {}
                }
                if seen.insert(y) {
                    todo.push(y);
                }
            }
        }
        Ok(false)
    }
}

/// A sum of non-negative weights kept as a double-double: the rounded sum and the error
/// of rounding it, from Knuth's TwoSum. A search from both ends adds a path's weights from
/// each end, and plain floating point can round the two orders apart enough to rank a
/// dearer path first when the weights differ greatly in size. With about 106 bits the
/// orders agree unless two costs differ by less than about 2^-106 of their size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cost {
    pub(super) hi: f64,
    pub(super) lo: f64,
}

impl Cost {
    pub(super) const ZERO: Cost = Cost { hi: 0.0, lo: 0.0 };

    pub(super) fn of(w: f64) -> Cost {
        // a weight of -0 counts as 0
        Cost {
            hi: w + 0.0,
            lo: 0.0,
        }
    }

    pub(super) const INFINITE: Cost = Cost {
        hi: f64::INFINITY,
        lo: 0.0,
    };

    pub(super) fn add(self, o: Cost) -> Cost {
        if self.hi.is_infinite() || o.hi.is_infinite() {
            return Cost::INFINITE;
        }
        if (self.hi + o.hi).is_finite() {
            return self.sum(o);
        }
        // the rounded parts reach past the largest double, but the rounding errors can
        // bring the sum back under it. Halving is exact, so the halves are added without
        // overflow and the sum doubled, which overflows only when the sum itself rounds
        // past the largest double.
        let half = |c: Cost| Cost {
            hi: c.hi * 0.5,
            lo: c.lo * 0.5,
        };
        let h = half(self).sum(half(o));
        let hi = h.hi * 2.0;
        if !hi.is_finite() {
            return Cost::INFINITE;
        }
        Cost { hi, lo: h.lo * 2.0 }
    }

    /// TwoSum of the rounded parts, the rounding errors added to the error, and Fast2Sum
    /// to renormalize.
    fn sum(self, o: Cost) -> Cost {
        let (a, b) = (self.hi, o.hi);
        // s + e is exactly a + b
        let s = a + b;
        let bb = s - a;
        let e = (a - (s - bb)) + (b - bb) + self.lo + o.lo;
        // |s| ≥ |e|
        let hi = s + e;
        if !hi.is_finite() {
            return Cost::INFINITE;
        }
        // adding +0 turns a -0 into +0, so that equal costs compare equal under `Ord`
        Cost {
            hi,
            lo: e - (hi - s) + 0.0,
        }
    }
}

impl Eq for Cost {}

impl PartialOrd for Cost {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Cost {
    fn cmp(&self, o: &Self) -> Ordering {
        self.hi.total_cmp(&o.hi).then(self.lo.total_cmp(&o.lo))
    }
}

/// Every path of a front half from `front`, the edge `e` and a back half from `back`,
/// given to `emit` until it returns false, which this returns too. Each path counts
/// against `budget`, since the product can be far larger than the halves.
pub(super) fn join_halves(
    front: &[Vec<Edge>],
    e: Edge,
    back: &[Vec<Edge>],
    budget: &mut Budget<'_>,
    emit: &mut dyn FnMut(Vec<Edge>) -> Result<bool>,
) -> Result<bool> {
    for a in front {
        for z in back {
            budget.tick()?;
            let mut p = Vec::with_capacity(a.len() + 1 + z.len());
            p.extend_from_slice(a);
            p.push(e);
            p.extend_from_slice(z);
            if !emit(p)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// A path from `s` with every cycle cut out, so each node appears once. Two halves of a
/// bidirectional search can share a node only through edges of weight zero, so the cut
/// path costs the same.
pub(super) fn without_loops(s: u64, edges: Vec<Edge>) -> Vec<Edge> {
    let mut out: Vec<Edge> = Vec::with_capacity(edges.len());
    // the position in `out` after which each node is reached
    let mut at: FxHashMap<u64, usize> = FxHashMap::default();
    at.insert(s, 0);
    for e in edges {
        if let Some(&i) = at.get(&e.to) {
            for d in out.drain(i..) {
                at.remove(&d.to);
            }
            at.insert(e.to, i);
            continue;
        }
        out.push(e);
        at.insert(e.to, out.len());
    }
    out
}

/// Locate where `(len, cost)` belongs in a Pareto frontier sorted by strictly increasing
/// `len` and strictly decreasing `cost`. Returns `None` when an existing label has
/// `l <= len` and `c <= cost`, `Some((pos, true))` to replace `v[pos]` (same length,
/// strictly cheaper), or `Some((pos, false))` to insert at `pos`.
pub(super) fn pareto_locate(v: &[(u32, Cost)], len: u32, cost: Cost) -> Option<(usize, bool)> {
    let pos = v.partition_point(|&(l, _)| l < len);
    if pos > 0 && v[pos - 1].1 <= cost {
        return None;
    }
    if pos < v.len() && v[pos].0 == len {
        return (cost < v[pos].1).then_some((pos, true));
    }
    Some((pos, false))
}

/// Insert `(len, cost)` into a Pareto frontier, pruning any longer labels with cost
/// `>= cost`. Returns `true` when the label is not dominated and was kept.
#[cfg(test)]
pub(super) fn pareto_insert(v: &mut Vec<(u32, Cost)>, len: u32, cost: Cost) -> bool {
    let Some((pos, replace)) = pareto_locate(v, len, cost) else {
        return false;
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
        return true;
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
    } else {
        v.insert(pos, (len, cost));
    }
    true
}

/// The cheapest label in a Pareto frontier with length `<= max_l`. Because lengths
/// strictly increase and costs strictly decrease, this is the last entry with `l <= max_l`.
#[inline]
pub(super) fn pareto_best_within(v: &[(u32, Cost)], max_l: u32) -> Option<(u32, Cost)> {
    let pos = v.partition_point(|&(l, _)| l <= max_l);
    (pos > 0).then(|| v[pos - 1])
}

#[inline]
pub(super) fn opt_cost_min(a: Option<Cost>, b: Option<Cost>) -> Option<Cost> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
pub(super) fn opt_cost_add(a: Option<Cost>, b: Option<Cost>) -> Option<Cost> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.add(y)),
        _ => None,
    }
}

/// Accumulated prefix cost and positive weight bounds carried into a length-bounded
/// pair or Yen spur search so wide-weight detection and source-order fallback match the
/// full path from the original source.
#[derive(Clone, Copy)]
pub(super) struct PrefixCost {
    pub(super) cost: Cost,
    pub(super) wmin: f64,
    pub(super) wmax: f64,
    pub(super) total_max_len: u32,
}

impl PrefixCost {
    pub(super) const fn zero(total_max_len: u32) -> Self {
        Self {
            cost: Cost::ZERO,
            wmin: f64::INFINITY,
            wmax: 0.0,
            total_max_len,
        }
    }
}

/// Outcome of a one-ended length-bounded weighted search: either a Pareto-pruned parent
/// tree or, for a reverse search where wide weights or overflow occurred alongside at least
/// one branch, the reverse tree together with minimum backward edge distances and
/// recorded branch hops for checking competing routes as rows are requested. Unique-route sources
/// reconstruct directly while sources with a competing route within `max_len` re-solve
/// in source order.
pub(super) enum BoundedTreeOutcome {
    Tree(ChargedBoundedTree),
    ReverseWide {
        order: Vec<(u64, u32)>,
        parent: HbMap<(u64, u32), Parent>,
        bwd_dist: HbMap<u64, u32>,
        alternatives: ReverseAlternatives,
    },
}

/// Whether the ratio of positive edge weights or the budget `max_len` can make
/// double-double `Cost::add` round differently across bidirectional split points.
#[inline]
pub(super) fn bounded_weights_too_wide(max_len: u32, wmin: f64, wmax: f64) -> bool {
    if max_len <= 1 || wmax <= 0.0 || !wmin.is_finite() {
        return false;
    }
    let ratio = wmax / wmin;
    ratio > WIDE_WEIGHTS || (max_len as f64) * ratio > ((1u64 << 51) as f64)
}

/// Reconstruct a single path of `len` edges from `(m, len)` back to `(root, 0)` in a
/// length-indexed parent map, mapping `VIRT` back to `root`.
pub(super) fn reconstruct_bounded(
    ctx: &Ctx,
    root: u64,
    forward: bool,
    parent: &HbMap<(u64, u32), Parent>,
    m: u64,
    len: u32,
) -> Result<Vec<Edge>> {
    let real = |x: u64| if x == VIRT { root } else { x };
    let mut edges = Vec::with_capacity(len as usize);
    let mut cur = m;
    let mut l = len;
    let mut steps = 0usize;
    while l > 0 {
        steps += 1;
        if steps.is_multiple_of(4096) {
            ctx.check()?;
        }
        let q = parent[&(cur, l)];
        let e = if forward {
            Edge {
                from: q.node,
                to: cur,
                p: q.p,
                rev: q.rev,
            }
        } else {
            Edge {
                from: cur,
                to: q.node,
                p: q.p,
                rev: q.rev,
            }
        };
        edges.push(e.map(real));
        cur = q.node;
        l -= 1;
    }
    if forward {
        edges.reverse();
    }
    Ok(edges)
}

/// One index range that holds edges: `perm` with the predicate fixed or not, or the
/// edges of a nested pattern (`pattern`).
#[derive(Clone, Copy)]
pub(super) struct Lane {
    pub(super) perm: Perm,
    pub(super) p: Option<u64>,
    /// the lane is read by the subject of its triples (else by the object), or by the
    /// start of a pattern's edges (else by the end)
    pub(super) subject_side: bool,
    pub(super) pattern: bool,
}

/// A lane of the neighbours on one side, whether its triples run against the path, and
/// whether it skips self-loops (the second side of a predicate followed both ways reads
/// them from the first).
#[derive(Clone, Copy)]
pub(super) struct Side {
    pub(super) lane: Lane,
    pub(super) rev: bool,
    pub(super) skip_self: bool,
}

/// The edges of a nested pattern, by their start and by their end (sorted, distinct).
#[derive(Default)]
pub(super) struct PatternEdges {
    pub(super) by_start: FxHashMap<u64, Vec<u64>>,
    pub(super) by_end: FxHashMap<u64, Vec<u64>>,
}

impl PatternEdges {
    pub(super) fn of(t: &Table, (s, e): (VarId, VarId)) -> PatternEdges {
        let mut out = PatternEdges::default();
        let (Some(sc), Some(ec)) = (t.col_of(s), t.col_of(e)) else {
            return out;
        };
        for i in 0..t.len() {
            let (a, b) = (t.cols[sc][i], t.cols[ec][i]);
            if a.is_undef() || b.is_undef() {
                continue;
            }
            out.by_start.entry(a.0).or_default().push(b.0);
            out.by_end.entry(b.0).or_default().push(a.0);
        }
        for v in out.by_start.values_mut().chain(out.by_end.values_mut()) {
            v.sort_unstable();
            v.dedup();
        }
        out
    }
}

impl Lane {
    /// (key column of the node read, column of the neighbour, column of the predicate)
    pub(super) fn cols(&self) -> (usize, usize, Option<usize>) {
        match (self.p, self.subject_side) {
            // PSO [p, s, o] / POS [p, o, s]
            (Some(_), _) => (1, 2, None),
            // SPO [s, p, o]
            (None, true) => (0, 2, Some(1)),
            // OSP [o, s, p]
            (None, false) => (0, 1, Some(2)),
        }
    }
}

/// How this call's view counts degrees: from the index alone when every quad of the
/// store passes the graph filter, which is one count of the store's graphs per call.
pub(super) fn degree_count(ctx: &Ctx, graph: &GraphFilter) -> Result<DegreeCount> {
    let snap = &ctx.snap;
    let total = snap.count_checked(Perm::Gspo, &[], &|| ctx.check())?;
    if snap.count_checked(Perm::Gspo, &[Id::DEFAULT_GRAPH.0], &|| ctx.check())? == total {
        return Ok(if graph.accepts(Id::DEFAULT_GRAPH.0) {
            DegreeCount::Index
        } else {
            DegreeCount::Zero
        });
    }
    if let GraphFilter::One(g) = graph
        && snap.count_checked(Perm::Gspo, &[*g], &|| ctx.check())? == total
    {
        return Ok(DegreeCount::Index);
    }
    Ok(DegreeCount::Scan)
}

/// What a spur search of Yen's algorithm may not use.
pub(super) struct Bans<'b, BN, BE> {
    pub(super) nodes: &'b BN,
    pub(super) edges: &'b BE,
}

/// The neighbours of each node (and direction) a search looked up.
pub(super) type Neighbours = FxHashMap<(u64, bool), Rc<[Step]>>;
/// Min-heap of `(cost, len, node)` labels for Pareto-pruned bounded search.
pub(super) type BoundedHeap = BinaryHeap<Reverse<(Cost, u32, u64)>>;
/// One spur path returned by `Engine::spur`, with its cost and optional search-scoped charge.
pub(super) type SpurPath<'a> = (Vec<Edge>, f64, Option<Charge<'a>>);

/// A path found: its ends, edges and cost.
pub(super) struct Found {
    pub(super) start: u64,
    pub(super) end: u64,
    /// the edges, when an output needs them (edge variables or weights)
    pub(super) edges: Vec<Edge>,
    pub(super) len: usize,
    pub(super) cost: f64,
}

/// How `path:maxDegree` counts a node's degree.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DegreeCount {
    /// every quad of the store passes the call's graph filter, so the index counts of a
    /// node's ranges, less the skipped predicates and self-loops, are its degree
    Index,
    /// no quad of the store passes the filter, so every degree is 0
    Zero,
    /// rows of other graphs or repeated triples may be counted: an index count that is
    /// not above the limit still proves a node is not a hub, and otherwise the node's
    /// edges are read until one more than the limit is found
    Scan,
}

/// Reconstruct a single path of `len` edges from `(m, len)` back to length 0 without
/// mapping `VIRT` back to a real node id.
pub(super) fn reconstruct_bounded_raw(
    ctx: &Ctx,
    forward: bool,
    parent: &HbMap<(u64, u32), Parent>,
    m: u64,
    len: u32,
) -> Result<Vec<Edge>> {
    let mut edges = Vec::with_capacity(len as usize);
    let mut cur = m;
    let mut l = len;
    let mut steps = 0usize;
    while l > 0 {
        steps += 1;
        if steps.is_multiple_of(4096) {
            ctx.check()?;
        }
        let q = parent[&(cur, l)];
        let e = if forward {
            Edge {
                from: q.node,
                to: cur,
                p: q.p,
                rev: q.rev,
            }
        } else {
            Edge {
                from: cur,
                to: q.node,
                p: q.p,
                rev: q.rev,
            }
        };
        edges.push(e);
        cur = q.node;
        l -= 1;
    }
    if forward {
        edges.reverse();
    }
    Ok(edges)
}

/// Reconstruct a bidirectional bounded path meeting at `m` with `lf` forward edges and
/// `lb` backward edges, keeping `VIRT` unmapped.
pub(super) fn reconstruct_bounded_pair(
    ctx: &Ctx,
    parent: &[HbMap<(u64, u32), Parent>; 2],
    m: u64,
    lf: u32,
    lb: u32,
) -> Result<Vec<Edge>> {
    let combined_len = (lf as usize).saturating_add(lb as usize);
    let mut a = Vec::with_capacity(combined_len);
    let mut cur = m;
    let mut l = lf;
    let mut steps = 0usize;
    while l > 0 {
        steps += 1;
        if steps.is_multiple_of(4096) {
            ctx.check()?;
        }
        let q = parent[0][&(cur, l)];
        a.push(Edge {
            from: q.node,
            to: cur,
            p: q.p,
            rev: q.rev,
        });
        cur = q.node;
        l -= 1;
    }
    a.reverse();
    let mut cur = m;
    let mut l = lb;
    while l > 0 {
        steps += 1;
        if steps.is_multiple_of(4096) {
            ctx.check()?;
        }
        let q = parent[1][&(cur, l)];
        a.push(Edge {
            from: cur,
            to: q.node,
            p: q.p,
            rev: q.rev,
        });
        cur = q.node;
        l -= 1;
    }
    Ok(a)
}
