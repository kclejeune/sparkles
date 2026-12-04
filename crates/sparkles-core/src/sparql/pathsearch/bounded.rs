//! Deduplicated length-bounded Pareto-pruned Dijkstra cores (`dijkstra_bounded_core`,
//! `dijkstra_pair_bounded_core`, and `dijkstra_pair_bounded_forward_core`) shared by
//! eager `Engine` and streaming `SearchContext`.

use super::backend::{ContainsKey, SearchBackend, expand_or_neighbours};
#[cfg(any(test, feature = "failpoints"))]
use super::test_hooks;
use super::{
    BoundedHeap, BoundedTreeOutcome, ByteCharge, Cost, Edge, HbMap, Parent, PrefixCost,
    ReverseAlternatives, Step, VIRT, bounded_weights_too_wide, insert_hb_map, map_bytes,
    opt_cost_add, opt_cost_min, pareto_best_within, pareto_insert_charged, push_heap, push_vec,
    reconstruct_bounded_pair, reconstruct_bounded_raw, vec_bytes, without_loops_charged,
};
use crate::error::Result;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Pareto-pruned weighted shortest paths of at most `max_len` edges from `root`
/// (`forward`) or into `root` (`!forward`) to every reachable node (ROADMAP item 275).
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_bounded_core<B: SearchBackend>(
    backend: &mut B,
    root: u64,
    forward: bool,
    max_len: u32,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<BoundedTreeOutcome> {
    backend.set_roots(&[root], charge, outer_bytes)?;
    if max_len == 0 {
        return Ok(BoundedTreeOutcome::Tree((Vec::new(), HbMap::default())));
    }
    let real = |x: u64| if x == VIRT { root } else { x };
    let mut best_len: HbMap<u64, u32> = HbMap::default();
    let mut dist: HbMap<u64, Vec<(u32, Cost)>> = HbMap::default();
    let mut dist_vec_bytes = 0u64;
    let mut parent: HbMap<(u64, u32), Parent> = HbMap::default();
    let mut order: Vec<(u64, u32)> = Vec::new();
    let mut heap: BoundedHeap = BinaryHeap::new();
    let mut alternatives = ReverseAlternatives::default();
    let mut best_virt: Option<(Cost, u32)> = None;
    let (mut wmin, mut wmax) = (f64::INFINITY, 0.0f64);
    let mut wide = false;
    let track_reverse_wide = backend.spec().track_reverse_wide(forward, max_len);
    let local_bytes = |best_len: &HbMap<u64, u32>,
                       dist: &HbMap<u64, Vec<(u32, Cost)>>,
                       dist_vec_bytes: u64,
                       parent: &HbMap<(u64, u32), Parent>,
                       order: &Vec<(u64, u32)>,
                       heap: &BoundedHeap,
                       alternative_bytes: u64| {
        map_bytes(best_len)
            .saturating_add(map_bytes(dist))
            .saturating_add(dist_vec_bytes)
            .saturating_add(map_bytes(parent))
            .saturating_add(vec_bytes::<(u64, u32)>(order.capacity()))
            .saturating_add(vec_bytes::<Reverse<(Cost, u32, u64)>>(heap.capacity()))
            .saturating_add(alternative_bytes)
    };
    let mut base = backend.base_bytes(outer_bytes);
    (_, base) = pareto_insert_charged(
        &mut dist,
        &mut dist_vec_bytes,
        root,
        0,
        Cost::ZERO,
        charge,
        base,
    )?;
    let _ = push_heap(&mut heap, Reverse((Cost::ZERO, 0, root)), charge, base)?;
    let mut n = 0u64;
    while let Some(Reverse((d, l, u))) = heap.pop() {
        n += 1;
        if n.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        if best_len.get(&u).is_some_and(|&bl| u == VIRT || l >= bl) {
            continue;
        }
        let cur_base = backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &best_len,
            &dist,
            dist_vec_bytes,
            &parent,
            &order,
            &heap,
            alternatives.bytes,
        ));
        let (prev, next_base) = insert_hb_map(&mut best_len, u, l, charge, cur_base)?;
        if prev.is_none() && u != root {
            let _ = push_vec(&mut order, (u, l), charge, next_base)?;
        }
        backend.visit(1)?;
        if u == VIRT || l >= max_len {
            continue;
        }
        let loc = outer_bytes.saturating_add(local_bytes(
            &best_len,
            &dist,
            dist_vec_bytes,
            &parent,
            &order,
            &heap,
            alternatives.bytes,
        ));
        let mut out_steps: Vec<(u64, Step)> = Vec::new();
        backend.expand(&[u], forward, &mut out_steps, charge, loc)?;
        let out_bytes = vec_bytes::<(u64, Step)>(out_steps.capacity());
        // Re-expanding a shorter label sees the same edges. A boundary label is counted
        // as settled but does not expand.
        let record_hops = track_reverse_wide && prev.is_none_or(|len| len == max_len);
        let nl = l + 1;
        for (idx, (_, st)) in out_steps.iter().copied().enumerate() {
            if idx.is_multiple_of(4096) {
                #[cfg(any(test, feature = "failpoints"))]
                test_hooks::fire_traversal_poll();
                backend.ctx().check()?;
            }
            let y = if st.node == root { VIRT } else { st.node };
            if y == u {
                continue;
            }
            if record_hops {
                let cur_base = backend
                    .base_bytes(outer_bytes)
                    .saturating_add(local_bytes(
                        &best_len,
                        &dist,
                        dist_vec_bytes,
                        &parent,
                        &order,
                        &heap,
                        alternatives.bytes,
                    ))
                    .saturating_add(out_bytes);
                let first_len = if y == VIRT {
                    best_virt.map(|(_, len)| len)
                } else {
                    dist.get(&y).and_then(|v| v.first()).map(|&(len, _)| len)
                };
                let first_hop = first_len.map(|len| parent[&(y, len)].node);
                alternatives.record(y, u, first_hop, charge, cur_base)?;
            }
            if best_len.get(&y).is_some_and(|&bl| y == VIRT || nl >= bl) {
                continue;
            }
            let e = Edge::oriented(u, y, st, forward);
            let step_outer = outer_bytes
                .saturating_add(local_bytes(
                    &best_len,
                    &dist,
                    dist_vec_bytes,
                    &parent,
                    &order,
                    &heap,
                    alternatives.bytes,
                ))
                .saturating_add(out_bytes);
            let wv = backend.weight(&e.map(real), charge, step_outer)?;
            if track_reverse_wide && !wide && wv > 0.0 {
                wmin = wmin.min(wv);
                wmax = wmax.max(wv);
                if bounded_weights_too_wide(max_len, wmin, wmax) {
                    wide = true;
                }
            }
            let nd = d.add(Cost::of(wv));
            if track_reverse_wide && !wide && nd.hi.is_infinite() {
                wide = true;
            }
            let mut cur_base = backend.base_bytes(step_outer);
            if y == VIRT {
                if best_virt.is_some_and(|(bc, bl)| (nd, nl) >= (bc, bl)) {
                    continue;
                }
                best_virt = Some((nd, nl));
            } else {
                let (kept, next_base) = pareto_insert_charged(
                    &mut dist,
                    &mut dist_vec_bytes,
                    y,
                    nl,
                    nd,
                    charge,
                    cur_base,
                )?;
                if !kept {
                    continue;
                }
                cur_base = next_base;
            }
            (_, cur_base) = insert_hb_map(
                &mut parent,
                (y, nl),
                Parent {
                    node: u,
                    p: st.p,
                    rev: st.rev,
                },
                charge,
                cur_base,
            )?;
            let _ = push_heap(&mut heap, Reverse((nd, nl, y)), charge, cur_base)?;
        }
        drop(out_steps);
        charge.resize(backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &best_len,
            &dist,
            dist_vec_bytes,
            &parent,
            &order,
            &heap,
            alternatives.bytes,
        )))?;
    }
    drop(dist);
    drop(heap);
    if wide && !alternatives.branches.is_empty() {
        let base = backend.base_bytes(outer_bytes).saturating_add(
            map_bytes(&parent)
                .saturating_add(vec_bytes::<(u64, u32)>(order.capacity()))
                .saturating_add(map_bytes(&best_len)),
        );
        charge.resize(base.saturating_add(alternatives.bytes))?;
        return Ok(BoundedTreeOutcome::ReverseWide {
            order,
            parent,
            bwd_dist: best_len,
            alternatives,
        });
    }
    drop(alternatives);
    drop(best_len);
    charge.resize(
        backend
            .base_bytes(outer_bytes)
            .saturating_add(map_bytes(&parent))
            .saturating_add(vec_bytes::<(u64, u32)>(order.capacity())),
    )?;
    Ok(BoundedTreeOutcome::Tree((order, parent)))
}

