//! Transitive closure for `(Var, Var)` SPARQL property paths (`p+`, `p*`, `^p`, `(p|q)+`)
//! via iterative Tarjan SCC condensation and striped bitset DAG DP.
//!
//! When a simple or predicate-alternative transitive path fits within the query's working
//! memory budget, this module sweeps the predicate's edges once into a compact CSR,
//! condenses cycles into a DAG with iterative Tarjan's algorithm (whose SCC IDs are
//! already in reverse topological order), and propagates reachability across the DAG using
//! cache-friendly striped 64-bit bitsets.
//!
//! If the predicate graph exceeds the working memory budget, or if the path is counted
//! (`spec.count.is_some()`), single-step (`spec.max_one`), or uses a complex non-simple
//! edge plan (`spec.simple.is_none() && spec.preds.is_none()`), [`try_eval_var_var`]
//! leaves `out` unchanged and returns `Ok(false)` so the caller falls back cleanly to
//! streaming per-node BFS.

use super::ctx::Ctx;
use super::exec::{StartNodes, is_node_in_graph};
use super::plan::{GraphFilter, PathSpec};
use super::table::{Table, VarId};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::Perm;
use crate::store::Chunk;

/// Upper cap on working scratch memory for one SCC + bitset transitive closure evaluation.
const MAX_TC_WORK_BYTES: u64 = 128 << 20;

/// Minimum bound start-node count before building a full-predicate SCC + bitset DP.
/// Below this count, per-node BFS touches far fewer index rows.
const BOUND_TC_MIN_STARTS: usize = 32;

/// Target bitset stripe memory (16 MiB) for L3 cache residency.
const TARGET_STRIPE_BYTES: u64 = 16 << 20;

/// Maximum stripes allowed before falling back to per-node BFS to avoid excessive DAG scans.
const MAX_STRIPES: usize = 256;

/// Cancellation poll stride in inner loops.
const CHECK_STRIDE: usize = 4_096;

#[inline]
fn is_memory_budget_error(err: &Error) -> bool {
    matches!(
        err,
        Error::BudgetExceeded(b)
            if matches!(b.kind, crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory)
    )
}

#[inline]
fn push_pair(
    sv: Option<VarId>,
    ov: Option<VarId>,
    gid: Option<Id>,
    s: u64,
    o: u64,
    out: &mut Table,
) {
    if sv.is_some() && sv == ov && s != o {
        return;
    }
    let mut row = [Id::UNDEF; 3];
    let mut len = 0;
    if sv.is_some() {
        row[len] = Id(s);
        len += 1;
    }
    if ov.is_some() && ov != sv {
        row[len] = Id(o);
        len += 1;
    }
    if let Some(g) = gid {
        row[len] = g;
        len += 1;
    }
    out.push_row(&row[..len]);
}

/// Truncate `out` back to `saved_len` if a memory-budget refusal occurs while TC scratch
/// is held, allowing a clean fallback to low-memory streaming BFS.
#[inline]
fn rollback_on_mem_err(out: &mut Table, saved_len: usize, err: Error) -> Result<bool> {
    if is_memory_budget_error(&err) {
        out.truncate(saved_len);
        Ok(false)
    } else {
        Err(err)
    }
}

/// Evaluate a `(Var, Var)` transitive property path via Tarjan SCC + striped bitset DAG DP.
///
/// Returns `Ok(true)` if the path was fully evaluated and appended to `out`, or `Ok(false)`
/// to fall back cleanly to streaming per-node BFS.
pub(super) fn try_eval_var_var(
    ctx: &Ctx,
    spec: &PathSpec,
    graph: &GraphFilter,
    gid: Option<Id>,
    bound_starts: Option<(&[u64], bool)>,
    (sv, ov): (Option<VarId>, Option<VarId>),
    out: &mut Table,
) -> Result<bool> {
    try_eval_var_var_with_stripe_cap(
        ctx,
        spec,
        graph,
        bound_starts,
        EmitTarget { sv, ov, gid },
        TARGET_STRIPE_BYTES,
        out,
    )
}

