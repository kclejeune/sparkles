//! Transitive closure for `(Var, Var)` SPARQL property paths (`p+`, `p*`, `^p`, `(p|q)+`)
//! via iterative Tarjan SCC condensation and striped bitset DAG DP.
//!
//! When a simple or predicate-alternative transitive path fits within the query's working
//! memory budget, this module sweeps the predicate's edges once into a compact CSR,
//! condenses cycles into a DAG with iterative Tarjan's algorithm (whose SCC IDs are
//! already in reverse topological order), and propagates reachability across the DAG using
//! cache-friendly striped 64-bit bitsets.
//!
//! All scratch, CSR, Tarjan, DAG, active-source, and bitset buffers are admitted by
//! physical capacity before allocation (including reallocation overlap). If the predicate
//! graph exceeds the working memory budget, or if the path is counted
//! (`spec.count.is_some()`), single-step (`spec.max_one`), or uses a complex non-simple
//! edge plan (`spec.simple.is_none() && spec.preds.is_none()`), [`try_eval_var_var`]
//! rolls back any provisional output storage and returns `Ok(false)` so the caller falls
//! back cleanly to streaming per-node BFS.

use super::ctx::{Charge, Ctx};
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
pub(super) const BOUND_TC_MIN_STARTS: usize = 32;

/// Target bitset stripe memory (16 MiB) for L3 cache residency.
const TARGET_STRIPE_BYTES: u64 = 16 << 20;

/// Maximum stripes allowed before falling back to per-node BFS to avoid excessive DAG scans.
const MAX_STRIPES: usize = 256;

/// Cancellation poll stride in inner loops (rows, edges, or bitset words).
const CHECK_STRIDE: usize = 4_096;