/// One cheapest simple path from `from` to `to` of at most `max_len` edges by
/// bidirectional Pareto-pruned search over `(node, length)` pairs (ROADMAP item 275).
/// Falls back to [`dijkstra_pair_bounded_forward_core`] when wide weights or overflow
/// could make split sums disagree with source-order accumulation.
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_pair_bounded_core<B, BN, BE>(
    backend: &mut B,
    from: u64,
    to: u64,
    virt: u64,
    banned_nodes: Option<&BN>,
    banned_edges: Option<&BE>,
    max_len: u32,
    prefix: PrefixCost,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<Option<Vec<Edge>>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    debug_assert!(from != to);
    let cycle = to == VIRT;
    let real = |x: u64| if x == VIRT { virt } else { x };
    backend.set_roots(&[from, real(to)], charge, outer_bytes)?;
    if max_len == 0 {
        return Ok(None);
    }
    if prefix.total_max_len > 1
        && (prefix.cost.hi.is_infinite()
            || bounded_weights_too_wide(prefix.total_max_len, prefix.wmin, prefix.wmax))
    {
        return dijkstra_pair_bounded_forward_core(
            backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            prefix.cost,
            None,
            charge,
            outer_bytes,
        );
    }
    let max_side = [max_len.div_ceil(2), max_len / 2];
    let mut dist: [HbMap<u64, Vec<(u32, Cost)>>; 2] = Default::default();
    let mut dist_vec_bytes = [0u64; 2];
    let mut best_len: [HbMap<u64, u32>; 2] = Default::default();
    let mut parent: [HbMap<(u64, u32), Parent>; 2] = Default::default();
    let mut heaps: [BoundedHeap; 2] = Default::default();
    let mut bounds: [Option<Cost>; 2] = [None, None];
    let local_bytes = |dist: &[HbMap<u64, Vec<(u32, Cost)>>; 2],
                       dist_vec_bytes: &[u64; 2],
                       best_len: &[HbMap<u64, u32>; 2],
                       parent: &[HbMap<(u64, u32), Parent>; 2],
                       heaps: &[BoundedHeap; 2]| {
        map_bytes(&dist[0])
            .saturating_add(map_bytes(&dist[1]))
            .saturating_add(dist_vec_bytes[0])
            .saturating_add(dist_vec_bytes[1])
            .saturating_add(map_bytes(&best_len[0]))
            .saturating_add(map_bytes(&best_len[1]))
            .saturating_add(map_bytes(&parent[0]))
            .saturating_add(map_bytes(&parent[1]))
            .saturating_add(vec_bytes::<Reverse<(Cost, u32, u64)>>(heaps[0].capacity()))
            .saturating_add(vec_bytes::<Reverse<(Cost, u32, u64)>>(heaps[1].capacity()))
    };
    let mut base = backend.base_bytes(outer_bytes);
    for (i, r) in [from, to].into_iter().enumerate() {
        (_, base) = pareto_insert_charged(
            &mut dist[i],
            &mut dist_vec_bytes[i],
            r,
            0,
            Cost::ZERO,
            charge,
            base,
        )?;
        if max_side[i] > 0 {
            base = push_heap(&mut heaps[i], Reverse((Cost::ZERO, 0, r)), charge, base)?;
        } else {
            (_, base) = insert_hb_map(&mut best_len[i], r, 0, charge, base)?;
            bounds[i] = Some(Cost::ZERO);
        }
    }
    let mut best: Option<(Cost, u64, (u32, u32))> = None;
    let mut n = 0u64;
    let (mut wmin, mut wmax) = (prefix.wmin, prefix.wmax);
    let mut wide = false;
    'search: loop {
        let mut tops: [Option<Cost>; 2] = [None, None];
        for i in 0..2 {
            while let Some(&Reverse((_, l, u))) = heaps[i].peek() {
                if best_len[i].get(&u).is_none_or(|&bl| l < bl) {
                    break;
                }
                heaps[i].pop();
                n += 1;
                if n.is_multiple_of(4096) {
                    backend.ctx().check()?;
                }
            }
            tops[i] = heaps[i].peek().map(|r| r.0.0);
        }
        let lb = opt_cost_min(
            opt_cost_add(tops[0], opt_cost_min(tops[1], bounds[1])),
            opt_cost_add(tops[1], opt_cost_min(tops[0], bounds[0])),
        );
        let Some(lb) = lb else {
            break;
        };
        if prefix.total_max_len > 1 && (lb.hi.is_infinite() || prefix.cost.add(lb).hi.is_infinite())
        {
            wide = true;
            break;
        }
        if best.is_some_and(|(mu, _, _)| lb >= mu) {
            break;
        }
        let side = if heaps[0].is_empty() || heaps[1].is_empty() {
            usize::from(heaps[0].is_empty())
        } else {
            usize::from(heaps[0].len() > heaps[1].len())
        };
        let forward = side == 0;
        let other = 1 - side;
        let Reverse((d, l, u)) = heaps[side].pop().unwrap();
        base = backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &dist,
            &dist_vec_bytes,
            &best_len,
            &parent,
            &heaps,
        ));
        let _ = insert_hb_map(&mut best_len[side], u, l, charge, base)?;
        backend.visit(1)?;
        n += 1;
        if n.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        let my_root = if forward { from } else { to };
        let other_root = if forward { to } else { from };
        if u == other_root {
            continue;
        }
        let scan = real(u);
        let loc = outer_bytes.saturating_add(local_bytes(
            &dist,
            &dist_vec_bytes,
            &best_len,
            &parent,
            &heaps,
        ));
        let steps_buf =
            expand_or_neighbours(backend, scan, forward, banned_nodes.is_some(), charge, loc)?;
        let out_bytes = steps_buf.out_bytes();
        let step_count = steps_buf.len();
        let nl = l + 1;
        let at_boundary = nl == max_side[side];
        for idx in 0..step_count {
            if idx.is_multiple_of(4096) {
                #[cfg(any(test, feature = "failpoints"))]
                test_hooks::fire_traversal_poll();
                backend.ctx().check()?;
            }
            let st = steps_buf.get(idx);
            let y = if forward && cycle && st.node == virt {
                VIRT
            } else {
                st.node
            };
            if y == my_root || banned_nodes.is_some_and(|b| b.contains_key(&y)) {
                continue;
            }
            if max_side[other] == 0 && y != other_root {
                continue;
            }
            if best_len[side].get(&y).is_some_and(|&bl| nl >= bl) {
                continue;
            }
            let e = Edge::oriented(u, y, st, forward);
            if banned_edges.is_some_and(|b| b.contains_key(&e)) {
                continue;
            }
            let step_outer = outer_bytes
                .saturating_add(local_bytes(
                    &dist,
                    &dist_vec_bytes,
                    &best_len,
                    &parent,
                    &heaps,
                ))
                .saturating_add(out_bytes);
            let wv = backend.weight(&e.map(real), charge, step_outer)?;
            if wv > 0.0 {
                wmin = wmin.min(wv);
                wmax = wmax.max(wv);
                if bounded_weights_too_wide(prefix.total_max_len, wmin, wmax) {
                    wide = true;
                    break 'search;
                }
            }
            let nd = d.add(Cost::of(wv));
            if prefix.total_max_len > 1
                && (nd.hi.is_infinite() || prefix.cost.add(nd).hi.is_infinite())
            {
                wide = true;
                break 'search;
            }
            let cur_base = backend.base_bytes(step_outer);
            let (kept, mut cur_base) = pareto_insert_charged(
                &mut dist[side],
                &mut dist_vec_bytes[side],
                y,
                nl,
                nd,
                charge,
                cur_base,
            )?;
            if !kept {
                continue;
            }
            (_, cur_base) = insert_hb_map(
                &mut parent[side],
                (y, nl),
                Parent {
                    node: u,
                    p: st.p,
                    rev: st.rev,
                },
                charge,
                cur_base,
            )?;
            if y != other_root {
                if !at_boundary {
                    let _ = push_heap(&mut heaps[side], Reverse((nd, nl, y)), charge, cur_base)?;
                } else {
                    bounds[side] = opt_cost_min(bounds[side], Some(nd));
                }
            }
            if let Some(other_v) = dist[other].get(&y)
                && let Some((l_other, c_other)) = pareto_best_within(other_v, max_len - nl)
            {
                let total = if forward {
                    nd.add(c_other)
                } else {
                    c_other.add(nd)
                };
                if prefix.total_max_len > 1
                    && (total.hi.is_infinite() || prefix.cost.add(total).hi.is_infinite())
                {
                    wide = true;
                    break 'search;
                }
                if best.is_none_or(|(mu, _, _)| total < mu) {
                    let block_outer = outer_bytes
                        .saturating_add(local_bytes(
                            &dist,
                            &dist_vec_bytes,
                            &best_len,
                            &parent,
                            &heaps,
                        ))
                        .saturating_add(out_bytes);
                    let pass =
                        y == from || y == to || backend.is_passable_mid(y, charge, block_outer)?;
                    if pass {
                        let lens = if forward {
                            (nl, l_other)
                        } else {
                            (l_other, nl)
                        };
                        best = Some((total, y, lens));
                    }
                }
            }
        }
        drop(steps_buf);
        charge.resize(backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &dist,
            &dist_vec_bytes,
            &best_len,
            &parent,
            &heaps,
        )))?;
    }
    drop(dist);
    drop(best_len);
    drop(heaps);
    if wide {
        drop(parent);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return dijkstra_pair_bounded_forward_core(
            backend,
            from,
            to,
            virt,
            banned_nodes,
            banned_edges,
            max_len,
            prefix.cost,
            None,
            charge,
            outer_bytes,
        );
    }
    let Some((_, m, (lf, lb))) = best else {
        drop(parent);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    let combined_len = (lf as usize).saturating_add(lb as usize);
    let parent_bytes = map_bytes(&parent[0]).saturating_add(map_bytes(&parent[1]));
    let base_no_parent = backend.base_bytes(outer_bytes);
    charge.resize(
        base_no_parent
            .saturating_add(parent_bytes)
            .saturating_add(vec_bytes::<Edge>(combined_len)),
    )?;
    let a = reconstruct_bounded_pair(backend.ctx(), &parent, m, lf, lb)?;
    drop(parent);
    let path = without_loops_charged(backend.ctx(), from, a, charge, base_no_parent)?;
    charge.resize(base_no_parent.saturating_add(vec_bytes::<Edge>(path.capacity())))?;
    Ok(Some(path))
}