fn try_eval_var_var_with_stripe_cap(
    ctx: &Ctx,
    spec: &PathSpec,
    graph: &GraphFilter,
    bound_starts: Option<(&[u64], bool)>,
    emit: EmitTarget,
    stripe_target_bytes: u64,
    out: &mut Table,
) -> Result<bool> {
    let EmitTarget { sv, ov, gid } = emit;
    if spec.count.is_some() || spec.max_one {
        return Ok(false);
    }
    let preds: Vec<(u64, bool)> = if let Some((p, rev)) = spec.simple {
        vec![(p, rev)]
    } else if let Some(ps) = &spec.preds {
        ps.clone()
    } else {
        return Ok(false);
    };

    let est_edges: u64 = preds
        .iter()
        .map(|&(p, _)| ctx.snap.estimate(Perm::Pso, &[p]))
        .fold(0u64, u64::saturating_add);

    if let Some((starts, _)) = bound_starts {
        if starts.len() < BOUND_TC_MIN_STARTS {
            return Ok(false);
        }
        let max_edges_for_bound = (starts.len() as u64).saturating_mul(512).max(100_000);
        if est_edges > max_edges_for_bound {
            return Ok(false);
        }
    }

    let room = ctx.memory_room();
    let budget_cap = (room / 2).min(MAX_TC_WORK_BYTES);
    if budget_cap < 16 * 1024 || est_edges.saturating_mul(32) > budget_cap {
        return Ok(false);
    }

    let forward = bound_starts.is_none_or(|(_, fwd)| fwd);
    let tc_charge = match ctx.charge(0) {
        Ok(c) => c,
        Err(e) if is_memory_budget_error(&e) => return Ok(false),
        Err(e) => return Err(e),
    };

    // Step 1: Sweep predicate edges into `raw_edges`, staying within `budget_cap`.
    let mut raw_edges: Vec<(u64, u64)> = Vec::new();
    let mut raw_charged_cap = 0usize;
    let mut scanned = 0usize;
    let mut aborted_budget = false;

    for &(p, rev) in &preds {
        let dir = forward != rev;
        let perm = Perm::Pso;
        let gc = perm.col_of(crate::index::G);
        let mask = (1 << 1) | (1 << 2) | (1 << gc);
        let lo = [p, 0, 0, 0];
        let hi = [p, u64::MAX, u64::MAX, u64::MAX];
        let scan_res = ctx.snap.scan_between_cols(perm, lo, hi, mask, |c| {
            match c {
                Chunk::Block(b, s, e) => {
                    scanned = scanned.saturating_add(e - s);
                    let (ss, os, gs) = (&b.cols[1][s..e], &b.cols[2][s..e], &b.cols[gc][s..e]);
                    for i in 0..ss.len() {
                        if graph.accepts(gs[i]) {
                            let edge = if dir { (ss[i], os[i]) } else { (os[i], ss[i]) };
                            raw_edges.push(edge);
                        }
                    }
                }
                Chunk::Row(k) => {
                    scanned = scanned.saturating_add(1);
                    if graph.accepts(k[gc]) {
                        let edge = if dir { (k[1], k[2]) } else { (k[2], k[1]) };
                        raw_edges.push(edge);
                    }
                }
            }
            if scanned >= CHECK_STRIDE {
                scanned = 0;
                ctx.check()?;
            }
            if raw_edges.capacity() > raw_charged_cap {
                let bytes = (raw_edges.capacity() as u64).saturating_mul(16);
                if bytes > budget_cap || tc_charge.resize(bytes).is_err() {
                    aborted_budget = true;
                    return Ok(false);
                }
                raw_charged_cap = raw_edges.capacity();
            }
            Ok(true)
        });
        scan_res?;
        if aborted_budget {
            return Ok(false);
        }
    }
    ctx.check()?;

    let saved_len = out.len();

    // Empty edge relation: p+ has no solutions; p* only has zero-length (x, x) over graph nodes.
    if raw_edges.is_empty() {
        drop(raw_edges);
        drop(tc_charge);
        if spec.min == 0 {
            emit_isolated_zero_length(ctx, spec, graph, bound_starts, emit, &[], out)?;
        }
        return Ok(true);
    }

    raw_edges.sort_unstable();
    raw_edges.dedup();
    ctx.check()?;

    // Step 2: Collect sorted distinct endpoints `nodes: Vec<u64>` and build CSR.
    let m = raw_edges.len();
    let raw_bytes = (raw_edges.capacity() as u64).saturating_mul(16);
    let nodes_est_bytes = (m as u64).saturating_mul(16);
    if raw_bytes.saturating_add(nodes_est_bytes) > budget_cap
        || tc_charge
            .resize(raw_bytes.saturating_add(nodes_est_bytes))
            .is_err()
    {
        return Ok(false);
    }
    let mut nodes: Vec<u64> = Vec::with_capacity(m.saturating_mul(2).min(1 << 20));
    for (i, &(u, v)) in raw_edges.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        nodes.push(u);
        nodes.push(v);
    }
    nodes.sort_unstable();
    nodes.dedup();
    nodes.shrink_to_fit();

    let n = nodes.len();
    if u32::try_from(n).is_err() || u32::try_from(m).is_err() {
        return Ok(false);
    }

    let csr_bytes = (n as u64)
        .saturating_mul(13) // nodes(8) + offsets(4) + self_loop(1)
        .saturating_add((m as u64).saturating_mul(4))
        .saturating_add(64);
    if raw_bytes.saturating_add(csr_bytes) > budget_cap
        || tc_charge
            .resize(raw_bytes.saturating_add(csr_bytes))
            .is_err()
    {
        return Ok(false);
    }

    let mut offsets = vec![0u32; n + 1];
    let mut targets = Vec::with_capacity(m);
    let mut has_self_loop = vec![false; n];

    // `raw_edges` is sorted by `(u, v)` and `nodes` is sorted ascending, so `u` advances
    // monotonically in O(1) amortized while `v` resolves via binary search.
    let mut u_idx = 0usize;
    for (i, &(u, v)) in raw_edges.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        while nodes[u_idx] < u {
            u_idx += 1;
            offsets[u_idx] = targets.len() as u32;
        }
        debug_assert_eq!(nodes[u_idx], u);
        let v_idx = nodes.binary_search(&v).expect("edge endpoint in nodes");
        if u_idx == v_idx {
            has_self_loop[u_idx] = true;
        }
        targets.push(v_idx as u32);
    }
    while u_idx < n {
        u_idx += 1;
        offsets[u_idx] = targets.len() as u32;
    }
    drop(raw_edges);
    let _ = tc_charge.resize(csr_bytes);

    // Step 3: Iterative Tarjan's SCC algorithm (O(V + E), zero recursion).
    let tarjan_scratch_bytes = (n as u64).saturating_mul(32);
    if csr_bytes.saturating_add(tarjan_scratch_bytes) > budget_cap
        || tc_charge
            .resize(csr_bytes.saturating_add(tarjan_scratch_bytes))
            .is_err()
    {
        return Ok(false);
    }
    let (scc_of, scc_sizes) = tarjan_scc(ctx, n, &offsets, &targets)?;
    let k = scc_sizes.len();
    let base_after_tarjan = (n as u64)
        .saturating_mul(17) // nodes(8) + offsets(4) + self_loop(1) + scc_of(4)
        .saturating_add((m as u64).saturating_mul(4))
        .saturating_add((k as u64).saturating_mul(4));
    let _ = tc_charge.resize(base_after_tarjan);

    // Step 4: Fast path for same-variable `?x p+ ?x` and `?x p* ?x` — O(V + E), no DP needed!
    if sv.is_some() && sv == ov {
        if spec.min == 1 {
            match bound_starts {
                None => {
                    for u in 0..n {
                        if u.is_multiple_of(CHECK_STRIDE) {
                            ctx.check()?;
                        }
                        if scc_sizes[scc_of[u] as usize] >= 2 || has_self_loop[u] {
                            push_pair(sv, ov, gid, nodes[u], nodes[u], out);
                            if out.len().is_multiple_of(CHECK_STRIDE)
                                && let Err(e) = ctx.check_output(out.len(), out.width())
                            {
                                return rollback_on_mem_err(out, saved_len, e);
                            }
                        }
                    }
                }
                Some((starts, _)) => {
                    for (i, &x) in starts.iter().enumerate() {
                        if i.is_multiple_of(CHECK_STRIDE) {
                            ctx.check()?;
                        }
                        if let Ok(u) = nodes.binary_search(&x)
                            && (scc_sizes[scc_of[u] as usize] >= 2 || has_self_loop[u])
                        {
                            push_pair(sv, ov, gid, x, x, out);
                            if out.len().is_multiple_of(CHECK_STRIDE)
                                && let Err(e) = ctx.check_output(out.len(), out.width())
                            {
                                return rollback_on_mem_err(out, saved_len, e);
                            }
                        }
                    }
                }
            }
            if let Err(e) = ctx.check_output(out.len(), out.width()) {
                return rollback_on_mem_err(out, saved_len, e);
            }
            return Ok(true);
        }
        // spec.min == 0 with sv == ov: every node in the active graph reaches itself.
        drop(offsets);
        drop(targets);
        drop(has_self_loop);
        drop(scc_of);
        drop(scc_sizes);
        drop(tc_charge);
        // Emit nodes in the predicate subgraph first, then isolated graph nodes.
        match bound_starts {
            None => {
                for (i, &x) in nodes.iter().enumerate() {
                    if i.is_multiple_of(CHECK_STRIDE) {
                        ctx.check()?;
                    }
                    push_pair(sv, ov, gid, x, x, out);
                    if out.len().is_multiple_of(CHECK_STRIDE) {
                        ctx.check_output(out.len(), out.width())?;
                    }
                }
                ctx.check_output(out.len(), out.width())?;
                emit_isolated_zero_length(ctx, spec, graph, None, emit, &nodes, out)?;
            }
            Some((starts, _)) => {
                for (i, &x) in starts.iter().enumerate() {
                    if i.is_multiple_of(CHECK_STRIDE) {
                        ctx.check()?;
                    }
                    if nodes.binary_search(&x).is_ok() || is_node_in_graph(ctx, graph, x)? {
                        push_pair(sv, ov, gid, x, x, out);
                        if out.len().is_multiple_of(CHECK_STRIDE) {
                            ctx.check_output(out.len(), out.width())?;
                        }
                    }
                }
                ctx.check_output(out.len(), out.width())?;
            }
        }
        return Ok(true);
    }

    // Step 5: Build `scc_members` CSR and condensed DAG CSR (all DAG edges satisfy child < c).
    let dag_build_bytes = base_after_tarjan
        .saturating_add((k as u64).saturating_mul(16))
        .saturating_add((n as u64).saturating_mul(4))
        .saturating_add((m as u64).saturating_mul(4));
    if dag_build_bytes > budget_cap || tc_charge.resize(dag_build_bytes).is_err() {
        return Ok(false);
    }

    let (scc_mem_offsets, scc_mem_nodes) = build_scc_members(k, &scc_of, &scc_sizes);
    let (dag_offsets, dag_targets) = build_condensed_dag(
        ctx,
        k,
        &offsets,
        &targets,
        &scc_of,
        &scc_mem_offsets,
        &scc_mem_nodes,
    )?;

    // Original node-level CSR is no longer needed.
    drop(offsets);
    drop(targets);

    // Optional per-SCC active start-node CSR when `bound_starts` is provided.
    let active_sources: Option<(Vec<u32>, Vec<u32>)> =
        bound_starts.map(|(starts, _)| build_active_sources(k, starts, &nodes, &scc_of));

    let base_dp_bytes = (n as u64)
        .saturating_mul(17) // nodes(8) + self_loop(1) + scc_of(4) + scc_mem_nodes(4)
        .saturating_add((k as u64).saturating_mul(16))
        .saturating_add((dag_targets.len() as u64).saturating_mul(4));
    let _ = tc_charge.resize(base_dp_bytes);

    // Step 6: Striped bitset DAG DP.
    let avail = budget_cap.saturating_sub(base_dp_bytes);
    let row_min_bytes = (k as u64).saturating_mul(8);
    if avail < row_min_bytes {
        return Ok(false);
    }
    let total_words = k.div_ceil(64);
    let max_words_budget = (avail / row_min_bytes).max(1) as usize;
    let target_words = (stripe_target_bytes / row_min_bytes.max(1)).max(1) as usize;
    let words_per_row = total_words.min(max_words_budget).min(target_words).max(1);
    let stripe_width = words_per_row.saturating_mul(64);
    let num_stripes = k.div_ceil(stripe_width);
    if num_stripes > MAX_STRIPES {
        return Ok(false);
    }

    let bitset_len = k.saturating_mul(words_per_row);
    let bitset_bytes = (bitset_len as u64).saturating_mul(8);
    if base_dp_bytes.saturating_add(bitset_bytes) > budget_cap
        || tc_charge
            .resize(base_dp_bytes.saturating_add(bitset_bytes))
            .is_err()
    {
        return Ok(false);
    }
    let mut bitset = vec![0u64; bitset_len];

    let mut stripe_lo = 0usize;
    while stripe_lo < k {
        let stripe_hi = (stripe_lo + stripe_width).min(k);
        let rows_in_stripe = k - stripe_lo;
        let stripe_words = (stripe_hi - stripe_lo).div_ceil(64);
        bitset[..rows_in_stripe * stripe_words].fill(0);

        // Reverse-topological DP pass: every DAG edge satisfies `child < c`, so no SCC
        // below `stripe_lo` can reach any target in `[stripe_lo..stripe_hi)`.
        for c in stripe_lo..k {
            if (c - stripe_lo).is_multiple_of(1_024) {
                ctx.check()?;
            }
            let d_lo = dag_offsets[c] as usize;
            let d_hi = dag_offsets[c + 1] as usize;
            if d_lo == d_hi {
                continue;
            }
            let dst_off = (c - stripe_lo) * stripe_words;
            for &child_u32 in &dag_targets[d_lo..d_hi] {
                let child = child_u32 as usize;
                debug_assert!(child < c, "Tarjan SCC IDs must be in reverse topo order");
                if child < stripe_lo {
                    continue;
                }
                if child < stripe_hi {
                    let rel = child - stripe_lo;
                    bitset[dst_off + (rel >> 6)] |= 1u64 << (rel & 63);
                }
                let src_off = (child - stripe_lo) * stripe_words;
                let (earlier, rest) = bitset.split_at_mut(dst_off);
                let src = &earlier[src_off..src_off + stripe_words];
                let dst = &mut rest[..stripe_words];
                for (d, &s) in dst.iter_mut().zip(src) {
                    *d |= s;
                }
            }
        }

        // Emission pass for all pairs `(u, v)` whose target `v` lives in `[stripe_lo..stripe_hi)`.
        let mut emitted_since_check = 0usize;
        for c in stripe_lo..k {
            if (c - stripe_lo).is_multiple_of(1_024) {
                ctx.check()?;
            }
            let sources: &[u32] = match &active_sources {
                None => {
                    &scc_mem_nodes[scc_mem_offsets[c] as usize..scc_mem_offsets[c + 1] as usize]
                }
                Some((a_off, a_nodes)) => &a_nodes[a_off[c] as usize..a_off[c + 1] as usize],
            };
            if sources.is_empty() {
                continue;
            }

            // 1. Intra-SCC pairs (emitted in the unique stripe containing `c`).
            if c < stripe_hi {
                if scc_sizes[c] >= 2 {
                    let members = &scc_mem_nodes
                        [scc_mem_offsets[c] as usize..scc_mem_offsets[c + 1] as usize];
                    for &u in sources {
                        let xu = nodes[u as usize];
                        for &v in members {
                            let yv = nodes[v as usize];
                            if forward {
                                push_pair(sv, ov, gid, xu, yv, out);
                            } else {
                                push_pair(sv, ov, gid, yv, xu, out);
                            }
                            emitted_since_check += 1;
                            if emitted_since_check >= CHECK_STRIDE {
                                emitted_since_check = 0;
                                ctx.check()?;
                                if let Err(e) = ctx.check_output(out.len(), out.width()) {
                                    return rollback_on_mem_err(out, saved_len, e);
                                }
                            }
                        }
                    }
                } else {
                    for &u in sources {
                        if spec.min == 0 || has_self_loop[u as usize] {
                            let xu = nodes[u as usize];
                            push_pair(sv, ov, gid, xu, xu, out);
                            emitted_since_check += 1;
                            if emitted_since_check >= CHECK_STRIDE {
                                emitted_since_check = 0;
                                ctx.check()?;
                                if let Err(e) = ctx.check_output(out.len(), out.width()) {
                                    return rollback_on_mem_err(out, saved_len, e);
                                }
                            }
                        }
                    }
                }
            }

            // 2. Inter-SCC pairs from `c` to every reachable target SCC in this stripe.
            let row_off = (c - stripe_lo) * stripe_words;
            let row_bits = &bitset[row_off..row_off + stripe_words];
            for (w_idx, &word) in row_bits.iter().enumerate() {
                let mut w = word;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let target_scc = stripe_lo + (w_idx << 6) + bit;
                    let target_members = &scc_mem_nodes[scc_mem_offsets[target_scc] as usize
                        ..scc_mem_offsets[target_scc + 1] as usize];
                    for &u in sources {
                        let xu = nodes[u as usize];
                        for &v in target_members {
                            let yv = nodes[v as usize];
                            if forward {
                                push_pair(sv, ov, gid, xu, yv, out);
                            } else {
                                push_pair(sv, ov, gid, yv, xu, out);
                            }
                            emitted_since_check += 1;
                            if emitted_since_check >= CHECK_STRIDE {
                                emitted_since_check = 0;
                                ctx.check()?;
                                if let Err(e) = ctx.check_output(out.len(), out.width()) {
                                    return rollback_on_mem_err(out, saved_len, e);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Err(e) = ctx.check_output(out.len(), out.width()) {
            return rollback_on_mem_err(out, saved_len, e);
        }
        stripe_lo = stripe_hi;
    }

    // Free all DP working memory before scanning isolated zero-length nodes for `p*`.
    drop(bitset);
    drop(dag_offsets);
    drop(dag_targets);
    drop(scc_mem_offsets);
    drop(scc_mem_nodes);
    drop(active_sources);
    drop(scc_of);
    drop(scc_sizes);
    drop(has_self_loop);
    drop(tc_charge);

    if spec.min == 0 {
        emit_isolated_zero_length(ctx, spec, graph, bound_starts, emit, &nodes, out)?;
    }
    Ok(true)
}

/// Output column configuration for emitting `(s, o)` pairs from a property path.
#[derive(Clone, Copy)]
struct EmitTarget {
    sv: Option<VarId>,
    ov: Option<VarId>,
    gid: Option<Id>,
}

/// Emit zero-length `(x, x)` solutions for active-graph nodes that have no edges in the
/// path's predicate subgraph (`p_nodes`, sorted ascending).
fn emit_isolated_zero_length(
    ctx: &Ctx,
    spec: &PathSpec,
    graph: &GraphFilter,
    bound_starts: Option<(&[u64], bool)>,
    emit: EmitTarget,
    p_nodes: &[u64],
    out: &mut Table,
) -> Result<()> {
    match bound_starts {
        None => {
            let mut starts = StartNodes::new(spec);
            while let Some(chunk) = starts.next(ctx, graph)? {
                for x in chunk {
                    if p_nodes.binary_search(&x).is_err() {
                        push_pair(emit.sv, emit.ov, emit.gid, x, x, out);
                    }
                }
                ctx.check_output(out.len(), out.width())?;
            }
        }
        Some((starts, _)) => {
            for (i, &x) in starts.iter().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    ctx.check()?;
                }
                if p_nodes.binary_search(&x).is_err() && is_node_in_graph(ctx, graph, x)? {
                    push_pair(emit.sv, emit.ov, emit.gid, x, x, out);
                    if out.len().is_multiple_of(CHECK_STRIDE) {
                        ctx.check_output(out.len(), out.width())?;
                    }
                }
            }
            ctx.check_output(out.len(), out.width())?;
        }
    }
    Ok(())
}

/// Iterative Tarjan's SCC algorithm over CSR `(offsets, targets)` with `n` vertices.
///
/// Returns `(scc_of, scc_sizes)` where SCC IDs `0..k` are guaranteed to be in reverse
/// topological order (every inter-SCC edge `u -> v` satisfies `scc_of[v] < scc_of[u]`).
fn tarjan_scc(
    ctx: &Ctx,
    n: usize,
    offsets: &[u32],
    targets: &[u32],
) -> Result<(Vec<u32>, Vec<u32>)> {
    const UNVISITED: u32 = u32::MAX;
    let mut disc = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<u32> = Vec::with_capacity(n.min(4_096));
    let mut call_stack: Vec<(u32, u32)> = Vec::with_capacity(n.min(4_096));
    let mut scc_of = vec![0u32; n];
    let mut scc_sizes: Vec<u32> = Vec::new();

    let mut timer = 0u32;
    let mut scc_count = 0u32;
    let mut steps = 0usize;

    for root in 0..n as u32 {
        if disc[root as usize] != UNVISITED {
            continue;
        }
        disc[root as usize] = timer;
        low[root as usize] = timer;
        timer += 1;
        tarjan_stack.push(root);
        on_stack[root as usize] = true;
        call_stack.push((root, offsets[root as usize]));

        while let Some(&mut (u, ref mut edge_idx)) = call_stack.last_mut() {
            steps += 1;
            if steps.is_multiple_of(CHECK_STRIDE) {
                ctx.check()?;
            }
            let end = offsets[u as usize + 1];
            if *edge_idx < end {
                let v = targets[*edge_idx as usize];
                *edge_idx += 1;
                if disc[v as usize] == UNVISITED {
                    disc[v as usize] = timer;
                    low[v as usize] = timer;
                    timer += 1;
                    tarjan_stack.push(v);
                    on_stack[v as usize] = true;
                    call_stack.push((v, offsets[v as usize]));
                } else if on_stack[v as usize] {
                    low[u as usize] = low[u as usize].min(disc[v as usize]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    low[parent as usize] = low[parent as usize].min(low[u as usize]);
                }
                if low[u as usize] == disc[u as usize] {
                    let sid = scc_count;
                    scc_count += 1;
                    let mut size = 0u32;
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w as usize] = false;
                        scc_of[w as usize] = sid;
                        size += 1;
                        if w == u {
                            break;
                        }
                    }
                    scc_sizes.push(size);
                }
            }
        }
    }
    ctx.check()?;
    Ok((scc_of, scc_sizes))
}

fn build_scc_members(k: usize, scc_of: &[u32], scc_sizes: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let mut offsets = Vec::with_capacity(k + 1);
    let mut sum = 0u32;
    offsets.push(0);
    for &sz in scc_sizes {
        sum += sz;
        offsets.push(sum);
    }
    let mut cursors = offsets[..k].to_vec();
    let mut nodes = vec![0u32; scc_of.len()];
    for (u, &c) in scc_of.iter().enumerate() {
        let pos = &mut cursors[c as usize];
        nodes[*pos as usize] = u as u32;
        *pos += 1;
    }
    (offsets, nodes)
}

fn build_condensed_dag(
    ctx: &Ctx,
    k: usize,
    offsets: &[u32],
    targets: &[u32],
    scc_of: &[u32],
    scc_mem_offsets: &[u32],
    scc_mem_nodes: &[u32],
) -> Result<(Vec<u32>, Vec<u32>)> {
    let mut dag_offsets = Vec::with_capacity(k + 1);
    let mut dag_targets = Vec::new();
    let mut seen_stamp = vec![0u32; k];
    dag_offsets.push(0);

    for c in 0..k {
        if c.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        let stamp = (c as u32) + 1;
        seen_stamp[c] = stamp;
        let members = &scc_mem_nodes[scc_mem_offsets[c] as usize..scc_mem_offsets[c + 1] as usize];
        for &u in members {
            let e_lo = offsets[u as usize] as usize;
            let e_hi = offsets[u as usize + 1] as usize;
            for &v in &targets[e_lo..e_hi] {
                let cv = scc_of[v as usize] as usize;
                if seen_stamp[cv] != stamp {
                    seen_stamp[cv] = stamp;
                    dag_targets.push(cv as u32);
                }
            }
        }
        dag_offsets.push(dag_targets.len() as u32);
    }
    Ok((dag_offsets, dag_targets))
}

fn build_active_sources(
    k: usize,
    starts: &[u64],
    nodes: &[u64],
    scc_of: &[u32],
) -> (Vec<u32>, Vec<u32>) {
    let mut counts = vec![0u32; k];
    let mut matched: Vec<u32> = Vec::new();
    for &x in starts {
        if let Ok(u) = nodes.binary_search(&x) {
            counts[scc_of[u] as usize] += 1;
            matched.push(u as u32);
        }
    }
    let mut offsets = Vec::with_capacity(k + 1);
    let mut sum = 0u32;
    offsets.push(0);
    for &c in &counts {
        sum += c;
        offsets.push(sum);
    }
    let mut cursors = offsets[..k].to_vec();
    let mut active = vec![0u32; matched.len()];
    for u in matched {
        let c = scc_of[u as usize] as usize;
        let pos = &mut cursors[c];
        active[*pos as usize] = u;
        *pos += 1;
    }
    (offsets, active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use rustc_hash::{FxHashMap, FxHashSet};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn load_trig(trig: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store
    }

    fn run_select(store: &Store, sparql: &str) -> Vec<Vec<String>> {
        run_select_opts(store, sparql, QueryOptions::default()).unwrap()
    }

    fn run_select_opts(
        store: &Store,
        sparql: &str,
        opts: QueryOptions,
    ) -> Result<Vec<Vec<String>>> {
        let res = query(store.snapshot(), sparql, &opts)?;
        let mut rows: Vec<Vec<String>> = res
            .test_application_rows()
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|cell| cell.map_or_else(String::new, |t| t.to_string()))
                    .collect()
            })
            .collect();
        rows.sort();
        Ok(rows)
    }

    fn run_ask(store: &Store, sparql: &str) -> bool {
        query(store.snapshot(), sparql, &QueryOptions::default())
            .unwrap()
            .boolean
    }

    /// Reference reachability via plain BFS over an explicit edge list + full node set.
    fn ref_closure(
        edges: &[(&str, &str)],
        all_nodes: &[&str],
        zero_length: bool,
    ) -> FxHashSet<(String, String)> {
        let mut adj: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
        for &(u, v) in edges {
            adj.entry(u).or_default().push(v);
        }
        let mut out = FxHashSet::default();
        for &start in all_nodes {
            let mut seen = FxHashSet::default();
            let mut stack = vec![start];
            if zero_length {
                seen.insert(start);
                out.insert((start.to_string(), start.to_string()));
            }
            while let Some(u) = stack.pop() {
                if let Some(ns) = adj.get(u) {
                    for &v in ns {
                        if seen.insert(v) {
                            out.insert((start.to_string(), v.to_string()));
                            stack.push(v);
                        }
                    }
                }
            }
        }
        out
    }

    fn ex(name: &str) -> String {
        format!("<http://ex.org/{name}>")
    }

    #[test]
    fn property_path_cycles_self_loops_disconnected_and_inverse_match_reference() {
        // Graph with:
        // - 3-cycle: c1 -> c2 -> c3 -> c1
        // - tail entering cycle: t0 -> c1, exit from cycle: c2 -> exit1 -> exit2
        // - self-loop: s0 -> s0, s0 -> s1
        // - disconnected pair: d1 -> d2
        // - isolated nodes via another predicate :other: iso1 :other iso2
        // - second predicate :q for alternatives: d2 :q c1
        let ttl = r#"
            @prefix ex: <http://ex.org/> .
            ex:c1 ex:p ex:c2 .
            ex:c2 ex:p ex:c3 .
            ex:c3 ex:p ex:c1 .
            ex:t0 ex:p ex:c1 .
            ex:c2 ex:p ex:exit1 .
            ex:exit1 ex:p ex:exit2 .
            ex:s0 ex:p ex:s0 .
            ex:s0 ex:p ex:s1 .
            ex:d1 ex:p ex:d2 .
            ex:iso1 ex:other ex:iso2 .
            ex:d2 ex:q ex:c1 .
        "#;
        let store = load_trig(ttl);
        let p_edges = [
            ("c1", "c2"),
            ("c2", "c3"),
            ("c3", "c1"),
            ("t0", "c1"),
            ("c2", "exit1"),
            ("exit1", "exit2"),
            ("s0", "s0"),
            ("s0", "s1"),
            ("d1", "d2"),
        ];
        let all_nodes = [
            "c1", "c2", "c3", "t0", "exit1", "exit2", "s0", "s1", "d1", "d2", "iso1", "iso2",
        ];

        // 1. Unbound (Var, Var) for p+, p*, ^p+, ^p*, (p|q)+, (p|^q)*, same-var ?x p+ ?x / ?x p* ?x
        let p_plus_ref = ref_closure(&p_edges, &all_nodes, false);
        let p_star_ref = ref_closure(&p_edges, &all_nodes, true);

        let check_pairs = |query: &str, expected: &FxHashSet<(String, String)>| {
            let got = run_select(&store, query);
            let mut exp: Vec<Vec<String>> =
                expected.iter().map(|(a, b)| vec![ex(a), ex(b)]).collect();
            exp.sort();
            assert_eq!(got, exp, "query failed: {query}");
        };

        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
            &p_plus_ref,
        );
        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p* ?y }",
            &p_star_ref,
        );

        let rev_edges: Vec<(&str, &str)> = p_edges.iter().map(|&(a, b)| (b, a)).collect();
        let rev_plus_ref = ref_closure(&rev_edges, &all_nodes, false);
        let rev_star_ref = ref_closure(&rev_edges, &all_nodes, true);
        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ^ex:p+ ?y }",
            &rev_plus_ref,
        );
        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ^ex:p* ?y }",
            &rev_star_ref,
        );

        let mut alt_edges = p_edges.to_vec();
        alt_edges.push(("d2", "c1"));
        let alt_plus_ref = ref_closure(&alt_edges, &all_nodes, false);
        let alt_star_ref = ref_closure(&alt_edges, &all_nodes, true);
        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x (ex:p|ex:q)+ ?y }",
            &alt_plus_ref,
        );
        check_pairs(
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x (ex:p|ex:q)* ?y }",
            &alt_star_ref,
        );

        // Same-variable ?x p+ ?x (only cycle members c1, c2, c3 and self-loop s0!)
        let got_same_plus = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x WHERE { ?x ex:p+ ?x }",
        );
        let mut exp_same_plus: Vec<Vec<String>> = ["c1", "c2", "c3", "s0"]
            .into_iter()
            .map(|n| vec![ex(n)])
            .collect();
        exp_same_plus.sort();
        assert_eq!(got_same_plus, exp_same_plus);

        // Same-variable ?x p* ?x (every node in active graph)
        let got_same_star = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x WHERE { ?x ex:p* ?x }",
        );
        let mut exp_same_star: Vec<Vec<String>> =
            all_nodes.into_iter().map(|n| vec![ex(n)]).collect();
        exp_same_star.sort();
        assert_eq!(got_same_star, exp_same_star);

        // 2. (Const, Const) bidirectional BFS exhaustive check over every pair + absent node!
        let test_nodes = [
            "c1", "c2", "c3", "t0", "exit1", "exit2", "s0", "s1", "d1", "d2", "iso1", "absent",
        ];
        for &a in &test_nodes {
            for &b in &test_nodes {
                let want_plus = p_plus_ref.contains(&(a.to_string(), b.to_string()));
                let want_star = a == b || want_plus;
                let got_plus = run_ask(
                    &store,
                    &format!("PREFIX ex: <http://ex.org/> ASK {{ ex:{a} ex:p+ ex:{b} }}"),
                );
                let got_star = run_ask(
                    &store,
                    &format!("PREFIX ex: <http://ex.org/> ASK {{ ex:{a} ex:p* ex:{b} }}"),
                );
                assert_eq!(got_plus, want_plus, "ASK ex:{a} ex:p+ ex:{b}");
                assert_eq!(got_star, want_star, "ASK ex:{a} ex:p* ex:{b}");

                // Also check eager SELECT (which goes through path_graph rather than PathWalk)
                let sel_plus = run_select(
                    &store,
                    &format!(
                        "PREFIX ex: <http://ex.org/> SELECT (1 AS ?ok) WHERE {{ ex:{a} ex:p+ ex:{b} }}"
                    ),
                );
                assert_eq!(
                    !sel_plus.is_empty(),
                    want_plus,
                    "SELECT ex:{a} ex:p+ ex:{b}"
                );
            }
        }
    }

    #[test]
    fn property_path_empty_graph_bnodes_literals_and_named_graphs() {
        // Empty graph
        let empty = Store::in_memory(StoreOptions::default());
        assert!(
            run_select(
                &empty,
                "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }"
            )
            .is_empty()
        );
        assert!(
            run_select(
                &empty,
                "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p* ?y }"
            )
            .is_empty()
        );
        assert!(run_ask(
            &empty,
            "PREFIX ex: <http://ex.org/> ASK { ex:a ex:p* ex:a }"
        ));
        assert!(!run_ask(
            &empty,
            "PREFIX ex: <http://ex.org/> ASK { ex:a ex:p+ ex:a }"
        ));

        // Blank nodes, inline integer literals, and interned string literals + named graphs
        let trig = r#"
            @prefix ex: <http://ex.org/> .
            GRAPH ex:g1 {
                _:b1 ex:p _:b2 .
                _:b2 ex:p 42 .
                ex:k ex:p "hello world" .
            }
            GRAPH ex:g2 {
                ex:a ex:p ex:b .
                ex:b ex:p ex:a .
                ex:alone ex:other 99 .
            }
        "#;
        let store = load_trig(trig);

        let g_plus = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?g ?x ?y WHERE { GRAPH ?g { ?x ex:p+ ?y } }",
        );
        // g1: (b1,b2), (b1,42), (b2,42), (k,"hello world") -> 4 pairs
        // g2: (a,a), (a,b), (b,a), (b,b) -> 4 pairs
        assert_eq!(g_plus.len(), 8);

        let g_star = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?g ?x ?y WHERE { GRAPH ?g { ?x ex:p* ?y } }",
        );
        // g1 nodes: _:b1, _:b2, 42, ex:k, "hello world" (5 self pairs) + 4 non-self = 9
        // g2 nodes: ex:a, ex:b, ex:alone, 99 -> 4 from cycle + 2 isolated = 6
        assert_eq!(g_star.len(), 15);

        assert!(run_ask(
            &store,
            "PREFIX ex: <http://ex.org/> ASK { GRAPH ex:g1 { ex:k ex:p+ \"hello world\" } }"
        ));
        assert!(!run_ask(
            &store,
            "PREFIX ex: <http://ex.org/> ASK { GRAPH ex:g2 { ex:k ex:p+ \"hello world\" } }"
        ));
    }

    #[test]
    fn property_path_bound_from_left_deep_chain_and_budget_fallback() {
        // Build a 160-node graph with chains + cycles + 50 seed nodes (above BOUND_TC_MIN_STARTS)
        // plus some seeds that are in another predicate and some seeds absent from the graph.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let mut edges: Vec<(String, String)> = Vec::new();
        let mut all_nodes: FxHashSet<String> = FxHashSet::default();
        for i in 0..150usize {
            let a = format!("n{i}");
            let b = format!("n{}", i + 1);
            ttl.push_str(&format!("ex:{a} ex:p ex:{b} .\n"));
            edges.push((a.clone(), b.clone()));
            all_nodes.insert(a);
            all_nodes.insert(b);
        }
        // Add a few back-edges creating multi-node SCCs across the chain.
        for &(from, to) in &[(10, 5), (45, 40), (120, 115)] {
            let a = format!("n{from}");
            let b = format!("n{to}");
            ttl.push_str(&format!("ex:{a} ex:p ex:{b} .\n"));
            edges.push((a, b));
        }
        // Isolated node with another predicate + seeds in a separate graph-queryable type.
        ttl.push_str("ex:iso ex:other ex:iso2 .\n");
        all_nodes.insert("iso".to_string());
        all_nodes.insert("iso2".to_string());
        for i in (0..150).step_by(3) {
            ttl.push_str(&format!("ex:n{i} ex:seed true .\n"));
        }
        ttl.push_str("ex:iso ex:seed true .\n");

        let store = load_trig(&ttl);
        let edge_refs: Vec<(&str, &str)> = edges
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let node_refs: Vec<&str> = all_nodes.iter().map(String::as_str).collect();
        let ref_plus = ref_closure(&edge_refs, &node_refs, false);
        let ref_star = ref_closure(&edge_refs, &node_refs, true);

        // 1. Bound-from-left forward: ?x ex:seed true . ?x ex:p+ ?y
        let got_fwd_plus = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:seed true . ?x ex:p+ ?y }",
        );
        let seeds: FxHashSet<String> = (0..150)
            .step_by(3)
            .map(|i| format!("n{i}"))
            .chain(std::iter::once("iso".to_string()))
            .collect();
        let mut exp_fwd_plus: Vec<Vec<String>> = ref_plus
            .iter()
            .filter(|(a, _)| seeds.contains(a))
            .map(|(a, b)| vec![ex(a), ex(b)])
            .collect();
        exp_fwd_plus.sort();
        assert_eq!(got_fwd_plus, exp_fwd_plus);

        // 2. Bound-from-left forward with p* (including isolated seed ex:iso!)
        let got_fwd_star = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:seed true . ?x ex:p* ?y }",
        );
        let mut exp_fwd_star: Vec<Vec<String>> = ref_star
            .iter()
            .filter(|(a, _)| seeds.contains(a))
            .map(|(a, b)| vec![ex(a), ex(b)])
            .collect();
        exp_fwd_star.sort();
        assert_eq!(got_fwd_star, exp_fwd_star);

        // 3. Bound-from-left backward: ?y ex:seed true . ?x ex:p+ ?y
        let got_bwd_plus = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?y ex:seed true . ?x ex:p+ ?y }",
        );
        let mut exp_bwd_plus: Vec<Vec<String>> = ref_plus
            .iter()
            .filter(|(_, b)| seeds.contains(b))
            .map(|(a, b)| vec![ex(a), ex(b)])
            .collect();
        exp_bwd_plus.sort();
        assert_eq!(got_bwd_plus, exp_bwd_plus);

        // 4. Tight memory budget forces clean fallback from SCC+Bitset DP to streaming BFS
        //    while still producing the exact same answer when the output fits!
        let small_ttl = r#"
            @prefix ex: <http://ex.org/> .
            ex:a ex:p ex:b .
            ex:b ex:p ex:c .
            ex:c ex:p ex:d .
            ex:d ex:p ex:b .
        "#;
        let small_store = load_trig(small_ttl);
        let expected_small = run_select(
            &small_store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
        );
        // Very tight budget (24 KiB -> budget_cap = 12 KiB < 16 KiB floor -> forces fallback).
        let opts = QueryOptions {
            max_memory_bytes: Some(24 * 1024),
            ..QueryOptions::default()
        };
        let got_fallback = run_select_opts(
            &small_store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
            opts,
        )
        .unwrap();
        assert_eq!(got_fallback, expected_small);

        // 5. Cancellation must propagate cleanly during path evaluation.
        let cancel = Arc::new(AtomicBool::new(true));
        let cancel_opts = QueryOptions {
            cancel: Some(cancel),
            ..QueryOptions::default()
        };
        let err = run_select_opts(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
            cancel_opts,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );

        // 6. Complex non-simple path (ex:p/ex:p)+ falls back cleanly and returns exact pairs.
        let two_step = run_select(
            &small_store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x (ex:p/ex:p)+ ?y }",
        );
        // a->b->c->d->b: 2-step edges: a->c, b->d, c->b, d->c; transitive closure of those:
        // {b,c,d} is a 3-cycle, a reaches {b,c,d}. Total = 3 + 9 = 12 pairs.
        assert_eq!(two_step.len(), 12);
    }

    #[test]
    fn property_path_multi_stripe_bitset_dp_matches_reference() {
        // 220 nodes forming a DAG with cross-edges + 2 small cycles -> >200 SCCs (>3 u64 words).
        // Run with a tight budget so `words_per_row == 1` (forcing 4 distinct bitset stripes!)
        // and verify exact parity against reference BFS.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let mut edges: Vec<(String, String)> = Vec::new();
        let mut all_nodes: Vec<String> = (0..220).map(|i| format!("v{i}")).collect();
        for i in 0..219usize {
            if i % 11 != 10 {
                edges.push((format!("v{i}"), format!("v{}", i + 1)));
                ttl.push_str(&format!("ex:v{i} ex:p ex:v{} .\n", i + 1));
            }
            if i + 23 < 220 && i % 7 == 0 {
                edges.push((format!("v{i}"), format!("v{}", i + 23)));
                ttl.push_str(&format!("ex:v{i} ex:p ex:v{} .\n", i + 23));
            }
        }
        // Two cycles inside the graph.
        for &(a, b) in &[(3, 0), (150, 148)] {
            edges.push((format!("v{a}"), format!("v{b}")));
            ttl.push_str(&format!("ex:v{a} ex:p ex:v{b} .\n"));
        }
        all_nodes.sort();
        let store = load_trig(&ttl);

        let edge_refs: Vec<(&str, &str)> = edges
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let node_refs: Vec<&str> = all_nodes.iter().map(String::as_str).collect();
        let expected_plus = ref_closure(&edge_refs, &node_refs, false);

        // With ~216 SCCs, `base_dp_bytes` is ~8 KiB and `1 word/row` is ~1.7 KiB while
        // `4 words/row` is ~6.9 KiB. Setting max_memory_bytes so `budget_cap` allows 1–2
        // words/row forces multiple stripes in `try_eval_var_var`.
        let p_id = store
            .snapshot()
            .lookup_iri("http://ex.org/p")
            .expect("predicate id")
            .0;
        let spec = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(1),
            min: 1,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        // Force `target_words = 1` (64 SCCs/stripe -> 4 stripes for ~216 SCCs) to exercise
        // cross-stripe bitset DP and exact pair emission.
        let ctx = Ctx::new(store.snapshot());
        let mut out = Table::new(vec![0, 1]);
        let handled = try_eval_var_var_with_stripe_cap(
            &ctx,
            &spec,
            &GraphFilter::Default,
            None,
            EmitTarget {
                sv: Some(0),
                ov: Some(1),
                gid: None,
            },
            1,
            &mut out,
        )
        .unwrap();
        assert!(
            handled,
            "expected multi-stripe SCC+Bitset DP to handle graph"
        );
        assert_eq!(out.len(), expected_plus.len());

        // Also verify full query execution matches exact expected pairs.
        let got = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
        );
        let mut exp: Vec<Vec<String>> = expected_plus
            .iter()
            .map(|(a, b)| vec![ex(a), ex(b)])
            .collect();
        exp.sort();
        assert_eq!(got, exp);
    }
}