#[cfg(test)]
thread_local! {
    pub(super) static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

use super::ctx::is_memory_refusal as is_memory_budget_error;

#[inline]
fn vec_bytes<T>(v: &Vec<T>) -> u64 {
    (v.capacity() as u64).saturating_mul(std::mem::size_of::<T>() as u64)
}

/// Reserve room for `more` elements in `vec`, admitting reallocation overlap
/// (`other_bytes + old_cap + new_cap`) against `budget_cap` and `charge` BEFORE growing.
///
/// Returns `Ok(true)` if the reservation succeeded, `Ok(false)` if it would exceed
/// `budget_cap` or the query/server memory budget (leaving `vec` unchanged), or `Err` for
/// non-memory errors.
#[cold]
fn reserve_budgeted<T>(
    vec: &mut Vec<T>,
    more: usize,
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<bool> {
    if vec.capacity() - vec.len() >= more {
        return Ok(true);
    }
    let elem = std::mem::size_of::<T>() as u64;
    let old_bytes = vec_bytes(vec);
    let Some(need) = vec.len().checked_add(more) else {
        return Ok(false);
    };
    let target = need.max(vec.capacity().saturating_mul(2)).max(64);
    let try_grow = |vec: &mut Vec<T>, cap: usize| -> Result<bool> {
        let new_bytes = (cap as u64).saturating_mul(elem);
        let peak = other_bytes
            .saturating_add(old_bytes)
            .saturating_add(new_bytes);
        if peak > budget_cap {
            return Ok(false);
        }
        match charge.resize(peak) {
            Ok(()) => {}
            Err(e) if is_memory_budget_error(&e) => return Ok(false),
            Err(e) => return Err(e),
        }
        if vec.try_reserve_exact(cap - vec.len()).is_err() {
            let _ = charge.resize(other_bytes.saturating_add(old_bytes));
            return Ok(false);
        }
        let actual = other_bytes.saturating_add(vec_bytes(vec));
        if actual > budget_cap {
            let _ = charge.resize(actual);
            return Ok(false);
        }
        match charge.resize(actual) {
            Ok(()) => Ok(true),
            Err(e) if is_memory_budget_error(&e) => Ok(false),
            Err(e) => Err(e),
        }
    };
    if try_grow(vec, target)? {
        return Ok(true);
    }
    if target > need {
        return try_grow(vec, need);
    }
    Ok(false)
}

/// Allocate an exact-capacity `Vec<T>` of length `len` filled with `fill`, admitting
/// `other_bytes + len * size_of::<T>()` against `budget_cap` and `charge` beforehand.
fn alloc_filled_budgeted<T: Clone>(
    len: usize,
    fill: T,
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<Vec<T>>> {
    let bytes = (len as u64).saturating_mul(std::mem::size_of::<T>() as u64);
    let total = other_bytes.saturating_add(bytes);
    if total > budget_cap {
        return Ok(None);
    }
    match charge.resize(total) {
        Ok(()) => {}
        Err(e) if is_memory_budget_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut v = Vec::new();
    if v.try_reserve_exact(len).is_err() {
        let _ = charge.resize(other_bytes);
        return Ok(None);
    }
    v.resize(len, fill);
    let actual = other_bytes.saturating_add(vec_bytes(&v));
    if actual > budget_cap {
        drop(v);
        let _ = charge.resize(other_bytes);
        return Ok(None);
    }
    match charge.resize(actual) {
        Ok(()) => Ok(Some(v)),
        Err(e) if is_memory_budget_error(&e) => {
            drop(v);
            let _ = charge.resize(other_bytes);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Allocate an empty `Vec<T>` with exact capacity `cap`, admitting `other_bytes + bytes`
/// against `budget_cap` and `charge` beforehand.
fn alloc_cap_budgeted<T>(
    cap: usize,
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<Vec<T>>> {
    let bytes = (cap as u64).saturating_mul(std::mem::size_of::<T>() as u64);
    let total = other_bytes.saturating_add(bytes);
    if total > budget_cap {
        return Ok(None);
    }
    match charge.resize(total) {
        Ok(()) => {}
        Err(e) if is_memory_budget_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut v = Vec::new();
    if v.try_reserve_exact(cap).is_err() {
        let _ = charge.resize(other_bytes);
        return Ok(None);
    }
    let actual = other_bytes.saturating_add(vec_bytes(&v));
    if actual > budget_cap {
        drop(v);
        let _ = charge.resize(other_bytes);
        return Ok(None);
    }
    match charge.resize(actual) {
        Ok(()) => Ok(Some(v)),
        Err(e) if is_memory_budget_error(&e) => {
            drop(v);
            let _ = charge.resize(other_bytes);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Output column configuration for emitting `(s, o)` pairs from a property path.
#[derive(Clone, Copy)]
pub(super) struct EmitTarget {
    pub(super) sv: Option<VarId>,
    pub(super) ov: Option<VarId>,
    pub(super) gid: Option<Id>,
}

#[inline]
fn push_pair(emit: EmitTarget, s: u64, o: u64, out: &mut Table) {
    if emit.sv.is_some() && emit.sv == emit.ov && s != o {
        return;
    }
    let mut row = [Id::UNDEF; 3];
    let mut len = 0;
    if emit.sv.is_some() {
        row[len] = Id(s);
        len += 1;
    }
    if emit.ov.is_some() && emit.ov != emit.sv {
        row[len] = Id(o);
        len += 1;
    }
    if let Some(g) = emit.gid {
        row[len] = g;
        len += 1;
    }
    out.push_row(&row[..len]);
}

/// Total physical capacity in bytes across all columns of `out`.
#[inline]
pub(super) fn table_cap_bytes(out: &Table) -> u64 {
    (out.cols
        .iter()
        .map(Vec::capacity)
        .fold(0usize, usize::saturating_add) as u64)
        .saturating_mul(std::mem::size_of::<Id>() as u64)
}

/// Like [`push_pair_admitted`], but maintains the output table's physical capacity in a
/// live `out_charge` so concurrent allocations (such as subsequent [`StartNodes`] refills
/// and BFS frontiers) account for the retained output columns without double-counting.
#[inline]
pub(super) fn push_pair_charged(
    ctx: &Ctx,
    emit: EmitTarget,
    s: u64,
    o: u64,
    out: &mut Table,
    out_charge: &Charge<'_>,
) -> Result<()> {
    if emit.sv.is_some() && emit.sv == emit.ov && s != o {
        return Ok(());
    }
    let next_len = out.len().saturating_add(1);
    let w = out.width();
    let will_grow = out.cols.iter().any(|c| c.len() == c.capacity());
    if will_grow {
        ctx.check_output_rows(next_len)?;
        let old_cap = out.cols.iter().map(Vec::capacity).max().unwrap_or(0);
        let doubled = next_len.max(old_cap.saturating_mul(2)).max(64);
        let peak_bytes = |cap: usize| {
            (cap.saturating_mul(w).saturating_add(old_cap) as u64)
                .saturating_mul(std::mem::size_of::<Id>() as u64)
        };
        let cur_charge = out_charge.bytes();
        let doubled_bytes = peak_bytes(doubled);
        let chosen_cap =
            if doubled > next_len && doubled_bytes.saturating_sub(cur_charge) > ctx.memory_room() {
                out_charge.resize(peak_bytes(next_len))?;
                next_len
            } else {
                match out_charge.resize(doubled_bytes) {
                    Ok(()) => doubled,
                    Err(e) if doubled > next_len && is_memory_budget_error(&e) => {
                        out_charge.resize(peak_bytes(next_len))?;
                        next_len
                    }
                    Err(e) => return Err(e),
                }
            };
        for col in &mut out.cols {
            if col.capacity() < chosen_cap && col.try_reserve_exact(chosen_cap - col.len()).is_err()
            {
                let _ = out_charge.resize(table_cap_bytes(out));
                return Err(Error::invalid("property path could not allocate output"));
            }
        }
        out_charge.resize(table_cap_bytes(out))?;
    } else if next_len.is_multiple_of(CHECK_STRIDE) {
        ctx.check_output_rows(next_len)?;
    }
    push_pair(emit, s, o, out);
    Ok(())
}

/// Admit output column growth (including per-column reallocation overlap `w * new_cap +
/// old_cap`) and row limits before pushing a row into `out`, then reserve exact capacity
/// on each column so `push_pair` never triggers an unpredicted reallocation.
#[inline]
pub(super) fn push_pair_admitted(
    ctx: &Ctx,
    emit: EmitTarget,
    s: u64,
    o: u64,
    out: &mut Table,
) -> Result<()> {
    if emit.sv.is_some() && emit.sv == emit.ov && s != o {
        return Ok(());
    }
    let next_len = out.len().saturating_add(1);
    let w = out.width();
    let will_grow = out.cols.iter().any(|c| c.len() == c.capacity());
    if will_grow {
        ctx.check_output_rows(next_len)?;
        let old_cap = out.cols.iter().map(Vec::capacity).max().unwrap_or(0);
        let doubled = next_len.max(old_cap.saturating_mul(2)).max(64);
        let peak_ids = |cap: usize| cap.saturating_mul(w).saturating_add(old_cap);
        let doubled_bytes = (peak_ids(doubled) as u64).saturating_mul(8);
        let chosen_cap = if doubled > next_len && doubled_bytes > ctx.memory_room() {
            ctx.check_output_bytes(peak_ids(next_len), 1)?;
            next_len
        } else {
            match ctx.check_output_bytes(peak_ids(doubled), 1) {
                Ok(()) => doubled,
                Err(e) if doubled > next_len && is_memory_budget_error(&e) => {
                    ctx.check_output_bytes(peak_ids(next_len), 1)?;
                    next_len
                }
                Err(e) => return Err(e),
            }
        };
        for col in &mut out.cols {
            if col.capacity() < chosen_cap {
                col.try_reserve_exact(chosen_cap - col.len())
                    .map_err(|_| Error::invalid("property path could not allocate output"))?;
            }
        }
    } else if next_len.is_multiple_of(CHECK_STRIDE) {
        let cap = out.cols.iter().map(Vec::capacity).max().unwrap_or(next_len);
        ctx.check_output_rows(next_len)?;
        ctx.check_output_bytes(cap.max(next_len), w)?;
    }
    push_pair(emit, s, o, out);
    Ok(())
}

/// Roll back `out` to `saved_len` and release any provisional column capacity if a
/// memory-budget refusal occurs while TC scratch is held, allowing clean fallback to
/// low-memory streaming BFS. Callers must drop all SCC scratch allocations *before*
/// dropping `tc_charge` and invoking this helper; when `saved_len > 0`, any moving
/// `shrink_to_fit` is only attempted if the sum of current column capacities plus the
/// prospective replacement column fits the query memory budget.
#[inline]
fn rollback_on_mem_err(ctx: &Ctx, out: &mut Table, saved_len: usize, err: Error) -> Result<bool> {
    if is_memory_budget_error(&err) {
        if saved_len == 0 {
            for col in &mut out.cols {
                *col = Vec::new();
            }
            out.len = 0;
        } else {
            out.truncate(saved_len);
            for i in 0..out.cols.len() {
                if out.cols[i].capacity() > saved_len {
                    let cur_ids: usize = out
                        .cols
                        .iter()
                        .map(Vec::capacity)
                        .fold(0usize, usize::saturating_add);
                    let peak_ids = cur_ids.saturating_add(saved_len);
                    let peak_bytes = (peak_ids as u64).saturating_mul(8);
                    if peak_bytes <= ctx.memory_room()
                        && ctx.check_output_bytes(peak_ids, 1).is_ok()
                    {
                        out.cols[i].shrink_to_fit();
                    }
                }
            }
        }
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
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_eval_var_var_with_stripe_cap(
    ctx: &Ctx,
    spec: &PathSpec,
    graph: &GraphFilter,
    bound_starts: Option<(&[u64], bool)>,
    emit: EmitTarget,
    stripe_target_bytes: u64,
    out: &mut Table,
    observed: Option<(&mut usize, &mut u64)>,
) -> Result<bool> {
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

    // Step 1: Sweep predicate edges into `raw_edges`, admitting capacity (including
    // reallocation overlap) BEFORE pushing each chunk and using the checked snapshot scan.
    let mut raw_edges: Vec<(u64, u64)> = Vec::new();
    let mut scanned = 0usize;
    let mut aborted_budget = false;

    for &(p, rev) in &preds {
        let dir = forward != rev;
        let perm = Perm::Pso;
        let gc = perm.col_of(crate::index::G);
        let mask = (1 << 1) | (1 << 2) | (1 << gc);
        let lo = [p, 0, 0, 0];
        let hi = [p, u64::MAX, u64::MAX, u64::MAX];
        let scan_res = ctx.snap.scan_between_cols_checked(
            perm,
            lo,
            hi,
            mask,
            || ctx.check(),
            |c| {
                match c {
                    Chunk::Block(b, s, e) => {
                        let (ss, os, gs) = (&b.cols[1][s..e], &b.cols[2][s..e], &b.cols[gc][s..e]);
                        // Count accepted edges in this slice first so we admit exact
                        // growth before pushing.
                        let mut accept_count = 0usize;
                        for &g in gs {
                            if graph.accepts(g) {
                                accept_count += 1;
                            }
                            scanned = scanned.saturating_add(1);
                            if scanned.is_multiple_of(CHECK_STRIDE) {
                                ctx.check()?;
                            }
                        }
                        if accept_count > 0 {
                            if !reserve_budgeted(
                                &mut raw_edges,
                                accept_count,
                                budget_cap,
                                &tc_charge,
                                0,
                            )? {
                                aborted_budget = true;
                                return Ok(false);
                            }
                            for i in 0..ss.len() {
                                if graph.accepts(gs[i]) {
                                    let edge = if dir { (ss[i], os[i]) } else { (os[i], ss[i]) };
                                    raw_edges.push(edge);
                                }
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        scanned = scanned.saturating_add(1);
                        if scanned.is_multiple_of(CHECK_STRIDE) {
                            ctx.check()?;
                        }
                        if graph.accepts(k[gc]) {
                            if !reserve_budgeted(&mut raw_edges, 1, budget_cap, &tc_charge, 0)? {
                                aborted_budget = true;
                                return Ok(false);
                            }
                            let edge = if dir { (k[1], k[2]) } else { (k[2], k[1]) };
                            raw_edges.push(edge);
                        }
                    }
                }
                Ok(true)
            },
        );
        scan_res?;
        #[cfg(test)]
        SCANNED.with(|n| n.set(n.get() + scanned));
        if aborted_budget {
            return Ok(false);
        }
    }
    drop(preds);
    ctx.check()?;

    let saved_len = out.len();

    // Empty edge relation: p+ has no solutions; p* only has zero-length (x, x) over graph nodes.
    if raw_edges.is_empty() {
        drop(raw_edges);
        drop(tc_charge);
        if spec.min == 0
            && let Err(e) =
                emit_isolated_zero_length(ctx, spec, graph, bound_starts, emit, &[], out)
        {
            return rollback_on_mem_err(ctx, out, saved_len, e);
        }
        return Ok(true);
    }

    raw_edges.sort_unstable();
    raw_edges.dedup();
    ctx.check()?;

    // Step 2: Collect sorted distinct endpoints `nodes: Vec<u64>` and build CSR.
    let m = raw_edges.len();
    let raw_bytes = vec_bytes(&raw_edges);
    let mut nodes: Vec<u64> = Vec::new();
    for (i, &(u, v)) in raw_edges.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        if !reserve_budgeted(&mut nodes, 2, budget_cap, &tc_charge, raw_bytes)? {
            return Ok(false);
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
    let live_rn = raw_bytes.saturating_add(vec_bytes(&nodes));
    let _ = tc_charge.resize(live_rn);

    let Some(mut offsets) = alloc_filled_budgeted(n + 1, 0u32, budget_cap, &tc_charge, live_rn)?
    else {
        return Ok(false);
    };
    let live_rno = live_rn.saturating_add(vec_bytes(&offsets));
    let Some(mut targets) = alloc_cap_budgeted::<u32>(m, budget_cap, &tc_charge, live_rno)? else {
        return Ok(false);
    };
    let live_rnot = live_rno.saturating_add(vec_bytes(&targets));
    let Some(mut has_self_loop) =
        alloc_filled_budgeted(n, false, budget_cap, &tc_charge, live_rnot)?
    else {
        return Ok(false);
    };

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
    let csr_bytes = vec_bytes(&nodes)
        .saturating_add(vec_bytes(&offsets))
        .saturating_add(vec_bytes(&targets))
        .saturating_add(vec_bytes(&has_self_loop));
    let _ = tc_charge.resize(csr_bytes);

    // Step 3: Iterative Tarjan's SCC algorithm (O(V + E), zero recursion).
    let Some((scc_of, scc_sizes)) = tarjan_scc(
        ctx, n, &offsets, &targets, budget_cap, &tc_charge, csr_bytes,
    )?
    else {
        return Ok(false);
    };
    let k = scc_sizes.len();
    let base_after_tarjan = csr_bytes
        .saturating_add(vec_bytes(&scc_of))
        .saturating_add(vec_bytes(&scc_sizes));
    let _ = tc_charge.resize(base_after_tarjan);

    // Step 4: Fast path for same-variable `?x p+ ?x` and `?x p* ?x` — O(V + E), no DP needed!
    if emit.sv.is_some() && emit.sv == emit.ov {
        if spec.min == 1 {
            let emit_res: Result<()> = (|| {
                match bound_starts {
                    None => {
                        for u in 0..n {
                            if u.is_multiple_of(CHECK_STRIDE) {
                                ctx.check()?;
                            }
                            if scc_sizes[scc_of[u] as usize] >= 2 || has_self_loop[u] {
                                push_pair_admitted(ctx, emit, nodes[u], nodes[u], out)?;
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
                                push_pair_admitted(ctx, emit, x, x, out)?;
                            }
                        }
                    }
                }
                ctx.check_output(out.len(), out.width())
            })();
            // Free all SCC and CSR allocations before releasing `tc_charge` and rolling back.
            drop(nodes);
            drop(offsets);
            drop(targets);
            drop(has_self_loop);
            drop(scc_of);
            drop(scc_sizes);
            drop(tc_charge);
            return match emit_res {
                Ok(()) => Ok(true),
                Err(e) => rollback_on_mem_err(ctx, out, saved_len, e),
            };
        }
        // spec.min == 0 with sv == ov: every node in the active graph reaches itself.
        // Drop the graph/SCC buffers but keep `tc_charge` sized to `nodes` while `nodes`
        // is still read during zero-length emission.
        drop(offsets);
        drop(targets);
        drop(has_self_loop);
        drop(scc_of);
        drop(scc_sizes);
        let _ = tc_charge.resize(vec_bytes(&nodes));
        let emit_res: Result<()> = (|| {
            match bound_starts {
                None => {
                    for (i, &x) in nodes.iter().enumerate() {
                        if i.is_multiple_of(CHECK_STRIDE) {
                            ctx.check()?;
                        }
                        push_pair_admitted(ctx, emit, x, x, out)?;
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
                            push_pair_admitted(ctx, emit, x, x, out)?;
                        }
                    }
                    ctx.check_output(out.len(), out.width())?;
                }
            }
            Ok(())
        })();
        drop(nodes);
        drop(tc_charge);
        return match emit_res {
            Ok(()) => Ok(true),
            Err(e) => rollback_on_mem_err(ctx, out, saved_len, e),
        };
    }

    // Step 5: Build `scc_members` CSR and condensed DAG CSR (all DAG edges satisfy child < c),
    // admitting every transient and retained vector by physical capacity.
    let Some((scc_mem_offsets, scc_mem_nodes)) = build_scc_members(
        ctx,
        k,
        &scc_of,
        &scc_sizes,
        budget_cap,
        &tc_charge,
        base_after_tarjan,
    )?
    else {
        return Ok(false);
    };
    let live_with_mem = base_after_tarjan
        .saturating_add(vec_bytes(&scc_mem_offsets))
        .saturating_add(vec_bytes(&scc_mem_nodes));
    let _ = tc_charge.resize(live_with_mem);

    let Some((dag_offsets, dag_targets)) = build_condensed_dag(
        ctx,
        DagBuildInput {
            k,
            offsets: &offsets,
            targets: &targets,
            scc_of: &scc_of,
            scc_mem_offsets: &scc_mem_offsets,
            scc_mem_nodes: &scc_mem_nodes,
        },
        budget_cap,
        &tc_charge,
        live_with_mem,
    )?
    else {
        return Ok(false);
    };

    // Original node-level CSR is no longer needed.
    drop(offsets);
    drop(targets);

    let live_before_active = vec_bytes(&nodes)
        .saturating_add(vec_bytes(&has_self_loop))
        .saturating_add(vec_bytes(&scc_of))
        .saturating_add(vec_bytes(&scc_sizes))
        .saturating_add(vec_bytes(&scc_mem_offsets))
        .saturating_add(vec_bytes(&scc_mem_nodes))
        .saturating_add(vec_bytes(&dag_offsets))
        .saturating_add(vec_bytes(&dag_targets));
    let _ = tc_charge.resize(live_before_active);

    // Optional per-SCC active start-node CSR when `bound_starts` is provided, admitted
    // before allocation including all transient construction buffers.
    let active_sources: Option<(Vec<u32>, Vec<u32>)> = match bound_starts {
        None => None,
        Some((starts, _)) => {
            let Some(built) = build_active_sources(
                ctx,
                k,
                starts,
                &nodes,
                &scc_of,
                budget_cap,
                &tc_charge,
                live_before_active,
            )?
            else {
                return Ok(false);
            };
            Some(built)
        }
    };

    // Reconcile exact physical capacities of EVERY retained structure before bitset sizing.
    let base_dp_bytes = live_before_active.saturating_add(
        active_sources
            .as_ref()
            .map_or(0, |(ao, an)| vec_bytes(ao).saturating_add(vec_bytes(an))),
    );
    if base_dp_bytes > budget_cap {
        return Ok(false);
    }
    match tc_charge.resize(base_dp_bytes) {
        Ok(()) => {}
        Err(e) if is_memory_budget_error(&e) => return Ok(false),
        Err(e) => return Err(e),
    }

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

    let Some(bitset_len) = k.checked_mul(words_per_row) else {
        return Ok(false);
    };
    let Some(mut bitset) =
        alloc_filled_budgeted(bitset_len, 0u64, budget_cap, &tc_charge, base_dp_bytes)?
    else {
        return Ok(false);
    };
    if let Some((words_slot, peak_slot)) = observed {
        *words_slot = words_per_row;
        // Before any output is emitted, `ctx.mem_peak()` reflects pure scratch peak.
        *peak_slot = ctx.mem_peak();
    }

    let dp_res: Result<()> = (|| {
        let mut stripe_lo = 0usize;
        while stripe_lo < k {
            let stripe_hi = (stripe_lo + stripe_width).min(k);
            let rows_in_stripe = k - stripe_lo;
            let stripe_words = (stripe_hi - stripe_lo).div_ceil(64);
            for chunk in bitset[..rows_in_stripe * stripe_words].chunks_mut(CHECK_STRIDE) {
                chunk.fill(0);
                ctx.check()?;
            }

            // Reverse-topological DP pass: every DAG edge satisfies `child < c`, so no SCC
            // below `stripe_lo` can reach any target in `[stripe_lo..stripe_hi)`.
            // Poll cancellation by work units (words OR-ed + edges visited) so a high-degree
            // hub row observes cancellation promptly.
            let mut dp_work = 0usize;
            for c in stripe_lo..k {
                dp_work += 1;
                if dp_work >= CHECK_STRIDE {
                    dp_work = 0;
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
                        dp_work += 1;
                        if dp_work >= CHECK_STRIDE {
                            dp_work = 0;
                            ctx.check()?;
                        }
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
                    dp_work = dp_work.saturating_add(stripe_words.max(1));
                    if dp_work >= CHECK_STRIDE {
                        dp_work = 0;
                        ctx.check()?;
                    }
                }
            }

            // Emission pass for all pairs `(u, v)` whose target `v` lives in `[stripe_lo..stripe_hi)`.
            // Count every SCC visited, every bitset word inspected (including zero words), and
            // every emitted pair toward `CHECK_STRIDE` so sparse stripes poll promptly.
            let mut emit_work = 0usize;
            for c in stripe_lo..k {
                emit_work += 1;
                if emit_work >= CHECK_STRIDE {
                    emit_work = 0;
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
                                let (a, b) = if forward { (xu, yv) } else { (yv, xu) };
                                push_pair_admitted(ctx, emit, a, b, out)?;
                                emit_work += 1;
                                if emit_work >= CHECK_STRIDE {
                                    emit_work = 0;
                                    ctx.check()?;
                                }
                            }
                        }
                    } else {
                        for &u in sources {
                            if spec.min == 0 || has_self_loop[u as usize] {
                                let xu = nodes[u as usize];
                                push_pair_admitted(ctx, emit, xu, xu, out)?;
                                emit_work += 1;
                                if emit_work >= CHECK_STRIDE {
                                    emit_work = 0;
                                    ctx.check()?;
                                }
                            }
                        }
                    }
                }

                // 2. Inter-SCC pairs from `c` to every reachable target SCC in this stripe.
                let row_off = (c - stripe_lo) * stripe_words;
                let row_bits = &bitset[row_off..row_off + stripe_words];
                for (w_idx, &word) in row_bits.iter().enumerate() {
                    emit_work += 1;
                    if emit_work >= CHECK_STRIDE {
                        emit_work = 0;
                        ctx.check()?;
                    }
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
                                let (a, b) = if forward { (xu, yv) } else { (yv, xu) };
                                push_pair_admitted(ctx, emit, a, b, out)?;
                                emit_work += 1;
                                if emit_work >= CHECK_STRIDE {
                                    emit_work = 0;
                                    ctx.check()?;
                                }
                            }
                        }
                    }
                }
            }
            ctx.check_output(out.len(), out.width())?;
            stripe_lo = stripe_hi;
        }
        Ok(())
    })();

    // Free all non-endpoint DP/SCC working memory before releasing `tc_charge` or running
    // zero-length emission.
    drop(bitset);
    drop(dag_offsets);
    drop(dag_targets);
    drop(scc_mem_offsets);
    drop(scc_mem_nodes);
    drop(active_sources);
    drop(scc_of);
    drop(scc_sizes);
    drop(has_self_loop);
    if let Err(e) = dp_res {
        drop(nodes);
        drop(tc_charge);
        return rollback_on_mem_err(ctx, out, saved_len, e);
    }
    let _ = tc_charge.resize(vec_bytes(&nodes));

    let zero_res = if spec.min == 0 {
        emit_isolated_zero_length(ctx, spec, graph, bound_starts, emit, &nodes, out)
    } else {
        Ok(())
    };
    drop(nodes);
    drop(tc_charge);
    match zero_res {
        Ok(()) => Ok(true),
        Err(e) => rollback_on_mem_err(ctx, out, saved_len, e),
    }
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
            // Keep the retained output table's physical capacity charged across chunks so
            // subsequent `StartNodes` refills and merges account for already-emitted columns.
            let out_charge = ctx.charge(table_cap_bytes(out))?;
            let sides_charge = ctx.charge(0)?;
            let mut starts = StartNodes::new(spec);
            while let Some((chunk, _chunk_charge)) =
                starts.next_admitted(ctx, graph, &sides_charge)?
            {
                for (i, x) in chunk.into_iter().enumerate() {
                    if i.is_multiple_of(CHECK_STRIDE) {
                        ctx.check()?;
                    }
                    if p_nodes.binary_search(&x).is_err() {
                        push_pair_charged(ctx, emit, x, x, out, &out_charge)?;
                    }
                }
                ctx.check_output_rows(out.len())?;
            }
        }
        Some((starts, _)) => {
            for (i, &x) in starts.iter().enumerate() {
                if i.is_multiple_of(CHECK_STRIDE) {
                    ctx.check()?;
                }
                if p_nodes.binary_search(&x).is_err() && is_node_in_graph(ctx, graph, x)? {
                    push_pair_admitted(ctx, emit, x, x, out)?;
                }
            }
            ctx.check_output(out.len(), out.width())?;
        }
    }
    Ok(())
}

/// Iterative Tarjan's SCC algorithm over CSR `(offsets, targets)` with `n` vertices.
///
/// Admits all scratch and output buffers against `budget_cap` and `charge` by physical
/// capacity. Returns `Ok(Some((scc_of, scc_sizes)))` with SCC IDs `0..k` in reverse
/// topological order (every inter-SCC edge `u -> v` satisfies `scc_of[v] < scc_of[u]`),
/// or `Ok(None)` if scratch exceeds `budget_cap`.
fn tarjan_scc(
    ctx: &Ctx,
    n: usize,
    offsets: &[u32],
    targets: &[u32],
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<(Vec<u32>, Vec<u32>)>> {
    const UNVISITED: u32 = u32::MAX;
    let Some(mut disc) = alloc_filled_budgeted(n, UNVISITED, budget_cap, charge, other_bytes)?
    else {
        return Ok(None);
    };
    let live = other_bytes.saturating_add(vec_bytes(&disc));
    let Some(mut low) = alloc_filled_budgeted(n, 0u32, budget_cap, charge, live)? else {
        return Ok(None);
    };
    let live = live.saturating_add(vec_bytes(&low));
    let Some(mut on_stack) = alloc_filled_budgeted(n, false, budget_cap, charge, live)? else {
        return Ok(None);
    };
    let live = live.saturating_add(vec_bytes(&on_stack));
    let Some(mut scc_of) = alloc_filled_budgeted(n, 0u32, budget_cap, charge, live)? else {
        return Ok(None);
    };
    let fixed_bytes = live.saturating_add(vec_bytes(&scc_of));

    let mut tarjan_stack: Vec<u32> = Vec::new();
    let mut call_stack: Vec<(u32, u32)> = Vec::new();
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
        let dyn_other = fixed_bytes
            .saturating_add(vec_bytes(&call_stack))
            .saturating_add(vec_bytes(&scc_sizes));
        if !reserve_budgeted(&mut tarjan_stack, 1, budget_cap, charge, dyn_other)? {
            return Ok(None);
        }
        tarjan_stack.push(root);
        on_stack[root as usize] = true;
        let dyn_other = fixed_bytes
            .saturating_add(vec_bytes(&tarjan_stack))
            .saturating_add(vec_bytes(&scc_sizes));
        if !reserve_budgeted(&mut call_stack, 1, budget_cap, charge, dyn_other)? {
            return Ok(None);
        }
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
                    let dyn_other = fixed_bytes
                        .saturating_add(vec_bytes(&call_stack))
                        .saturating_add(vec_bytes(&scc_sizes));
                    if !reserve_budgeted(&mut tarjan_stack, 1, budget_cap, charge, dyn_other)? {
                        return Ok(None);
                    }
                    tarjan_stack.push(v);
                    on_stack[v as usize] = true;
                    let dyn_other = fixed_bytes
                        .saturating_add(vec_bytes(&tarjan_stack))
                        .saturating_add(vec_bytes(&scc_sizes));
                    if !reserve_budgeted(&mut call_stack, 1, budget_cap, charge, dyn_other)? {
                        return Ok(None);
                    }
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
                        steps += 1;
                        if steps.is_multiple_of(CHECK_STRIDE) {
                            ctx.check()?;
                        }
                        on_stack[w as usize] = false;
                        scc_of[w as usize] = sid;
                        size += 1;
                        if w == u {
                            break;
                        }
                    }
                    let dyn_other = fixed_bytes
                        .saturating_add(vec_bytes(&tarjan_stack))
                        .saturating_add(vec_bytes(&call_stack));
                    if !reserve_budgeted(&mut scc_sizes, 1, budget_cap, charge, dyn_other)? {
                        return Ok(None);
                    }
                    scc_sizes.push(size);
                }
            }
        }
    }
    ctx.check()?;
    Ok(Some((scc_of, scc_sizes)))
}

fn build_scc_members(
    ctx: &Ctx,
    k: usize,
    scc_of: &[u32],
    scc_sizes: &[u32],
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<(Vec<u32>, Vec<u32>)>> {
    let Some(mut offsets) = alloc_cap_budgeted::<u32>(k + 1, budget_cap, charge, other_bytes)?
    else {
        return Ok(None);
    };
    let mut sum = 0u32;
    offsets.push(0);
    for (i, &sz) in scc_sizes.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        sum += sz;
        offsets.push(sum);
    }
    let live = other_bytes.saturating_add(vec_bytes(&offsets));
    let Some(mut cursors) = alloc_cap_budgeted::<u32>(k, budget_cap, charge, live)? else {
        return Ok(None);
    };
    cursors.extend_from_slice(&offsets[..k]);
    let live = live.saturating_add(vec_bytes(&cursors));
    let Some(mut nodes) = alloc_filled_budgeted(scc_of.len(), 0u32, budget_cap, charge, live)?
    else {
        return Ok(None);
    };
    for (u, &c) in scc_of.iter().enumerate() {
        if u.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        let pos = &mut cursors[c as usize];
        nodes[*pos as usize] = u as u32;
        *pos += 1;
    }
    Ok(Some((offsets, nodes)))
}

struct DagBuildInput<'a> {
    k: usize,
    offsets: &'a [u32],
    targets: &'a [u32],
    scc_of: &'a [u32],
    scc_mem_offsets: &'a [u32],
    scc_mem_nodes: &'a [u32],
}

fn build_condensed_dag(
    ctx: &Ctx,
    input: DagBuildInput<'_>,
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<(Vec<u32>, Vec<u32>)>> {
    let DagBuildInput {
        k,
        offsets,
        targets,
        scc_of,
        scc_mem_offsets,
        scc_mem_nodes,
    } = input;
    let Some(mut dag_offsets) = alloc_cap_budgeted::<u32>(k + 1, budget_cap, charge, other_bytes)?
    else {
        return Ok(None);
    };
    let live = other_bytes.saturating_add(vec_bytes(&dag_offsets));
    let Some(mut seen_stamp) = alloc_filled_budgeted(k, 0u32, budget_cap, charge, live)? else {
        return Ok(None);
    };
    let fixed_bytes = live.saturating_add(vec_bytes(&seen_stamp));
    let mut dag_targets: Vec<u32> = Vec::new();
    dag_offsets.push(0);

    let mut work = 0usize;
    for c in 0..k {
        work += 1;
        if work >= CHECK_STRIDE {
            work = 0;
            ctx.check()?;
        }
        let stamp = (c as u32) + 1;
        seen_stamp[c] = stamp;
        let members = &scc_mem_nodes[scc_mem_offsets[c] as usize..scc_mem_offsets[c + 1] as usize];
        for &u in members {
            let e_lo = offsets[u as usize] as usize;
            let e_hi = offsets[u as usize + 1] as usize;
            for &v in &targets[e_lo..e_hi] {
                work += 1;
                if work >= CHECK_STRIDE {
                    work = 0;
                    ctx.check()?;
                }
                let cv = scc_of[v as usize] as usize;
                if seen_stamp[cv] != stamp {
                    seen_stamp[cv] = stamp;
                    if !reserve_budgeted(&mut dag_targets, 1, budget_cap, charge, fixed_bytes)? {
                        return Ok(None);
                    }
                    dag_targets.push(cv as u32);
                }
            }
        }
        dag_offsets.push(dag_targets.len() as u32);
    }
    ctx.check()?;
    Ok(Some((dag_offsets, dag_targets)))
}

#[allow(clippy::too_many_arguments)]
fn build_active_sources(
    ctx: &Ctx,
    k: usize,
    starts: &[u64],
    nodes: &[u64],
    scc_of: &[u32],
    budget_cap: u64,
    charge: &Charge<'_>,
    other_bytes: u64,
) -> Result<Option<(Vec<u32>, Vec<u32>)>> {
    let Some(mut counts) = alloc_filled_budgeted(k, 0u32, budget_cap, charge, other_bytes)? else {
        return Ok(None);
    };
    let live_counts = other_bytes.saturating_add(vec_bytes(&counts));
    let mut matched: Vec<u32> = Vec::new();
    for (i, &x) in starts.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        if let Ok(u) = nodes.binary_search(&x) {
            if !reserve_budgeted(&mut matched, 1, budget_cap, charge, live_counts)? {
                return Ok(None);
            }
            counts[scc_of[u] as usize] += 1;
            matched.push(u as u32);
        }
    }
    let live = live_counts.saturating_add(vec_bytes(&matched));
    let Some(mut offsets) = alloc_cap_budgeted::<u32>(k + 1, budget_cap, charge, live)? else {
        return Ok(None);
    };
    let mut sum = 0u32;
    offsets.push(0);
    for (i, &c) in counts.iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        sum += c;
        offsets.push(sum);
    }
    drop(counts);
    let live = other_bytes
        .saturating_add(vec_bytes(&matched))
        .saturating_add(vec_bytes(&offsets));
    let Some(mut cursors) = alloc_cap_budgeted::<u32>(k, budget_cap, charge, live)? else {
        return Ok(None);
    };
    cursors.extend_from_slice(&offsets[..k]);
    let live = live.saturating_add(vec_bytes(&cursors));
    let Some(mut active) = alloc_filled_budgeted(matched.len(), 0u32, budget_cap, charge, live)?
    else {
        return Ok(None);
    };
    for (i, u) in matched.into_iter().enumerate() {
        if i.is_multiple_of(CHECK_STRIDE) {
            ctx.check()?;
        }
        let c = scc_of[u as usize] as usize;
        let pos = &mut cursors[c];
        active[*pos as usize] = u;
        *pos += 1;
    }
    Ok(Some((offsets, active)))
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

        let got_same_star = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x WHERE { ?x ex:p* ?x }",
        );
        let mut exp_same_star: Vec<Vec<String>> =
            all_nodes.into_iter().map(|n| vec![ex(n)]).collect();
        exp_same_star.sort();
        assert_eq!(got_same_star, exp_same_star);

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
        assert_eq!(g_plus.len(), 8);

        let g_star = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?g ?x ?y WHERE { GRAPH ?g { ?x ex:p* ?y } }",
        );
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
        for &(from, to) in &[(10, 5), (45, 40), (120, 115)] {
            let a = format!("n{from}");
            let b = format!("n{to}");
            ttl.push_str(&format!("ex:{a} ex:p ex:{b} .\n"));
            edges.push((a, b));
        }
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
        let opts = QueryOptions {
            max_memory_bytes: Some(24 * 1024),
            no_cache: true,
            ..QueryOptions::default()
        };
        let got_fallback = run_select_opts(
            &small_store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
            opts,
        )
        .unwrap();
        assert_eq!(got_fallback, expected_small);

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

        let two_step = run_select(
            &small_store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x (ex:p/ex:p)+ ?y }",
        );
        assert_eq!(two_step.len(), 12);
    }

    #[test]
    fn property_path_multi_stripe_bitset_dp_matches_reference() {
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
        let mut expected_pairs: Vec<(String, String)> =
            expected_plus.iter().map(|(a, b)| (ex(a), ex(b))).collect();
        expected_pairs.sort();

        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").expect("predicate id").0;
        let spec = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(1),
            min: 1,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        // Force `target_words = 1` (64 SCCs/stripe -> 4 stripes for ~216 SCCs) and verify
        // EVERY emitted pair and multiplicity from the forced multi-stripe call directly.
        let ctx = Ctx::new(snap.clone());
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
            None,
        )
        .unwrap();
        assert!(
            handled,
            "expected multi-stripe SCC+Bitset DP to handle graph"
        );
        let mut forced_pairs: Vec<(String, String)> = (0..out.len())
            .map(|i| {
                let s = snap.term(out.cols[0][i]).expect("subject term").to_string();
                let o = snap.term(out.cols[1][i]).expect("object term").to_string();
                (s, o)
            })
            .collect();
        forced_pairs.sort();
        assert_eq!(
            forced_pairs, expected_pairs,
            "forced 1-word/row multi-stripe pairs (with multiplicity) must match reference"
        );

        // Also keep full public-query integration coverage.
        let got = run_select(
            &store,
            "PREFIX ex: <http://ex.org/> SELECT ?x ?y WHERE { ?x ex:p+ ?y }",
        );
        let exp_rows: Vec<Vec<String>> = expected_pairs
            .into_iter()
            .map(|(a, b)| vec![a, b])
            .collect();
        assert_eq!(got, exp_rows);
    }

    #[test]
    fn fixed_endpoint_bfs_charges_frontier_before_early_match() {
        // Regression test for P1: ASK { ex:s ex:p+ ex:zzz_target } where ex:s has a wide
        // forward fan-out (2,000 neighbors), ex:zzz_target is ordered LAST in PSO, and
        // ex:zzz_target has >2,000 incoming edges so the first expansion chooses the
        // forward side. With room for the neighbor buffer (~16 KiB) but too little for
        // the buffer plus the next frontier + visited set (~64 KiB), BFS must reject with
        // BudgetExceeded instead of returning true on the last neighbor.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..2_000usize {
            ttl.push_str(&format!("ex:s ex:p ex:a_{i:04} .\n"));
        }
        // Make ex:zzz_target have 2,500 incoming edges so forward side is smaller and
        // chosen first, and ex:zzz_target sorts after all ex:a_XXXX in PSO!
        for i in 0..2_500usize {
            ttl.push_str(&format!("ex:in_{i:04} ex:p ex:zzz_target .\n"));
        }
        ttl.push_str("ex:s ex:p ex:zzz_target .\n");
        let store = load_trig(&ttl);

        // Verify the query returns true with an adequate budget.
        assert!(run_ask(
            &store,
            "PREFIX ex: <http://ex.org/> ASK { ex:s ex:p+ ex:zzz_target }"
        ));

        // With 32 KiB memory budget: enough for the neighbor buffer (2,001 * 8 = ~16 KiB
        // rounded to 32 KiB) or initial expansion, NOT enough for buffer + visited set +
        // frontier of 2,000 nodes. Must return BudgetExceeded!
        let tight = QueryOptions {
            max_memory_bytes: Some(36 * 1024),
            no_cache: true,
            ..QueryOptions::default()
        };
        let err = query(
            store.snapshot(),
            "PREFIX ex: <http://ex.org/> ASK { ex:s ex:p+ ex:zzz_target }",
            &tight,
        )
        .err()
        .expect("expected BudgetExceeded error");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded before growing uncharged BFS frontier, got {err:?}"
        );
    }

    #[test]
    fn scc_closure_bound_starts_respects_physical_capacity_budget() {
        // Regression test for P2: 2,048 disjoint :p edges with 4,096 distinct endpoints
        // and all 4,096 endpoints bound as starts. Under a tight scratch cap (~208 KiB),
        // exact physical-capacity accounting for active-source CSR + SCC/DAG structures +
        // bitset must never exceed the budget (either falling back cleanly to streaming
        // BFS or fitting strictly within `ctx.mem_limit`).
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..2_048usize {
            ttl.push_str(&format!("ex:u{i} ex:p ex:v{i} .\n"));
        }
        let store = load_trig(&ttl);
        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").expect("predicate id").0;
        let mut starts: Vec<u64> = Vec::with_capacity(4_096);
        for i in 0..2_048usize {
            starts.push(snap.lookup_iri(&format!("http://ex.org/u{i}")).unwrap().0);
            starts.push(snap.lookup_iri(&format!("http://ex.org/v{i}")).unwrap().0);
        }
        starts.sort_unstable();
        starts.dedup();
        let spec = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(1),
            min: 1,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        // Set mem_limit = 2 * 208,896 = 417,792 bytes -> budget_cap = 208,896 bytes.
        // Under the corrected physical-capacity accounting, active-source CSR + SCC/DAG
        // buffers leave room for at most 1 bitset word per SCC row (the round-1 undercount
        // erroneously admitted 2 words/row and pushed scratch past 208,896 bytes).
        let mut ctx = Ctx::new(snap);
        ctx.mem_limit = 417_792;
        let mut out = Table::new(vec![0, 1]);
        let mut chosen_words_per_row = 0usize;
        let mut scratch_peak_before_output = 0u64;
        let handled = try_eval_var_var_with_stripe_cap(
            &ctx,
            &spec,
            &GraphFilter::Default,
            Some((&starts, true)),
            EmitTarget {
                sv: Some(0),
                ov: Some(1),
                gid: None,
            },
            TARGET_STRIPE_BYTES,
            &mut out,
            Some((&mut chosen_words_per_row, &mut scratch_peak_before_output)),
        )
        .unwrap();
        let scratch_cap = ctx.mem_limit / 2;
        assert!(
            ctx.mem_peak() <= ctx.mem_limit,
            "total peak {} exceeded mem_limit {}",
            ctx.mem_peak(),
            ctx.mem_limit
        );
        assert!(
            handled,
            "expected tight-cap fixture to complete with a 1-word stripe instead of falling back"
        );
        assert!(
            scratch_peak_before_output <= scratch_cap,
            "scratch peak {scratch_peak_before_output} exceeded scratch budget_cap {scratch_cap}"
        );
        assert_eq!(
            chosen_words_per_row, 1,
            "expected 1-word stripe under 208,896-byte scratch cap, got {chosen_words_per_row}"
        );
        assert_eq!(out.len(), 2_048);
    }

    #[test]
    fn scc_emission_rollback_frees_provisional_capacity_and_admits_shrink_overlap() {
        // Fixture 1 (saved_len == 0): force memory refusal mid-emission on a dense clique so
        // SCC falls back cleanly to Ok(false) with zero provisional output capacity retained.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..120usize {
            let next = (i + 1) % 120;
            ttl.push_str(&format!("ex:c{i} ex:p ex:c{next} .\n"));
        }
        let store = load_trig(&ttl);
        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").expect("predicate id").0;
        let spec = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(1),
            min: 1,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        // 120-cycle has 120 edges (tiny scratch) and 14,400 output pairs (~230 KiB).
        // A 64 KiB mem_limit fits scratch (cap = 32 KiB) but refuses mid-emission growth.
        let mut ctx = Ctx::new(snap.clone());
        ctx.mem_limit = 64 * 1024;
        let mut out = Table::new(vec![0, 1]);
        let handled = try_eval_var_var(
            &ctx,
            &spec,
            &GraphFilter::Default,
            None,
            None,
            (Some(0), Some(1)),
            &mut out,
        )
        .unwrap();
        assert!(
            !handled,
            "expected mid-emission memory refusal to fall back"
        );
        assert_eq!(out.len(), 0);
        assert!(out.cols.iter().all(|c| c.capacity() == 0));

        // Fixture 2 (saved_len > 0): 3-column output with 6,000 saved rows and 8,192 capacity
        // per column (196,608 B live; moving shrink of one column peaks at 244,608 B).
        // Under a 230,000 B limit, rollback must preserve the 6,000 rows and skip shrinking
        // because existing capacities + replacement column exceed the budget.
        let mut ctx_tight = Ctx::new(snap);
        ctx_tight.mem_limit = 230_000;
        let mut multi = Table::new(vec![0, 1, 2]);
        for col in &mut multi.cols {
            col.reserve_exact(8_192);
            col.resize(6_500, Id(1));
        }
        multi.len = 6_500;
        let mem_err = Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Memory,
            limit: 230_000,
            requested: 250_000,
        });
        let handled = rollback_on_mem_err(&ctx_tight, &mut multi, 6_000, mem_err).unwrap();
        assert!(!handled);
        assert_eq!(multi.len(), 6_000);
        assert!(
            multi.cols.iter().all(|c| c.capacity() == 8_192),
            "expected over-budget moving shrink to be skipped, got caps {:?}",
            multi.cols.iter().map(Vec::capacity).collect::<Vec<_>>()
        );
        assert!(ctx_tight.mem_peak() <= ctx_tight.mem_limit);

        // With 250,000 B available (>= 244,608 B moving-shrink peak), rollback admits and
        // completes the shrink for all three columns.
        let mut ctx_ok = Ctx::new(store.snapshot());
        ctx_ok.mem_limit = 250_000;
        let mem_err_ok = Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Memory,
            limit: 250_000,
            requested: 260_000,
        });
        let handled_ok = rollback_on_mem_err(&ctx_ok, &mut multi, 6_000, mem_err_ok).unwrap();
        assert!(!handled_ok);
        assert_eq!(multi.len(), 6_000);
        assert!(multi.cols.iter().all(|c| c.capacity() == 6_000));
        assert!(ctx_ok.mem_peak() <= ctx_ok.mem_limit);
    }

    #[test]
    fn scc_zero_length_memory_refusal_falls_back_while_cancellation_propagates() {
        // Regression test for P2: memory refusals during same-variable `p*` and isolated
        // `p*` zero-length emission must roll back to `saved_len` and return `Ok(false)`
        // so the eager caller can fall back to streaming BFS, while cancellation still
        // propagates as `Err(Error::Cancelled)`.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        ttl.push_str("ex:a ex:p ex:b .\n");
        for i in 0..4_200usize {
            ttl.push_str(&format!("ex:iso{i} ex:q ex:o .\n"));
        }
        let store = load_trig(&ttl);
        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").expect("predicate id").0;
        let spec_same = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(0),
            min: 0,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };

        // 65,536 B fits 4,096 rows of 1 column + 16 B endpoint buffer, but row 4,097
        // requests 65,560 B including overlap + endpoints. Must fall back to `Ok(false)`.
        let mut ctx_same = Ctx::new(snap.clone());
        ctx_same.mem_limit = 65_536;
        let mut out_same = Table::new(vec![0]);
        let handled = try_eval_var_var(
            &ctx_same,
            &spec_same,
            &GraphFilter::Default,
            None,
            None,
            (Some(0), Some(0)),
            &mut out_same,
        )
        .unwrap();
        assert!(
            !handled,
            "expected same-variable p* memory refusal to fall back to Ok(false)"
        );
        assert_eq!(out_same.len(), 0);
        assert!(out_same.cols.iter().all(|c| c.capacity() == 0));

        // Two-variable `p*` hitting memory refusal during `emit_isolated_zero_length`
        // must also roll back and return `Ok(false)`.
        let spec_two = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(1),
            ..spec_same.clone()
        };
        let mut ctx_two = Ctx::new(snap.clone());
        ctx_two.mem_limit = 65_536;
        let mut out_two = Table::new(vec![0, 1]);
        let handled_two = try_eval_var_var(
            &ctx_two,
            &spec_two,
            &GraphFilter::Default,
            None,
            None,
            (Some(0), Some(1)),
            &mut out_two,
        )
        .unwrap();
        assert!(
            !handled_two,
            "expected isolated p* memory refusal to fall back to Ok(false)"
        );
        assert_eq!(out_two.len(), 0);
        assert!(out_two.cols.iter().all(|c| c.capacity() == 0));

        // Exercise the shared emission/rollback error classifier directly with
        // `Error::Cancelled` and a non-memory error so propagation is verified inside the
        // rollback handler itself (not masked by an early scan check).
        let ctx_cls = Ctx::new(snap);
        let mut out_cls = Table::new(vec![0]);
        let cancel_err =
            rollback_on_mem_err(&ctx_cls, &mut out_cls, 0, Error::Cancelled).unwrap_err();
        assert!(
            matches!(cancel_err, Error::Cancelled),
            "expected rollback_on_mem_err to propagate Error::Cancelled, got {cancel_err:?}"
        );
        let invalid_err =
            rollback_on_mem_err(&ctx_cls, &mut out_cls, 0, Error::invalid("non-memory"))
                .unwrap_err();
        assert!(
            matches!(invalid_err, Error::Invalid(_)),
            "expected rollback_on_mem_err to propagate non-memory errors, got {invalid_err:?}"
        );
    }

    #[test]
    fn eager_bfs_fallback_admits_output_growth_under_tight_budget() {
        // Regression test for P2 + P3:
        // 1. `StartNodes::next_admitted` dynamically bounds and charges its side + merge
        //    buffers under a tight 60,000 B budget instead of allocating 73–106 KiB upfront.
        // 2. When same-variable `p*` rolls back and falls back from SCC to eager BFS at
        //    60,000 B, the fallback actually runs and refuses row 4,097 (`BudgetExceeded`).
        // 3. When SCC declines upfront (`est_edges * 32 > budget_cap` on 1,300 `ex:p` edges
        //    at 80,000 B), eager BFS runs, completes all 4,201 rows via exact-size retry
        //    (`capacity() == 4_201 < 8_192`), and keeps `mem_peak_bytes <= 80_000`.
        use crate::sparql::exec::VAR_VAR_BFS_FALLBACKS;

        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        ttl.push_str("ex:a ex:p ex:b .\n");
        for i in 0..4_200usize {
            ttl.push_str(&format!("ex:iso{i} ex:q ex:o .\n"));
        }
        let store = load_trig(&ttl);

        // 1. Directly verify `StartNodes::next_admitted` stays well within 60,000 B on
        //    4,203 distinct active-graph nodes and yields every node in ascending order.
        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").unwrap().0;
        let spec_star = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(0),
            min: 0,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        let mut ctx_starts = Ctx::new(snap);
        ctx_starts.mem_limit = 60_000;
        let sides_charge = ctx_starts.charge(0).unwrap();
        let mut starts = StartNodes::new(&spec_star);
        let mut seen = 0usize;
        let mut prev = None;
        while let Some((chunk, _chunk_charge)) = starts
            .next_admitted(&ctx_starts, &GraphFilter::Default, &sides_charge)
            .unwrap()
        {
            for &x in &chunk {
                if let Some(p) = prev {
                    assert!(x > p, "StartNodes chunk not strictly ascending");
                }
                prev = Some(x);
                seen += 1;
            }
        }
        assert_eq!(seen, 4_203);
        assert!(
            ctx_starts.mem_peak() <= 16_000,
            "StartNodes peak {} exceeded tight chunk cap under 60,000 B limit",
            ctx_starts.mem_peak()
        );

        // 2. At 60,000 B, SCC rolls back and eager BFS fallback runs and refuses row 4,097.
        let before = VAR_VAR_BFS_FALLBACKS.with(|n| n.get());
        let tight = QueryOptions {
            max_memory_bytes: Some(60_000),
            no_cache: true,
            ..QueryOptions::default()
        };
        let err = query(
            store.snapshot(),
            "PREFIX ex: <http://ex.org/> SELECT ?x WHERE { ?x ex:p* ?x }",
            &tight,
        )
        .err()
        .expect("expected BudgetExceeded when fallback column growth exceeds 60,000 B");
        let after = VAR_VAR_BFS_FALLBACKS.with(|n| n.get());
        assert_eq!(
            after - before,
            1,
            "expected eager BFS fallback to run after SCC rolled back"
        );
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory
            ),
            "expected memory BudgetExceeded from eager BFS fallback, got {err:?}"
        );

        // 3. Force SCC to decline upfront (`1,300 * 32 = 41,600 > 40,000 = budget_cap` at
        //    80,000 B) with 4,201 active-graph nodes (`2,600` endpoints + `1,600` isolated +
        //    `ex:o`). Verify eager BFS runs, uses exact-size reservation past 4,096 instead
        //    of doubling to 8,192, and keeps `mem_peak_bytes <= 80_000`.
        let mut ttl_bfs = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..1_300usize {
            ttl_bfs.push_str(&format!("ex:u{i} ex:p ex:v{i} .\n"));
        }
        for i in 0..1_600usize {
            ttl_bfs.push_str(&format!("ex:iso{i} ex:q ex:o .\n"));
        }
        let store_bfs = load_trig(&ttl_bfs);
        let before_bfs = VAR_VAR_BFS_FALLBACKS.with(|n| n.get());
        let fits = QueryOptions {
            max_memory_bytes: Some(80_000),
            no_cache: true,
            ..QueryOptions::default()
        };
        let res = query(
            store_bfs.snapshot(),
            "PREFIX ex: <http://ex.org/> SELECT ?x WHERE { ?x ex:p* ?x }",
            &fits,
        )
        .unwrap();
        let after_bfs = VAR_VAR_BFS_FALLBACKS.with(|n| n.get());
        assert_eq!(
            after_bfs - before_bfs,
            1,
            "expected SCC to decline and eager BFS fallback to execute"
        );
        assert_eq!(res.test_table().len(), 4_201);
        assert_eq!(
            res.test_table().cols[0].capacity(),
            4_201,
            "expected exact-size reservation (4,201) in BFS fallback rather than doubling to 8,192"
        );
        assert!(
            res.mem_peak_bytes <= 80_000,
            "expected mem_peak_bytes {} <= 80_000",
            res.mem_peak_bytes
        );
    }

    #[test]
    fn eager_start_refill_accounts_for_retained_output_columns() {
        // Regression test for P2: subsequent `StartNodes` refills during eager BFS fallback
        // and SCC isolated zero-length emission must account for the physical capacity of
        // output columns retained from earlier chunks.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        ttl.push_str("ex:a ex:p ex:b .\n");
        for i in 0..300usize {
            ttl.push_str(&format!("ex:iso{i} ex:q ex:o .\n"));
        }
        let store = load_trig(&ttl);
        let snap = store.snapshot();
        let p_id = snap.lookup_iri("http://ex.org/p").unwrap().0;
        let spec = PathSpec {
            subj: crate::sparql::plan::PathEnd::Var(0),
            obj: crate::sparql::plan::PathEnd::Var(0),
            min: 0,
            max_one: false,
            simple: Some((p_id, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        let emit = EmitTarget {
            sv: Some(0),
            ov: Some(0),
            gid: None,
        };

        // Case 1: `out` already holds 2,048 rows (16,384 B capacity) and `mem_limit` leaves
        // only 8 B beyond the retained output column — not enough to admit even a 1-node
        // side + 1-node merge chunk (16 B). `emit_isolated_zero_length` must refuse with
        // `BudgetExceeded` instead of ignoring the retained output column.
        let mut ctx_refuse = Ctx::new(snap.clone());
        ctx_refuse.mem_limit = 16_392;
        let mut out_full = Table::new(vec![0]);
        out_full.cols[0].reserve_exact(2_048);
        out_full.cols[0].resize(2_048, Id(1));
        out_full.len = 2_048;
        let err = emit_isolated_zero_length(
            &ctx_refuse,
            &spec,
            &GraphFilter::Default,
            None,
            emit,
            &[],
            &mut out_full,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(ref b) if b.kind == crate::BudgetKind::Memory
            ),
            "expected memory BudgetExceeded when retained output leaves no room for StartNodes, got {err:?}"
        );

        // Case 2: `out` holds 512 rows (4,096 B capacity) and `mem_limit = 20_000` B leaves
        // room for multiple small `StartNodes` refills plus 303 appended isolated rows
        // (total 815 rows <= 1,024 capacity -> moving peak 12,288 B + small chunk <= 20,000 B).
        // Must complete all 303 nodes while keeping `mem_peak() <= 20_000`.
        let mut ctx_fit = Ctx::new(snap);
        ctx_fit.mem_limit = 20_000;
        let mut out_fit = Table::new(vec![0]);
        out_fit.cols[0].reserve_exact(512);
        out_fit.cols[0].resize(512, Id(1));
        out_fit.len = 512;
        emit_isolated_zero_length(
            &ctx_fit,
            &spec,
            &GraphFilter::Default,
            None,
            emit,
            &[],
            &mut out_fit,
        )
        .unwrap();
        assert_eq!(out_fit.len(), 512 + 303);
        assert!(
            ctx_fit.mem_peak() <= ctx_fit.mem_limit,
            "peak {} exceeded mem_limit {} across refills with retained output",
            ctx_fit.mem_peak(),
            ctx_fit.mem_limit
        );
    }
}