/// Source-order one-ended bounded Pareto search used as a fallback from
/// [`dijkstra_pair_bounded_core`] and reverse [`dijkstra_bounded_core`] when wide weights
/// or overflow could make split or reverse sums disagree with source-order accumulation.
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_pair_bounded_forward_core<B, BN, BE>(
    backend: &mut B,
    from: u64,
    to: u64,
    virt: u64,
    banned_nodes: Option<&BN>,
    banned_edges: Option<&BE>,
    max_len: u32,
    init_cost: Cost,
    bwd_dist: Option<&HbMap<u64, u32>>,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<Option<Vec<Edge>>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    debug_assert!(from != to);
    let cycle = to == VIRT;
    let real = |x: u64| if x == VIRT { virt } else { x };
    backend.set_roots(&[from, real(to)], charge, outer_bytes)?;
    if max_len == 0 {
        return Ok(None);
    }
    let mut dist: HbMap<u64, Vec<(u32, Cost)>> = HbMap::default();
    let mut dist_vec_bytes = 0u64;
    let mut best_len: HbMap<u64, u32> = HbMap::default();
    let mut parent: HbMap<(u64, u32), Parent> = HbMap::default();
    let mut heap: BoundedHeap = BinaryHeap::new();
    let mut best_to: Option<(Cost, u32)> = None;
    let local_bytes = |dist: &HbMap<u64, Vec<(u32, Cost)>>,
                       dist_vec_bytes: u64,
                       best_len: &HbMap<u64, u32>,
                       parent: &HbMap<(u64, u32), Parent>,
                       heap: &BoundedHeap| {
        map_bytes(dist)
            .saturating_add(dist_vec_bytes)
            .saturating_add(map_bytes(best_len))
            .saturating_add(map_bytes(parent))
            .saturating_add(vec_bytes::<Reverse<(Cost, u32, u64)>>(heap.capacity()))
    };
    let mut base = backend.base_bytes(outer_bytes);
    (_, base) = pareto_insert_charged(
        &mut dist,
        &mut dist_vec_bytes,
        from,
        0,
        init_cost,
        charge,
        base,
    )?;
    let _ = push_heap(&mut heap, Reverse((init_cost, 0, from)), charge, base)?;
    let mut n = 0u64;
    let mut found_len: Option<u32> = None;
    while let Some(Reverse((d, l, u))) = heap.pop() {
        n += 1;
        if n.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        if best_len.get(&u).is_some_and(|&bl| u == to || l >= bl) {
            continue;
        }
        let cur_base = backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &dist,
            dist_vec_bytes,
            &best_len,
            &parent,
            &heap,
        ));
        let _ = insert_hb_map(&mut best_len, u, l, charge, cur_base)?;
        backend.visit(1)?;
        if u == to {
            found_len = Some(l);
            break;
        }
        if l >= max_len {
            continue;
        }
        let scan = real(u);
        let loc = outer_bytes.saturating_add(local_bytes(
            &dist,
            dist_vec_bytes,
            &best_len,
            &parent,
            &heap,
        ));
        let steps_buf =
            expand_or_neighbours(backend, scan, true, banned_nodes.is_some(), charge, loc)?;
        let out_bytes = steps_buf.out_bytes();
        let step_count = steps_buf.len();
        let nl = l + 1;
        for idx in 0..step_count {
            if idx.is_multiple_of(4096) {
                #[cfg(any(test, feature = "failpoints"))]
                test_hooks::fire_traversal_poll();
                backend.ctx().check()?;
            }
            let st = steps_buf.get(idx);
            let y = if cycle && st.node == virt {
                VIRT
            } else {
                st.node
            };
            if y == from || banned_nodes.is_some_and(|b| b.contains_key(&y)) {
                continue;
            }
            if nl == max_len && y != to {
                continue;
            }
            if y != to
                && let Some(bd) = bwd_dist
                && bd
                    .get(&y)
                    .is_none_or(|&rem| nl.saturating_add(rem) > max_len)
            {
                continue;
            }
            if best_len.get(&y).is_some_and(|&bl| y == to || nl >= bl) {
                continue;
            }
            let e = Edge {
                from: u,
                to: y,
                p: st.p,
                rev: st.rev,
            };
            if banned_edges.is_some_and(|b| b.contains_key(&e)) {
                continue;
            }
            let step_outer = outer_bytes
                .saturating_add(local_bytes(
                    &dist,
                    dist_vec_bytes,
                    &best_len,
                    &parent,
                    &heap,
                ))
                .saturating_add(out_bytes);
            let wv = backend.weight(&e.map(real), charge, step_outer)?;
            let nd = d.add(Cost::of(wv));
            let mut cur_base = backend.base_bytes(step_outer);
            if y == to {
                if best_to.is_some_and(|(bc, bl)| (nd, nl) >= (bc, bl)) {
                    continue;
                }
                best_to = Some((nd, nl));
            } else {
                let (kept, next_base) = pareto_insert_charged(
                    &mut dist,
                    &mut dist_vec_bytes,
                    y,
                    nl,
                    nd,
                    charge,
                    cur_base,
                )?;
                if !kept {
                    continue;
                }
                cur_base = next_base;
            }
            (_, cur_base) = insert_hb_map(
                &mut parent,
                (y, nl),
                Parent {
                    node: u,
                    p: st.p,
                    rev: st.rev,
                },
                charge,
                cur_base,
            )?;
            let _ = push_heap(&mut heap, Reverse((nd, nl, y)), charge, cur_base)?;
        }
        drop(steps_buf);
        charge.resize(backend.base_bytes(outer_bytes).saturating_add(local_bytes(
            &dist,
            dist_vec_bytes,
            &best_len,
            &parent,
            &heap,
        )))?;
    }
    drop(dist);
    drop(best_len);
    drop(heap);
    let base_no_parent = backend.base_bytes(outer_bytes);
    let Some(len) = found_len else {
        drop(parent);
        charge.resize(base_no_parent)?;
        return Ok(None);
    };
    let parent_bytes = map_bytes(&parent);
    charge.resize(
        base_no_parent
            .saturating_add(parent_bytes)
            .saturating_add(vec_bytes::<Edge>(len as usize)),
    )?;
    let a = reconstruct_bounded_raw(backend.ctx(), true, &parent, to, len)?;
    drop(parent);
    charge.resize(base_no_parent.saturating_add(vec_bytes::<Edge>(a.capacity())))?;
    Ok(Some(a))
}
