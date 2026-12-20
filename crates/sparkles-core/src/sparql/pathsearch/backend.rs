//! Unified search backend trait, shared graph helpers (`populate_lanes`,
//! `degree_above_shared`, `lookup_weight_shared`), and unbounded Yen spur core.

use super::{
    Bans, ByteCharge, Count, DegreeCount, Direction, Edge, HbSet, Lane, NoopCharge, PathSearchSpec,
    Side, Step, TreePathIter, VIRT, bad, scan_lane_charged, scan_lane_eager, vec_bytes,
};
use crate::error::Result;
use crate::id::Id;
use crate::index::Perm;
use crate::sparql::ctx::Ctx;
use crate::store::Chunk;
use oxrdf::Term;
use rustc_hash::FxHashSet;
use std::ops::Deref;

/// Membership check shared across eager (`FxHashSet`) and streaming (`HbSet`) ban sets.
pub(super) trait ContainsKey<K> {
    fn contains_key(&self, key: &K) -> bool;
}

impl<K: Eq + std::hash::Hash> ContainsKey<K> for FxHashSet<K> {
    #[inline]
    fn contains_key(&self, key: &K) -> bool {
        self.contains(key)
    }
}

impl<K: Eq + std::hash::Hash> ContainsKey<K> for HbSet<K> {
    #[inline]
    fn contains_key(&self, key: &K) -> bool {
        self.contains(key)
    }
}

/// Zero-cost backend abstraction unifying eager (`Engine`) and streaming (`SearchContext`)
/// graph traversal, visit budgeting, weight lookup, and memory admission.
pub(super) trait SearchBackend {
    type Charge: ByteCharge;
    type Steps: Deref<Target = [Step]>;
    /// Whether this backend polls cancellation on fine-grained inner loops, stale heap
    /// pops, finalization pruning, and checked sorts (true for streaming `SearchContext`
    /// and charged bounded searches; false for eager unbounded `Engine` paths).
    const FINE_POLLS: bool;

