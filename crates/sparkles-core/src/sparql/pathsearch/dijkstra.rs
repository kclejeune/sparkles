//! Deduplicated unbounded Dijkstra cores (`dijkstra_core`, `dijkstra_pair_core`, and
//! `dijkstra_pair_all_core`) shared by eager `Engine` and streaming `SearchContext`.

use super::backend::{ContainsKey, SearchBackend, expand_or_neighbours};
use super::{
    ByteCharge, ChargedTree, Cost, Edge, HbMap, HbSet, Parent, Step, TreePathIter, VIRT,
    WIDE_WEIGHTS, insert_hb_map, insert_hb_set, map_bytes, push_heap, push_vec,
    retain_hb_map_checked, set_bytes, sort_checked_by_key, vec_bytes, without_loops,
    without_loops_charged,
};
use crate::error::Result;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Single-source / single-target Dijkstra's algorithm from `root` until every target is
/// settled (or every reachable node when `targets` is `None`). `banned_nodes` and
/// `banned_edges` are skipped (Yen's spur searches).
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_core<B, BN, BE>(
    backend: &mut B,
    root: u64,
    forward: bool,
    targets: Option<impl IntoIterator<Item = u64>>,
    all: bool,
    close: bool,
    banned_nodes: Option<&BN>,
    banned_edges: Option<&BE>,
    virt: u64,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<(ChargedTree, HbMap<u64, Cost>)>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    backend.set_roots(
        &[if root == VIRT { virt } else { root }],
        charge,
        outer_bytes,
    )?;
    let mut tree = ChargedTree::new(root, forward);
    let mut dist: HbMap<u64, Cost> = HbMap::default();
    let mut settled: HbSet<u64> = HbSet::default();
    let mut heap: BinaryHeap<Reverse<(Cost, u64)>> = BinaryHeap::new();
    let mut missing: HbSet<u64> = HbSet::default();
    let mut base = backend.base_bytes(outer_bytes);
    let has_targets = targets.is_some();
    if let Some(ts) = targets {
        for (i, x) in ts.into_iter().enumerate() {
            if B::FINE_POLLS && i.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            let key = if close && x == virt { VIRT } else { x };
            (_, base) = insert_hb_set(&mut missing, key, charge, base)?;
        }
    }
    (_, base) = insert_hb_map(&mut dist, root, Cost::ZERO, charge, base)?;
    base = push_heap(&mut heap, Reverse((Cost::ZERO, root)), charge, base)?;
    let mut n = 0u64;
    let mut last_cost: Option<Cost> = None;
    while let Some(Reverse((d, u))) = heap.pop() {
        if B::FINE_POLLS {
            n += 1;
            if n.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
        }
        if last_cost.is_some_and(|c| d > c) {
            break;
        }
        let (inserted, next_base) = insert_hb_set(&mut settled, u, charge, base)?;
        base = next_base;
        if !inserted {
            continue;
        }
        if u != root {
            base = tree.push_order((u, 0), charge, base)?;
        }
        backend.visit(1)?;
        if !B::FINE_POLLS {
            n += 1;
            if n.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
        }
        if has_targets {
            missing.remove(&u);
            if missing.is_empty() {
                if !all {
                    break;
                }
                last_cost = Some(d);
            }
        }
        if u == VIRT && root != VIRT {
            continue;
        }
        let scan = if u == VIRT { virt } else { u };
        let local_outer = outer_bytes
            .saturating_add(tree.retained_bytes())
            .saturating_add(map_bytes(&dist))
            .saturating_add(set_bytes(&settled))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heap.capacity()))
            .saturating_add(set_bytes(&missing));
        let steps_buf = expand_or_neighbours(
            backend,
            scan,
            forward,
            banned_nodes.is_some(),
            charge,
            local_outer,
        )?;
        let out_bytes = steps_buf.out_bytes();
        let step_count = steps_buf.len();
        for idx in 0..step_count {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            let st = steps_buf.get(idx);
            let y = if close && st.node == virt {
                VIRT
            } else {
                st.node
            };
            if banned_nodes.is_some_and(|b| b.contains_key(&y)) {
                continue;
            }
            let tied = settled.contains(&y);
            if tied && !all {
                continue;
            }
            let e = Edge::oriented(u, y, st, forward);
            if banned_edges.is_some_and(|b| b.contains_key(&e)) {
                continue;
            }
            let real = |x: u64| if x == VIRT { virt } else { x };
            let step_outer = outer_bytes
                .saturating_add(tree.retained_bytes())
                .saturating_add(map_bytes(&dist))
                .saturating_add(set_bytes(&settled))
                .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heap.capacity()))
                .saturating_add(set_bytes(&missing))
                .saturating_add(out_bytes);
            let w = backend.weight(&e.map(real), charge, step_outer)?;
            let nd = d.add(Cost::of(w));
            let parent = Parent {
                node: u,
                p: st.p,
                rev: st.rev,
            };
            let mut cur_base = backend.base_bytes(step_outer);
            match dist.get(&y) {
                Some(&cur) if nd > cur => {}
                Some(&cur) if nd == cur => {
                    if all && y != root {
                        let _ = tree.push_extra(y, parent, charge, cur_base)?;
                    }
                }
                _ if tied => {}
                _ => {
                    (_, cur_base) = insert_hb_map(&mut dist, y, nd, charge, cur_base)?;
                    cur_base = tree.insert_first(y, parent, 0, charge, cur_base)?;
                    let freed = tree.remove_extra(y);
                    if freed > 0 {
                        cur_base = cur_base.saturating_sub(freed);
                        charge.resize(cur_base)?;
                    }
                    let _ = push_heap(&mut heap, Reverse((nd, y)), charge, cur_base)?;
                }
            }
        }
        drop(steps_buf);
        base = backend
            .base_bytes(outer_bytes)
            .saturating_add(tree.retained_bytes())
            .saturating_add(map_bytes(&dist))
            .saturating_add(set_bytes(&settled))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heap.capacity()))
            .saturating_add(set_bytes(&missing));
        charge.resize(base)?;
    }
    if settled.len() < dist.len() {
        if B::FINE_POLLS {
            tree.retain_settled(backend.ctx(), &settled)?;
            retain_hb_map_checked(&mut dist, backend.ctx(), |k| settled.contains(k))?;
        } else {
            tree.first.retain(|k, _| settled.contains(k));
            dist.retain(|k, _| settled.contains(k));
        }
    }
    drop(settled);
    drop(heap);
    drop(missing);
    charge.resize(
        backend
            .base_bytes(outer_bytes)
            .saturating_add(tree.retained_bytes())
            .saturating_add(map_bytes(&dist)),
    )?;
    Ok((tree, dist))
}