    fn ctx(&self) -> &Ctx;
    fn spec(&self) -> &PathSearchSpec;
    fn has_hub_or_sink_filter(&self) -> bool;
    /// Backend-retained bytes plus `outer_bytes` on `charge`.
    /// Eager search-scoped charges start at 0, so they return `outer_bytes`.
    fn base_bytes(&self, outer_bytes: u64) -> u64;
    fn set_roots(
        &mut self,
        roots: &[u64],
        charge: &mut Self::Charge,
        outer_bytes: u64,
    ) -> Result<()>;
    fn visit(&mut self, n: u64) -> Result<()>;
    fn expand(
        &mut self,
        frontier: &[u64],
        succ: bool,
        out: &mut Vec<(u64, Step)>,
        charge: &mut Self::Charge,
        outer_bytes: u64,
    ) -> Result<()>;
    fn neighbours(
        &mut self,
        x: u64,
        succ: bool,
        charge: &mut Self::Charge,
        outer_bytes: u64,
    ) -> Result<Self::Steps>;
    fn weight(&mut self, e: &Edge, charge: &mut Self::Charge, outer_bytes: u64) -> Result<f64>;
    fn path_cost(
        &mut self,
        edges: &[Edge],
        charge: &mut Self::Charge,
        outer_bytes: u64,
    ) -> Result<f64>;
    /// Whether an interior node `y` (not one of the search endpoints) may be passed through:
    /// neither a literal sink nor a hub above `path:maxDegree`.
    fn is_passable_mid(
        &mut self,
        y: u64,
        charge: &mut Self::Charge,
        outer_bytes: u64,
    ) -> Result<bool>;
    /// Called when a new meeting edge is recorded in `dijkstra_pair_all_core`.
    #[inline]
    fn on_meet_edge(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Build the successor and predecessor lane lists from `spec`, polling cancellation on
/// large predicate lists when `poll` is true (streaming `SearchContext`).
pub(super) fn populate_lanes(
    ctx: &Ctx,
    spec: &PathSearchSpec,
    succ: &mut Vec<Side>,
    pred: &mut Vec<Side>,
    poll: bool,
) -> Result<bool> {
    let lane = |p: Option<u64>, subject_side: bool, is_pattern: bool| Lane {
        perm: match (p.is_some(), subject_side) {
            (true, true) => Perm::Pso,
            (true, false) => Perm::Pos,
            (false, true) => Perm::Spo,
            (false, false) => Perm::Osp,
        },
        p,
        subject_side,
        pattern: is_pattern,
    };
    let side = |lane: Lane, rev: bool, skip_self: bool| Side {
        lane,
        rev,
        skip_self,
    };
    let push_primary =
        |succ: &mut Vec<Side>, pred: &mut Vec<Side>, s: Lane, o: Lane, d: Direction| match d {
            Direction::Forward | Direction::Both => {
                succ.push(side(s, false, false));
                pred.push(side(o, false, false));
            }
            Direction::Backward => {
                succ.push(side(o, true, false));
                pred.push(side(s, true, false));
            }
        };
    let push_reverse =
        |succ: &mut Vec<Side>, pred: &mut Vec<Side>, s: Lane, o: Lane, d: Direction| {
            if d == Direction::Both {
                succ.push(side(o, true, true));
                pred.push(side(s, true, true));
            }
        };
    match (&spec.edge_pattern, &spec.predicates) {
        (Some(_), _) => {
            let (s, o, d) = (
                lane(None, true, true),
                lane(None, false, true),
                spec.direction,
            );
            push_primary(succ, pred, s, o, d);
            push_reverse(succ, pred, s, o, d);
        }
        (None, Some(ps)) => {
            for (idx, (&p, &d)) in ps.iter().zip(&spec.directions).enumerate() {
                if poll && idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                push_primary(
                    succ,
                    pred,
                    lane(Some(p), true, false),
                    lane(Some(p), false, false),
                    d,
                );
            }
            for (idx, (&p, &d)) in ps.iter().zip(&spec.directions).enumerate() {
                if poll && idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                push_reverse(
                    succ,
                    pred,
                    lane(Some(p), true, false),
                    lane(Some(p), false, false),
                    d,
                );
            }
        }
        (None, None) => {
            let (s, o, d) = (
                lane(None, true, false),
                lane(None, false, false),
                spec.direction,
            );
            push_primary(succ, pred, s, o, d);
            push_reverse(succ, pred, s, o, d);
        }
    }
    let sinks = succ
        .iter()
        .any(|s: &Side| s.lane.pattern || !s.lane.subject_side)
        || pred
            .iter()
            .any(|s: &Side| s.lane.pattern || s.lane.subject_side);
    Ok(sinks)
}

/// Remove literal predecessors from `out[start..]`: a predecessor's edge leaves it, so a
/// literal is never a valid predecessor (F07 §4.1).
pub(super) fn filter_non_literal_predecessors(
    ctx: &Ctx,
    out: &mut Vec<(u64, Step)>,
    start: usize,
    poll: bool,
) -> Result<()> {
    let snap = &ctx.snap;
    let mut w = start;
    for r in start..out.len() {
        if poll && r.is_multiple_of(4096) {
            ctx.check()?;
        }
        if snap.term_kind(Id(out[r].1.node)) != crate::store::TermKind::Literal {
            out[w] = out[r];
            w += 1;
        }
    }
    out.truncate(w);
    Ok(())
}

/// Shared `path:maxDegree` check for both eager `Engine` and streaming `SearchContext`.
#[allow(clippy::too_many_arguments)]
pub(super) fn degree_above_shared(
    ctx: &Ctx,
    spec: &PathSearchSpec,
    degree: DegreeCount,
    dedup: bool,
    succ: &[Side],
    sweeps: &mut u64,
    pattern_degree: impl Fn(&Side, u64) -> u64,
    x: u64,
    limit: u64,
    poll: bool,
) -> Result<bool> {
    if degree == DegreeCount::Zero {
        return Ok(false);
    }
    let snap = &ctx.snap;
    let mut upper = 0u64;
    for s in succ {
        if s.lane.pattern {
            upper += pattern_degree(s, x);
        } else {
            let key_buf;
            let key: &[u64] = match s.lane.p {
                Some(p) => {
                    key_buf = [p, x];
                    &key_buf
                }
                None => std::slice::from_ref(&x),
            };
            upper += snap.count_checked(s.lane.perm, key, &|| ctx.check())?;
        }
    }
    if upper <= limit {
        return Ok(false);
    }
    if succ.iter().all(|s| s.lane.pattern) {
        return Ok(true);
    }
    if degree == DegreeCount::Index {
        let excl = &spec.exclude;
        let mut less = 0u64;
        for s in succ {
            let lane = &s.lane;
            if lane.p.is_none() {
                let by = if lane.subject_side {
                    Perm::Pso
                } else {
                    Perm::Pos
                };
                for &pe in excl {
                    less += snap.count_checked(by, &[pe, x], &|| ctx.check())?;
                }
            }
            if s.skip_self {
                less += match lane.p {
                    Some(p) => snap.count_checked(Perm::Pso, &[p, x, x], &|| ctx.check())?,
                    None => {
                        let mut loops = snap.count_checked(Perm::Sop, &[x, x], &|| ctx.check())?;
                        for &pe in excl {
                            loops = loops.saturating_sub(snap.count_checked(
                                Perm::Pso,
                                &[pe, x, x],
                                &|| ctx.check(),
                            )?);
                        }
                        loops
                    }
                };
            }
        }
        return Ok(upper.saturating_sub(less) > limit);
    }
    let cap = usize::try_from(limit)
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    let mut out = Count(0);
    for s in succ {
        if s.lane.pattern {
            out.0 = out.0.saturating_add(pattern_degree(s, x) as usize);
        } else if poll {
            scan_lane_charged(
                dedup,
                sweeps,
                ctx,
                spec,
                &s.lane,
                &[x],
                s.rev,
                s.skip_self,
                &mut out,
                cap,
                None::<(&mut NoopCharge, u64)>,
            )?;
        } else {
            scan_lane_eager(
                dedup,
                sweeps,
                ctx,
                spec,
                &s.lane,
                &[x],
                s.rev,
                s.skip_self,
                &mut out,
                cap,
            )?;
        }
        if out.0 >= cap {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Shared edge weight lookup over reifiers. When `strict_decode` is true (eager `Engine`),
/// term and value decoding propagate memory-budget errors via `term_checked_into` /
/// `value_checked`; when false (streaming `SearchContext`), uses `term` / `value`.
pub(super) fn lookup_weight_shared(
    ctx: &Ctx,
    spec: &PathSearchSpec,
    w: Option<u64>,
    (s, p, o): (u64, u64, u64),
    strict_decode: bool,
) -> Result<f64> {
    let default = spec.default_weight;
    let (Some(w), Some(reifies)) = (w, spec.reifies) else {
        return Ok(default);
    };
    let tt = {
        let terms = if strict_decode {
            let decode = ctx.charge(0)?;
            (
                ctx.term_checked_into(Id(s), &decode)?,
                ctx.term_checked_into(Id(p), &decode)?,
                ctx.term_checked_into(Id(o), &decode)?,
            )
        } else {
            (ctx.term(Id(s)), ctx.term(Id(p)), ctx.term(Id(o)))
        };
        let (Some(s), Some(Term::NamedNode(p)), Some(o)) = terms else {
            return Ok(default);
        };
        let s = match s {
            Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
            _ => return Ok(default),
        };
        let tt = Term::Triple(Box::new(oxrdf::Triple::new(s, p, o)));
        let Some(tt) = ctx.snap.lookup_term(&tt) else {
            return Ok(default);
        };
        tt
    };
    let graph = &spec.graph;
    let mut best: Option<f64> = None;
    let mut last_reifier: Option<u64> = None;
    let mut scanned = 0usize;
    let scan_weights = |reifier: u64, best: &mut Option<f64>| -> Result<()> {
        let mut inner_scanned = 0usize;
        let mut handle_weight = |val_id: u64, g: u64| -> Result<()> {
            if !graph.accepts(g) {
                return Ok(());
            }
            let v = if strict_decode {
                ctx.value_checked(Id(val_id))?
                    .as_ref()
                    .and_then(crate::sparql::value::approx_f64)
            } else {
                ctx.value(Id(val_id))
                    .as_ref()
                    .and_then(crate::sparql::value::approx_f64)
            };
            match v {
                Some(v) if v >= 0.0 && v.is_finite() => {
                    *best = Some(best.map_or(v, |b: f64| b.min(v)));
                    Ok(())
                }
                _ => {
                    let t = if strict_decode {
                        ctx.plan_term(Id(val_id))
                    } else {
                        ctx.term(Id(val_id))
                    }
                    .map_or_else(|| "?".to_string(), |t| t.to_string());
                    Err(bad(format!("the weight {t} is not a non-negative number")))
                }
            }
        };
        ctx.snap.scan_checked(
            Perm::Pso,
            &[w, reifier],
            || ctx.check(),
            |c| {
                match c {
                    Chunk::Block(b, s_idx, e_idx) => {
                        for i in s_idx..e_idx {
                            inner_scanned += 1;
                            if inner_scanned.is_multiple_of(4096) {
                                ctx.check()?;
                            }
                            handle_weight(b.cols[2][i], b.cols[3][i])?;
                        }
                    }
                    Chunk::Row(k) => {
                        inner_scanned += 1;
                        if inner_scanned.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        handle_weight(k[2], k[3])?;
                    }
                }
                Ok(true)
            },
        )
    };
    ctx.snap.scan_checked(
        Perm::Pos,
        &[reifies, tt.0],
        || ctx.check(),
        |c| {
            match c {
                Chunk::Block(b, s_idx, e_idx) => {
                    for i in s_idx..e_idx {
                        scanned += 1;
                        if scanned.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        if graph.accepts(b.cols[3][i]) {
                            let r = b.cols[2][i];
                            if last_reifier != Some(r) {
                                last_reifier = Some(r);
                                scan_weights(r, &mut best)?;
                            }
                        }
                    }
                }
                Chunk::Row(k) => {
                    scanned += 1;
                    if scanned.is_multiple_of(4096) {
                        ctx.check()?;
                    }
                    if graph.accepts(k[3]) {
                        let r = k[2];
                        if last_reifier != Some(r) {
                            last_reifier = Some(r);
                            scan_weights(r, &mut best)?;
                        }
                    }
                }
            }
            Ok(true)
        },
    )?;
    Ok(best.unwrap_or(default))
}

/// Either cached neighbour steps (`Rc`/`Arc`) or a freshly expanded `Vec<(u64, Step)>`.
pub(super) enum ExpandedSteps<S> {
    Cached(S),
    Fresh(Vec<(u64, Step)>),
}

impl<S: Deref<Target = [Step]>> ExpandedSteps<S> {
    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            ExpandedSteps::Cached(s) => s.len(),
            ExpandedSteps::Fresh(v) => v.len(),
        }
    }

    #[inline]
    pub(super) fn out_bytes(&self) -> u64 {
        match self {
            ExpandedSteps::Cached(_) => 0,
            ExpandedSteps::Fresh(v) => vec_bytes::<(u64, Step)>(v.capacity()),
        }
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> Step {
        match self {
            ExpandedSteps::Cached(s) => s[idx],
            ExpandedSteps::Fresh(v) => v[idx].1,
        }
    }
}

/// Expand `node` via the neighbour cache when `use_cache` is true (Yen spur searches),
/// otherwise scan it directly into a temporary buffer.
#[inline]
pub(super) fn expand_or_neighbours<B: SearchBackend>(
    backend: &mut B,
    node: u64,
    succ: bool,
    use_cache: bool,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<ExpandedSteps<B::Steps>> {
    if use_cache {
        Ok(ExpandedSteps::Cached(backend.neighbours(
            node,
            succ,
            charge,
            outer_bytes,
        )?))
    } else {
        let mut out_steps = Vec::new();
        backend.expand(&[node], succ, &mut out_steps, charge, outer_bytes)?;
        Ok(ExpandedSteps::Fresh(out_steps))
    }
}

/// Shared Yen spur search for unbounded weighted spurs (pair or cycle) and unweighted
/// spurs (bidirectional BFS with optional `budget`).
#[allow(clippy::too_many_arguments)]
pub(super) fn spur_unbounded_core<B, BN, BE>(
    backend: &mut B,
    from: u64,
    to: u64,
    virt: u64,
    banned_nodes: &BN,
    banned_edges: &BE,
    budget: Option<u32>,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<Option<(Vec<Edge>, f64)>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    if backend.spec().weighted() {
        if to != VIRT && from != to {
            return super::dijkstra::dijkstra_pair_core(
                backend,
                from,
                to,
                Some(banned_nodes),
                Some(banned_edges),
                charge,
                outer_bytes,
            );
        }
        let close = to == VIRT;
        let target_id = if close { virt } else { to };
        let (tree, dist) = super::dijkstra::dijkstra_core(
            backend,
            from,
            true,
            Some([target_id]),
            false,
            close,
            Some(banned_nodes),
            Some(banned_edges),
            virt,
            charge,
            outer_bytes,
        )?;
        let Some(c) = dist.get(&to).map(|c| c.hi) else {
            drop(tree);
            drop(dist);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(None);
        };
        drop(dist);
        let base_t = backend
            .base_bytes(outer_bytes)
            .saturating_add(tree.retained_bytes());
        charge.resize(base_t)?;
        let p = TreePathIter::single_path(backend.ctx(), &tree, to, charge, base_t)?;
        drop(tree);
        charge.resize(
            backend
                .base_bytes(outer_bytes)
                .saturating_add(p.as_ref().map_or(0, |e| vec_bytes::<Edge>(e.capacity()))),
        )?;
        return Ok(p.map(|e| (e, c)));
    }
    let bans = Bans {
        nodes: banned_nodes,
        edges: banned_edges,
    };
    let Some((f, b, meet)) = super::bfs::bidi_core(
        backend,
        from,
        to,
        virt,
        false,
        Some(&bans),
        budget,
        charge,
        outer_bytes,
    )?
    else {
        return Ok(None);
    };
    let m = meet[0];
    drop(meet);
    let base_t = backend
        .base_bytes(outer_bytes)
        .saturating_add(f.retained_bytes())
        .saturating_add(b.retained_bytes());
    charge.resize(base_t)?;
    let Some(a) = TreePathIter::single_path(backend.ctx(), &f, m, charge, base_t)? else {
        drop(f);
        drop(b);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    let a_bytes = vec_bytes::<Edge>(a.capacity());
    let base_a = base_t.saturating_add(a_bytes);
    charge.resize(base_a)?;
    let Some(z) = TreePathIter::single_path(backend.ctx(), &b, m, charge, base_a)? else {
        drop(f);
        drop(b);
        drop(a);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    drop(f);
    drop(b);
    let combined_len = a.len().saturating_add(z.len());
    let base_plain = backend.base_bytes(outer_bytes);
    charge.resize(
        base_plain
            .saturating_add(a_bytes)
            .saturating_add(vec_bytes::<Edge>(z.capacity()))
            .saturating_add(vec_bytes::<Edge>(combined_len)),
    )?;
    let mut p = Vec::with_capacity(combined_len);
    for (idx, edge) in a.into_iter().chain(z).enumerate() {
        if B::FINE_POLLS && idx.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        p.push(edge);
    }
    let c = p.len() as f64;
    charge.resize(base_plain.saturating_add(vec_bytes::<Edge>(p.capacity())))?;
    Ok(Some((p, c)))
}