/// The cheapest path from `s` to `t`, two different real nodes, by bidirectional
/// Dijkstra's algorithm (ROADMAP item 150). `banned_nodes` and `banned_edges` are skipped
/// on both sides, for Yen's spur searches.
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_pair_core<B, BN, BE>(
    backend: &mut B,
    s: u64,
    t: u64,
    banned_nodes: Option<&BN>,
    banned_edges: Option<&BE>,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<Option<(Vec<Edge>, f64)>>
where
    B: SearchBackend,
    BN: ContainsKey<u64>,
    BE: ContainsKey<Edge>,
{
    debug_assert!(s != t && s != VIRT && t != VIRT);
    backend.set_roots(&[s, t], charge, outer_bytes)?;
    let mut trees = [ChargedTree::new(s, true), ChargedTree::new(t, false)];
    let mut dist: [HbMap<u64, Cost>; 2] = Default::default();
    let mut settled: [HbSet<u64>; 2] = Default::default();
    let mut heaps: [BinaryHeap<Reverse<(Cost, u64)>>; 2] = Default::default();
    let mut base = backend.base_bytes(outer_bytes);
    for (i, r) in [s, t].into_iter().enumerate() {
        (_, base) = insert_hb_map(&mut dist[i], r, Cost::ZERO, charge, base)?;
        base = push_heap(&mut heaps[i], Reverse((Cost::ZERO, r)), charge, base)?;
    }
    let local_bytes = |trees: &[ChargedTree; 2],
                       dist: &[HbMap<u64, Cost>; 2],
                       settled: &[HbSet<u64>; 2],
                       heaps: &[BinaryHeap<Reverse<(Cost, u64)>>; 2]| {
        trees[0]
            .retained_bytes()
            .saturating_add(trees[1].retained_bytes())
            .saturating_add(map_bytes(&dist[0]))
            .saturating_add(map_bytes(&dist[1]))
            .saturating_add(set_bytes(&settled[0]))
            .saturating_add(set_bytes(&settled[1]))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heaps[0].capacity()))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heaps[1].capacity()))
    };
    let mut best: Option<(Cost, u64)> = None;
    let mut n = 0u64;
    loop {
        for i in 0..2 {
            while let Some(&Reverse((_, u))) = heaps[i].peek() {
                if !settled[i].contains(&u) {
                    break;
                }
                heaps[i].pop();
                if B::FINE_POLLS {
                    n += 1;
                    if n.is_multiple_of(4096) {
                        backend.ctx().check()?;
                    }
                }
            }
        }
        let (Some(&Reverse((df, _))), Some(&Reverse((db, _)))) = (heaps[0].peek(), heaps[1].peek())
        else {
            break;
        };
        if best.is_some_and(|(mu, _)| df.add(db) >= mu) {
            break;
        }
        let side = usize::from(heaps[0].len() > heaps[1].len());
        let forward = side == 0;
        let Reverse((d, u)) = heaps[side].pop().unwrap();
        base = backend
            .base_bytes(outer_bytes)
            .saturating_add(local_bytes(&trees, &dist, &settled, &heaps));
        (_, base) = insert_hb_set(&mut settled[side], u, charge, base)?;
        if u != trees[side].root {
            let _ = trees[side].push_order((u, 0), charge, base)?;
        }
        backend.visit(1)?;
        n += 1;
        if n.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        let loc = outer_bytes.saturating_add(local_bytes(&trees, &dist, &settled, &heaps));
        let steps_buf =
            expand_or_neighbours(backend, u, forward, banned_nodes.is_some(), charge, loc)?;
        let out_bytes = steps_buf.out_bytes();
        let step_count = steps_buf.len();
        // Every edge in this row has the same two-word candidate
        // distance for a constant-weight projection. Reject losing
        // relaxations before probing bans and summing live capacities.
        let fixed = backend.spec().fixed_weight().map(|w| d.add(Cost::of(w)));
        for idx in 0..step_count {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            let st = steps_buf.get(idx);
            let y = st.node;
            if settled[side].contains(&y) || banned_nodes.is_some_and(|b| b.contains_key(&y)) {
                continue;
            }
            if let Some(nd) = fixed
                && dist[side].get(&y).is_some_and(|&c| nd >= c)
            {
                continue;
            }
            let e = Edge::oriented(u, y, st, forward);
            if banned_edges.is_some_and(|b| b.contains_key(&e)) {
                continue;
            }
            let step_outer = outer_bytes
                .saturating_add(local_bytes(&trees, &dist, &settled, &heaps))
                .saturating_add(out_bytes);
            let nd = if let Some(nd) = fixed {
                nd
            } else {
                let w = backend.weight(&e, charge, step_outer)?;
                let nd = d.add(Cost::of(w));
                if dist[side].get(&y).is_some_and(|&c| nd >= c) {
                    continue;
                }
                nd
            };
            let mut cur_base = backend.base_bytes(step_outer);
            (_, cur_base) = insert_hb_map(&mut dist[side], y, nd, charge, cur_base)?;
            cur_base = trees[side].insert_first(
                y,
                Parent {
                    node: u,
                    p: st.p,
                    rev: st.rev,
                },
                0,
                charge,
                cur_base,
            )?;
            let _ = push_heap(&mut heaps[side], Reverse((nd, y)), charge, cur_base)?;
            if let Some(&o) = dist[1 - side].get(&y)
                && best.is_none_or(|(mu, _)| nd.add(o) < mu)
            {
                let block_outer = outer_bytes
                    .saturating_add(local_bytes(&trees, &dist, &settled, &heaps))
                    .saturating_add(out_bytes);
                let pass = y == s || y == t || backend.is_passable_mid(y, charge, block_outer)?;
                if pass {
                    best = Some((nd.add(o), y));
                }
            }
        }
        drop(steps_buf);
        charge.resize(
            backend
                .base_bytes(outer_bytes)
                .saturating_add(local_bytes(&trees, &dist, &settled, &heaps)),
        )?;
    }
    drop(dist);
    drop(settled);
    drop(heaps);
    let Some((_, m)) = best else {
        drop(trees);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    let t_bytes = trees[0]
        .retained_bytes()
        .saturating_add(trees[1].retained_bytes());
    let base_trees = backend.base_bytes(outer_bytes).saturating_add(t_bytes);
    charge.resize(base_trees)?;
    let a = TreePathIter::single_path(backend.ctx(), &trees[0], m, charge, base_trees)?;
    let Some(a) = a else {
        drop(trees);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    let a_bytes = vec_bytes::<Edge>(a.capacity());
    let base_a = base_trees.saturating_add(a_bytes);
    charge.resize(base_a)?;
    let z = TreePathIter::single_path(backend.ctx(), &trees[1], m, charge, base_a)?;
    drop(trees);
    let Some(z) = z else {
        drop(a);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(None);
    };
    let combined_len = a.len().saturating_add(z.len());
    let z_bytes = vec_bytes::<Edge>(z.capacity());
    let base_no_trees = backend.base_bytes(outer_bytes);
    charge.resize(
        base_no_trees
            .saturating_add(a_bytes)
            .saturating_add(z_bytes)
            .saturating_add(vec_bytes::<Edge>(combined_len)),
    )?;
    let mut combined = Vec::with_capacity(combined_len);
    for (idx, edge) in a.into_iter().chain(z).enumerate() {
        if B::FINE_POLLS && idx.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        combined.push(edge);
    }
    let path = if B::FINE_POLLS {
        without_loops_charged(backend.ctx(), s, combined, charge, base_no_trees)?
    } else {
        without_loops(s, combined)
    };
    let path_outer = outer_bytes.saturating_add(vec_bytes::<Edge>(path.capacity()));
    let cost = backend.path_cost(&path, charge, path_outer)?;
    Ok(Some((path, cost)))
}

/// Shared outcome of [`dijkstra_pair_all_core`], consumed by both eager `Engine` emission
/// and streaming `BidiWeightedAllJob` construction.
#[allow(clippy::large_enum_variant)]
pub(super) enum BidiWeightedSearch {
    Empty,
    FallbackSingleSource,
    /// `!all`: single cheapest path (already loop-cut and mapped to real node IDs).
    One(Vec<Edge>),
    /// `all`: settled trees, dist maps, region tops, whether `at_end == Some(mu)`, and
    /// sorted optimal join edges.
    All {
        tt: u64,
        trees: [ChargedTree; 2],
        dist: [HbMap<u64, Cost>; 2],
        tops: [Cost; 2],
        at_end_matches: bool,
        joins: Vec<(Edge, Cost)>,
    },
}

/// Bidirectional weighted search for every cheapest path from `s` to `t`, or the single
/// cheapest cycle when `s == t` and `!all` (ROADMAP item 277).
#[allow(clippy::too_many_arguments)]
pub(super) fn dijkstra_pair_all_core<B: SearchBackend>(
    backend: &mut B,
    s: u64,
    t: u64,
    all: bool,
    charge: &mut B::Charge,
    outer_bytes: u64,
) -> Result<BidiWeightedSearch> {
    let cycle = s == t;
    let tt = if cycle { VIRT } else { t };
    let real = |x: u64| if x == VIRT { s } else { x };
    backend.set_roots(&[s, t], charge, outer_bytes)?;
    let mut trees = [ChargedTree::new(s, true), ChargedTree::new(tt, false)];
    let mut dist: [HbMap<u64, Cost>; 2] = Default::default();
    let mut settled: [HbSet<u64>; 2] = Default::default();
    let mut heaps: [BinaryHeap<Reverse<(Cost, u64)>>; 2] = Default::default();
    let mut meets: HbSet<Edge> = HbSet::default();
    let mut base = backend.base_bytes(outer_bytes);
    for (i, r) in [s, tt].into_iter().enumerate() {
        (_, base) = insert_hb_map(&mut dist[i], r, Cost::ZERO, charge, base)?;
        base = push_heap(&mut heaps[i], Reverse((Cost::ZERO, r)), charge, base)?;
    }
    let local_bytes = |trees: &[ChargedTree; 2],
                       dist: &[HbMap<u64, Cost>; 2],
                       settled: &[HbSet<u64>; 2],
                       heaps: &[BinaryHeap<Reverse<(Cost, u64)>>; 2],
                       meets: &HbSet<Edge>| {
        trees[0]
            .retained_bytes()
            .saturating_add(trees[1].retained_bytes())
            .saturating_add(map_bytes(&dist[0]))
            .saturating_add(map_bytes(&dist[1]))
            .saturating_add(set_bytes(&settled[0]))
            .saturating_add(set_bytes(&settled[1]))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heaps[0].capacity()))
            .saturating_add(vec_bytes::<Reverse<(Cost, u64)>>(heaps[1].capacity()))
            .saturating_add(set_bytes(meets))
    };
    let mut best: Option<Cost> = None;
    let mut best_edge: Option<Edge> = None;
    let mut n = 0u64;
    let mut tops = [Cost::INFINITE; 2];
    let (mut wmin, mut wmax) = (f64::INFINITY, 0.0f64);
    loop {
        for i in 0..2 {
            while let Some(&Reverse((_, u))) = heaps[i].peek() {
                if !settled[i].contains(&u) {
                    break;
                }
                heaps[i].pop();
                if B::FINE_POLLS {
                    n += 1;
                    if n.is_multiple_of(4096) {
                        backend.ctx().check()?;
                    }
                }
            }
            tops[i] = heaps[i].peek().map_or(Cost::INFINITE, |r| r.0.0);
        }
        let empty = [heaps[0].is_empty(), heaps[1].is_empty()];
        if (empty[0] && empty[1]) || (best.is_none() && (empty[0] || empty[1])) {
            break;
        }
        if !all && best.is_some_and(|mu| tops[0].add(tops[1]) >= mu) {
            break;
        }
        if best.is_some_and(|mu| tops[0].add(tops[1]) > mu)
            && tops[0] > Cost::ZERO
            && tops[1] > Cost::ZERO
        {
            break;
        }
        let side = if empty[0] || empty[1] {
            usize::from(empty[0])
        } else {
            usize::from(heaps[0].len() > heaps[1].len())
        };
        let forward = side == 0;
        let Reverse((d, u)) = heaps[side].pop().unwrap();
        base = backend
            .base_bytes(outer_bytes)
            .saturating_add(local_bytes(&trees, &dist, &settled, &heaps, &meets));
        (_, base) = insert_hb_set(&mut settled[side], u, charge, base)?;
        if u != trees[side].root {
            let _ = trees[side].push_order((u, 0), charge, base)?;
        }
        backend.visit(1)?;
        n += 1;
        if n.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        if u == if forward { tt } else { s } {
            continue;
        }
        let scan = real(u);
        let loc = outer_bytes.saturating_add(local_bytes(&trees, &dist, &settled, &heaps, &meets));
        let mut out_steps = Vec::new();
        backend.expand(&[scan], forward, &mut out_steps, charge, loc)?;
        let out_bytes = vec_bytes::<(u64, Step)>(out_steps.capacity());
        for (idx, (_, st)) in out_steps.iter().copied().enumerate() {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            let y = if forward && cycle && st.node == s {
                VIRT
            } else {
                st.node
            };
            if y == trees[side].root {
                continue;
            }
            let e = Edge::oriented(u, y, st, forward);
            let step_outer = outer_bytes
                .saturating_add(local_bytes(&trees, &dist, &settled, &heaps, &meets))
                .saturating_add(out_bytes);
            let wv = backend.weight(&e.map(real), charge, step_outer)?;
            if wv > 0.0 {
                wmin = wmin.min(wv);
                wmax = wmax.max(wv);
            }
            let w = Cost::of(wv);
            let nd = d.add(w);
            let parent = Parent {
                node: u,
                p: st.p,
                rev: st.rev,
            };
            let mut cur_base = backend.base_bytes(step_outer);
            match dist[side].get(&y) {
                Some(&cur) if nd > cur => {}
                Some(&cur) if nd == cur => {
                    if all {
                        let _ = trees[side].push_extra(y, parent, charge, cur_base)?;
                    }
                }
                _ if settled[side].contains(&y) => {}
                _ => {
                    (_, cur_base) = insert_hb_map(&mut dist[side], y, nd, charge, cur_base)?;
                    cur_base = trees[side].insert_first(y, parent, 0, charge, cur_base)?;
                    let freed = trees[side].remove_extra(y);
                    if freed > 0 {
                        cur_base = cur_base.saturating_sub(freed);
                        charge.resize(cur_base)?;
                    }
                    let _ = push_heap(&mut heaps[side], Reverse((nd, y)), charge, cur_base)?;
                }
            }
            if let Some(&o) = dist[1 - side].get(&y) {
                let check_outer = outer_bytes
                    .saturating_add(local_bytes(&trees, &dist, &settled, &heaps, &meets))
                    .saturating_add(out_bytes);
                let pass_from = e.from == s
                    || e.from == tt
                    || backend.is_passable_mid(e.from, charge, check_outer)?;
                let pass_to = pass_from
                    && (e.to == s
                        || e.to == tt
                        || backend.is_passable_mid(e.to, charge, check_outer)?);
                if pass_to {
                    let c = if forward { nd.add(o) } else { o.add(w).add(d) };
                    if best.is_none_or(|mu| c < mu) {
                        best = Some(c);
                        best_edge = Some(e);
                    }
                    if all {
                        let m_base = backend.base_bytes(check_outer);
                        let (inserted, _) = insert_hb_set(&mut meets, e, charge, m_base)?;
                        if inserted {
                            backend.on_meet_edge()?;
                        }
                    }
                }
            }
        }
        drop(out_steps);
        charge.resize(
            backend
                .base_bytes(outer_bytes)
                .saturating_add(local_bytes(&trees, &dist, &settled, &heaps, &meets)),
        )?;
    }
    if best.is_none() {
        drop(trees);
        drop(dist);
        drop(settled);
        drop(heaps);
        drop(meets);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(BidiWeightedSearch::Empty);
    }
    if wmax > wmin * WIDE_WEIGHTS {
        drop(trees);
        drop(dist);
        drop(settled);
        drop(heaps);
        drop(meets);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(BidiWeightedSearch::FallbackSingleSource);
    }
    if !all {
        drop(dist);
        drop(settled);
        drop(heaps);
        drop(meets);
        let (Some(mu), Some(e)) = (best, best_edge) else {
            drop(trees);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(BidiWeightedSearch::FallbackSingleSource);
        };
        if mu.hi.is_infinite() {
            drop(trees);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(BidiWeightedSearch::FallbackSingleSource);
        }
        let base_trees = backend
            .base_bytes(outer_bytes)
            .saturating_add(trees[0].retained_bytes())
            .saturating_add(trees[1].retained_bytes());
        charge.resize(base_trees)?;
        let a = TreePathIter::single_path(backend.ctx(), &trees[0], e.from, charge, base_trees)?;
        let Some(a) = a else {
            drop(trees);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(BidiWeightedSearch::FallbackSingleSource);
        };
        let a_bytes = vec_bytes::<Edge>(a.capacity());
        let base_a = base_trees.saturating_add(a_bytes);
        charge.resize(base_a)?;
        let z = TreePathIter::single_path(backend.ctx(), &trees[1], e.to, charge, base_a)?;
        drop(trees);
        let Some(z) = z else {
            drop(a);
            charge.resize(backend.base_bytes(outer_bytes))?;
            return Ok(BidiWeightedSearch::FallbackSingleSource);
        };
        let combined_len = a.len().saturating_add(1).saturating_add(z.len());
        let z_bytes = vec_bytes::<Edge>(z.capacity());
        let base_no_trees = backend.base_bytes(outer_bytes);
        charge.resize(
            base_no_trees
                .saturating_add(a_bytes)
                .saturating_add(z_bytes)
                .saturating_add(vec_bytes::<Edge>(combined_len)),
        )?;
        let mut p = Vec::with_capacity(combined_len);
        for (idx, edge) in a.into_iter().chain(std::iter::once(e)).chain(z).enumerate() {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            p.push(edge);
        }
        let mut p = if B::FINE_POLLS {
            without_loops_charged(backend.ctx(), s, p, charge, base_no_trees)?
        } else {
            without_loops(s, p)
        };
        for (idx, edge) in p.iter_mut().enumerate() {
            if B::FINE_POLLS && idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            *edge = edge.map(real);
        }
        return Ok(BidiWeightedSearch::One(p));
    }
    // `all == true`: retain settled nodes and compute optimal join edges.
    for i in 0..2 {
        if settled[i].len() < dist[i].len() {
            if B::FINE_POLLS {
                trees[i].retain_settled(backend.ctx(), &settled[i])?;
                retain_hb_map_checked(&mut dist[i], backend.ctx(), |k| settled[i].contains(k))?;
            } else {
                trees[i].first.retain(|k, _| settled[i].contains(k));
                dist[i].retain(|k, _| settled[i].contains(k));
            }
        }
    }
    drop(settled);
    drop(heaps);
    let at_end = dist[0].get(&tt).copied().filter(|&c| c < tops[0]);
    let mut joins: Vec<(Edge, Cost)> = Vec::new();
    let mut min_cost: Option<Cost> = at_end;
    let jbase = backend
        .base_bytes(outer_bytes)
        .saturating_add(trees[0].retained_bytes())
        .saturating_add(trees[1].retained_bytes())
        .saturating_add(map_bytes(&dist[0]))
        .saturating_add(map_bytes(&dist[1]))
        .saturating_add(set_bytes(&meets));
    charge.resize(jbase)?;
    for (idx, &e) in meets.iter().enumerate() {
        if B::FINE_POLLS && idx.is_multiple_of(4096) {
            backend.ctx().check()?;
        }
        let in_r0_from = dist[0].get(&e.from).is_some_and(|&c| c < tops[0]);
        let in_r0_to = dist[0].get(&e.to).is_some_and(|&c| c < tops[0]);
        let in_r1_to = dist[1].get(&e.to).is_some_and(|&c| c < tops[1]);
        if !in_r0_from || in_r0_to || !in_r1_to {
            continue;
        }
        let w_outer = outer_bytes
            .saturating_add(trees[0].retained_bytes())
            .saturating_add(trees[1].retained_bytes())
            .saturating_add(map_bytes(&dist[0]))
            .saturating_add(map_bytes(&dist[1]))
            .saturating_add(set_bytes(&meets))
            .saturating_add(vec_bytes::<(Edge, Cost)>(joins.capacity()));
        let w = Cost::of(backend.weight(&e.map(real), charge, w_outer)?);
        let total_c = dist[0][&e.from].add(w).add(dist[1][&e.to]);
        let cur_jbase = backend.base_bytes(w_outer);
        let _ = push_vec(&mut joins, (e, total_c), charge, cur_jbase)?;
        min_cost = Some(min_cost.map_or(total_c, |m| m.min(total_c)));
    }
    drop(meets);
    let Some(mu) = min_cost else {
        drop(trees);
        drop(dist);
        drop(joins);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(BidiWeightedSearch::FallbackSingleSource);
    };
    if mu.hi.is_infinite() {
        drop(trees);
        drop(dist);
        drop(joins);
        charge.resize(backend.base_bytes(outer_bytes))?;
        return Ok(BidiWeightedSearch::FallbackSingleSource);
    }
    if B::FINE_POLLS {
        let mut keep = 0usize;
        for idx in 0..joins.len() {
            if idx.is_multiple_of(4096) {
                backend.ctx().check()?;
            }
            if joins[idx].1 == mu {
                if keep != idx {
                    joins[keep] = joins[idx];
                }
                keep += 1;
            }
        }
        joins.truncate(keep);
        sort_checked_by_key(&mut joins, backend.ctx(), |(e, _)| {
            (e.from, e.to, e.p, e.rev)
        })?;
    } else {
        joins.retain(|j| j.1 == mu);
        joins.sort_unstable_by_key(|(e, _)| (e.from, e.to, e.p, e.rev));
    }
    Ok(BidiWeightedSearch::All {
        tt,
        trees,
        dist,
        tops,
        at_end_matches: at_end == Some(mu),
        joins,
    })
}
