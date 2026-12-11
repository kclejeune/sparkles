//! Existential chase evaluation (restricted and semi-oblivious TGDs, spec C24 §6.5).
//!
//! Each stratum with existential rules runs in rounds, Datalog first:
//! 1. Evaluate the stratum's non-existential rules to their fixpoint (semi-naively after
//!    the first round).
//! 2. Apply each existential rule (`ChaseRule`) in program order, one at a time, against
//!    the facts the earlier rules added:
//!    - Match the rule's body (parallel across work items) to collect distinct frontier
//!      tuples, sorted deterministically so output is invariant across thread counts.
//!    - In [`ChaseMode::Restricted`] (default), probe `Graph` for each frontier tuple
//!      (parallel across tuples, purely read-only, with cancellation polling) to check
//!      whether a single assignment to all existential variables simultaneously satisfies
//!      every head atom. Only frontier tuples without a witness fire.
//!    - In [`ChaseMode::SemiOblivious`], skip the witness probe and key fresh blank nodes
//!      deterministically by `(rule_id, exist_idx, frontier_tuple)`.
//!    - Invent fresh blank nodes and materialize head atoms in deterministic frontier
//!      order, enforcing exact `max_inferred` limits and pre-admitted `Budget`/`Held`
//!      growth before merging into `Graph`.

use super::{
    Eval, Held, Item, Limits, MAX_SPLIT_DEPTH, Mode, Origin, Slot, Step, TRIPLE,
    implicit_fact_delta, index_needs, list_delta, plan_iteration_with, run_from, shares, split_at,
};
use crate::ChaseMode;
use crate::budget::{BudgetFailure, table_bytes, table_grown};
use crate::builtins::HeadAction;
use crate::facts::{BaseCursor, Memo};
use crate::graph::{Graph, Triple};
use crate::ir::lower::{ChaseHead, ChaseRule, NIL};
use crate::terms::{CHASE_NULL, LocalTerm, SKOLEM_BNODE, TAIL, Terms};
use crate::tier::CandsCursor;
use rayon::prelude::*;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use sparkles_core::id::{Id, Tag};
use std::cmp::Ordering as CmpOrdering;
use std::mem::size_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type FrontierTuple = SmallVec<[u64; 4]>;

const BASE_BATCH: usize = 8;

#[cfg(test)]
type BaseMeterHook = Box<dyn FnMut(u64) + Send>;

#[cfg(test)]
static WITNESS_BASE_METER_HOOK: Mutex<Option<BaseMeterHook>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_witness_base_meter_hook(hook: Option<BaseMeterHook>) {
    *WITNESS_BASE_METER_HOOK.lock().unwrap() = hook;
}

fn reserve_vec_charged<T>(
    v: &mut Vec<T>,
    held: &mut Held,
    additional: usize,
) -> Result<(), BudgetFailure> {
    let need = v
        .len()
        .checked_add(additional)
        .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
    if need <= v.capacity() {
        return Ok(());
    }
    let old_cap = v.capacity();
    let next = need.max(old_cap.saturating_mul(2)).max(8);
    let next_bytes = next
        .checked_mul(size_of::<T>())
        .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
    held.try_grow(next_bytes)?;
    v.reserve_exact(next - v.len());
    held.shrink(old_cap.saturating_mul(size_of::<T>()));
    let spare = v.capacity().saturating_sub(next);
    if spare > 0 {
        held.grow(spare.saturating_mul(size_of::<T>()))?;
    }
    Ok(())
}

/// Run one stratum containing existential rules (`chase`) and optional non-existential
/// rules (`datalog`) to its fixpoint. Returns the updated total iteration count.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_chase_stratum(
    g: &mut Graph,
    datalog: &[super::CRule],
    chase: &[ChaseRule],
    terms: &Terms,
    limits: &Limits,
    base_len: u32,
    mut iterations: usize,
    lists: Option<(u64, u64)>,
) -> anyhow::Result<usize> {
    let mut datalog_start: Option<u32> = None;
    let mut rule_seen: Vec<Option<u32>> = vec![None; chase.len()];

    loop {
        if limits.stopped() {
            return Err(limits.stop_error());
        }
        // 1. Evaluate non-existential rules of this stratum to their fixpoint first.
        if !datalog.is_empty() && datalog_start.is_none_or(|start| start < g.len()) {
            let origin = Origin {
                base_len: Some(base_len),
                iterations,
                lists,
                same_as_compression: None,
                compact_sym_trans: None,
            };
            iterations =
                run_from(g, datalog, terms, limits, datalog_start, None, origin)?.iterations;
            datalog_start = Some(g.len());
        }

        // 2. Apply existential rules one at a time in program order.
        let mut any_added = false;
        for (ci, cr) in chase.iter().enumerate() {
            if limits.stopped() {
                return Err(limits.stop_error());
            }
            let de = g.len();
            let (naive, ds) = match rule_seen[ci] {
                None => (true, 0),
                Some(prev) if prev < de => (false, prev),
                Some(_) => continue,
            };
            if iterations >= limits.max_iterations {
                anyhow::bail!(
                    "reasoning did not reach a fixpoint within {} iterations ({} triples derived so far)",
                    limits.max_iterations,
                    g.len() - base_len
                );
            }
            limits
                .budget
                .check()
                .map_err(|e| e.with_context(format!(" (in iteration {})", iterations + 1)))?;
            let added = eval_chase_rule(
                g, cr, terms, limits, base_len, iterations, naive, ds, de, lists,
            )?;
            iterations += 1;
            // Record `de` (before this rule's own additions) so any self-feeding TGD sees
            // its own newly derived facts in the next round.
            rule_seen[ci] = Some(de);
            if added > 0 {
                any_added = true;
            }
        }

        if !any_added {
            break;
        }
    }
    Ok(iterations)
}

#[allow(clippy::too_many_arguments)]
fn eval_chase_rule(
    g: &mut Graph,
    cr: &ChaseRule,
    terms: &Terms,
    limits: &Limits,
    base_len: u32,
    iteration: usize,
    naive: bool,
    ds: u32,
    de: u32,
    lists: Option<(u64, u64)>,
) -> anyhow::Result<u32> {
    let memory = |e: BudgetFailure| -> anyhow::Error {
        e.with_context(format!(
            " (rule '{}', in iteration {})",
            cr.body.name,
            iteration + 1
        ))
        .into()
    };

    terms.analysis_round(iteration);
    g.set_compaction_floor(ds);
    if limits.stopped() {
        return Err(limits.stop_error());
    }

    let body_slice = std::slice::from_ref(&cr.body);
    let tasks = plan_iteration_with(
        g,
        body_slice,
        naive,
        ds,
        de,
        None,
        limits.sampled_planning,
        lists,
    );
    if tasks.is_empty() {
        return Ok(0);
    }

    // Ensure indexes required by both body plans and (in restricted mode) witness probes.
    let (mut need_s, mut need_o) = if limits.chase_mode == ChaseMode::Restricted {
        (cr.witness_needs_s, cr.witness_needs_o)
    } else {
        (false, false)
    };
    for (_, p) in &tasks {
        let (s, o) = index_needs(&cr.body, p);
        need_s |= s;
        need_o |= o;
    }
    if need_s {
        g.ensure_index(true, true).map_err(memory)?;
    }
    if need_o {
        g.ensure_index(false, true).map_err(memory)?;
    }

    // ---- Step 1: Collect body-matched frontier tuples in parallel.
    let (mut frontiers, mut frontiers_held) = collect_frontiers(
        g, cr, &tasks, terms, limits, iteration, naive, ds, de, lists,
    )?;
    if frontiers.is_empty() {
        return Ok(0);
    }

    // ---- Step 2: Filter out satisfied triggers in restricted chase mode.
    if limits.chase_mode == ChaseMode::Restricted {
        frontiers = filter_unsatisfied_frontiers(
            g,
            cr,
            terms,
            limits,
            frontiers,
            &mut frontiers_held,
            iteration,
        )?;
        if frontiers.is_empty() {
            return Ok(0);
        }
    }

    // ---- Step 3: Deterministically invent nulls, emit heads, enforce limits, and merge.
    emit_and_merge(
        g,
        cr,
        terms,
        limits,
        base_len,
        iteration,
        &frontiers,
        frontiers_held,
    )
}

/// Evaluate the body plans of `cr` in parallel and return deterministically sorted,
/// deduplicated frontier tuples with their admitted [`Held`] charge.
#[allow(clippy::too_many_arguments)]
fn collect_frontiers(
    g: &Graph,
    cr: &ChaseRule,
    tasks: &[(usize, Vec<Step>)],
    terms: &Terms,
    limits: &Limits,
    iteration: usize,
    naive: bool,
    ds: u32,
    de: u32,
    lists: Option<(u64, u64)>,
) -> anyhow::Result<(Vec<FrontierTuple>, Held)> {
    let memory = |e: BudgetFailure| -> anyhow::Error {
        e.with_context(format!(
            " (rule '{}', in iteration {})",
            cr.body.name,
            iteration + 1
        ))
        .into()
    };

    let abort = AtomicBool::new(false);
    let split_min = rayon::current_num_threads().max(1) * 4;
    let mut work: Vec<Item<'_>> = Vec::new();
    let mut work_held = Held::new(&limits.budget);
    let mut split_held = Held::new(&limits.budget);

    for (_, p) in tasks {
        let first = shares(g, &cr.body, p, 0, &[])?;
        let implicit_replay = !naive && implicit_fact_delta(g, &cr.body, ds, de);
        let deeper = (!implicit_replay && first.len() < split_min)
            .then(|| {
                p.iter()
                    .skip(1)
                    .position(|s| matches!(s, Step::Atom { .. }))
            })
            .flatten()
            .map(|d| d + 1);
        if let Some(mut d) = deeper {
            let mut best = None;
            for _ in 0..MAX_SPLIT_DEPTH {
                let split = split_at(
                    g, terms, &cr.body, p, 0, d, &first, &abort, limits, split_min, None,
                )
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m),
                    None => e,
                })?;
                let Some((items, held)) = split else {
                    break;
                };
                let enough = items.len() >= split_min;
                best = Some((items, held));
                let next = p
                    .iter()
                    .skip(d + 1)
                    .position(|s| matches!(s, Step::Atom { .. }));
                match next {
                    Some(n) if !enough => d += 1 + n,
                    _ => break,
                }
            }
            if let Some((items, held)) = best {
                reserve_vec_charged(&mut work, &mut work_held, items.len()).map_err(memory)?;
                work.extend(items);
                split_held.absorb(held);
                continue;
            }
        }
        reserve_vec_charged(&mut work, &mut work_held, first.len()).map_err(memory)?;
        work.extend(first.into_iter().map(|f| Item {
            ri: 0,
            steps: p.as_slice(),
            k: 0,
            b: Vec::new(),
            first: f,
        }));
    }

    let empty_frontier = cr.frontier.is_empty();
    let empty_matched = AtomicBool::new(false);
    let spilled_bytes = if cr.frontier.len() > 4 {
        cr.frontier.len() * size_of::<u64>()
    } else {
        0
    };
    let buf_bytes = if cr.body.nvars > 16 {
        cr.body.nvars * size_of::<u64>()
    } else {
        0
    };

    type WorkerResult = (Vec<FrontierTuple>, Held, Option<anyhow::Error>);
    let eval_item = |item: &Item<'_>| -> WorkerResult {
        if abort.load(Ordering::Relaxed)
            || limits.stopped()
            || (empty_frontier && empty_matched.load(Ordering::Relaxed))
        {
            return (Vec::new(), Held::new(&limits.budget), None);
        }
        let mut local_seen: FxHashSet<FrontierTuple> = FxHashSet::default();
        let mut local_held = Held::new(&limits.budget);
        let mut local_out: Vec<FrontierTuple> = Vec::new();
        let mut matched_empty = false;

        // Pre-admit reusable wide frontier probe buffer and bindings buffer before allocating.
        let probe_bytes = if empty_frontier { 0 } else { spilled_bytes };
        if let Err(e) = local_held.try_grow(probe_bytes.saturating_add(buf_bytes)) {
            abort.store(true, Ordering::Relaxed);
            return (Vec::new(), Held::new(&limits.budget), Some(e.into()));
        }
        let mut probe_key: FrontierTuple = if probe_bytes > 0 {
            FrontierTuple::with_capacity(cr.frontier.len())
        } else {
            FrontierTuple::new()
        };

        let mut sink = |b: &[u64]| -> anyhow::Result<bool> {
            if empty_frontier {
                matched_empty = true;
                empty_matched.store(true, Ordering::Relaxed);
                return Ok(false);
            }
            probe_key.clear();
            for &v in &cr.frontier {
                probe_key.push(b[v]);
            }
            if local_seen.contains(&probe_key) {
                return Ok(true);
            }
            // Charge spilled key storage AND hash-table growth BEFORE allocating/inserting.
            if spilled_bytes > 0 {
                local_held.try_grow(spilled_bytes)?;
            }
            let (cap, len) = (local_seen.capacity(), local_seen.len());
            if len == cap {
                let next = table_bytes(table_grown(cap, len, 1), size_of::<FrontierTuple>());
                if let Err(e) = local_held.try_grow(next) {
                    if spilled_bytes > 0 {
                        local_held.shrink(spilled_bytes.min(local_held.bytes()));
                    }
                    return Err(e.into());
                }
                local_seen.reserve(1);
                local_held.shrink(table_bytes(cap, size_of::<FrontierTuple>()) + next);
                let new_cap = local_seen.capacity();
                local_held.grow(table_bytes(new_cap, size_of::<FrontierTuple>()))?;
            }
            let mut key: FrontierTuple = FrontierTuple::with_capacity(cr.frontier.len());
            key.extend_from_slice(&probe_key);
            local_seen.insert(key);
            Ok(true)
        };

        let mut ev = Eval::new(
            g,
            terms,
            &cr.body,
            item.steps,
            de,
            &abort,
            limits.cancel.as_deref(),
            usize::MAX,
            Mode::Frontier { sink: &mut sink },
            &limits.budget,
        );
        ev.set_deadline(limits.deadline);
        if !naive
            && implicit_fact_delta(g, &cr.body, ds, de)
            && !list_delta(g, &cr.body, ds, de, lists)
        {
            ev.delta_since = Some(ds);
        }
        let mut buf: SmallVec<[u64; 16]> = smallvec::smallvec![0u64; cr.body.nvars];
        if item.b.is_empty() {
            ev.run(item.k, &mut buf, item.first.clone());
        }
        for b in &item.b {
            if ev.err.is_some()
                || abort.load(Ordering::Relaxed)
                || (empty_frontier && empty_matched.load(Ordering::Relaxed))
            {
                break;
            }
            buf.copy_from_slice(b);
            ev.run(item.k, &mut buf, item.first.clone());
        }
        let err = ev.err.take();
        drop(ev);
        drop(buf);
        drop(probe_key);
        let scratch_bytes = probe_bytes.saturating_add(buf_bytes);
        if scratch_bytes > 0 {
            local_held.shrink(scratch_bytes.min(local_held.bytes()));
        }
        if err.is_some() {
            abort.store(true, Ordering::Relaxed);
            return (Vec::new(), Held::new(&limits.budget), err);
        }
        if matched_empty {
            if let Err(e) = local_held.try_grow(size_of::<FrontierTuple>()) {
                abort.store(true, Ordering::Relaxed);
                return (Vec::new(), Held::new(&limits.budget), Some(e.into()));
            }
            return (vec![FrontierTuple::new()], local_held, None);
        }
        if !local_seen.is_empty() {
            let n = local_seen.len();
            let vec_bytes = n.saturating_mul(size_of::<FrontierTuple>());
            if let Err(e) = local_held.try_grow(vec_bytes) {
                abort.store(true, Ordering::Relaxed);
                return (Vec::new(), Held::new(&limits.budget), Some(e.into()));
            }
            let set_bytes = table_bytes(local_seen.capacity(), size_of::<FrontierTuple>());
            local_out = Vec::with_capacity(n);
            local_out.extend(local_seen.drain());
            drop(local_seen);
            local_held.shrink(set_bytes.min(local_held.bytes()));
        }
        (local_out, local_held, None)
    };

    let parts_held = Held::try_new_exact(
        &limits.budget,
        work.len().saturating_mul(size_of::<WorkerResult>()),
    )
    .map_err(memory)?;
    let parts: Vec<WorkerResult> = if work.is_empty() {
        Vec::new()
    } else if work.len() == 1 {
        vec![eval_item(&work[0])]
    } else {
        work.par_iter().map(eval_item).collect()
    };
    drop(work);
    drop(work_held);
    drop(split_held);

    if limits.stopped() {
        return Err(limits.stop_error());
    }

    let part_vecs_held = Held::try_new_exact(
        &limits.budget,
        parts
            .len()
            .saturating_mul(size_of::<(Vec<FrontierTuple>, Held)>()),
    )
    .map_err(memory)?;
    let mut total = 0usize;
    let mut part_vecs: Vec<(Vec<FrontierTuple>, Held)> = Vec::with_capacity(parts.len());
    for (v, h, err) in parts {
        if let Some(e) = err {
            return Err(match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m),
                None => e,
            });
        }
        total = total.saturating_add(v.len());
        part_vecs.push((v, h));
    }
    drop(parts_held);

    if empty_frontier {
        drop(part_vecs);
        drop(part_vecs_held);
        return if total > 0 {
            let h =
                Held::try_new_exact(&limits.budget, size_of::<FrontierTuple>()).map_err(memory)?;
            Ok((vec![FrontierTuple::new()], h))
        } else {
            Ok((Vec::new(), Held::new(&limits.budget)))
        };
    }

    if total == 0 {
        drop(part_vecs);
        drop(part_vecs_held);
        return Ok((Vec::new(), Held::new(&limits.budget)));
    }

    let mut held = Held::new(&limits.budget);
    held.try_grow(total.saturating_mul(size_of::<FrontierTuple>()))
        .map_err(memory)?;
    let mut frontiers: Vec<FrontierTuple> = Vec::with_capacity(total);
    for (mut v, mut h) in part_vecs {
        let vec_cap_bytes = v.capacity().saturating_mul(size_of::<FrontierTuple>());
        let spilled_kept = v.len().saturating_mul(spilled_bytes);
        let spilled_credit = h.split(spilled_kept.min(h.bytes()));
        held.absorb(spilled_credit);
        frontiers.append(&mut v);
        drop(v);
        h.shrink(vec_cap_bytes.min(h.bytes()));
        drop(h);
    }
    drop(part_vecs_held);

    // Sort deterministically across 1, 4, and 16 threads, then deduplicate.
    frontiers.sort_unstable_by(|a, b| cmp_frontier(terms, a, b));
    let before_dedup = frontiers.len();
    frontiers.dedup();
    let dropped = before_dedup - frontiers.len();
    if dropped > 0 && spilled_bytes > 0 {
        held.shrink((dropped * spilled_bytes).min(held.bytes()));
    }
    Ok((frontiers, held))
}

#[inline]
fn cmp_term_id(terms: &Terms, a: u64, b: u64) -> CmpOrdering {
    cmp_term_id_depth(terms, a, b, 0)
}

fn cmp_u64_slice_canonical(terms: &Terms, a: &[u8], b: &[u8], depth: usize) -> CmpOrdering {
    let (wa, _) = a.as_chunks::<8>();
    let (wb, _) = b.as_chunks::<8>();
    for (xa, xb) in wa.iter().zip(wb.iter()) {
        let ord = cmp_term_id_depth(
            terms,
            u64::from_le_bytes(*xa),
            u64::from_le_bytes(*xb),
            depth + 1,
        );
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    wa.len().cmp(&wb.len()).then_with(|| a.cmp(b))
}

fn local_rank(t: Option<&LocalTerm>) -> u8 {
    match t {
        Some(LocalTerm::Key(_)) => 0,
        Some(LocalTerm::RuleBNode(_)) => 1,
        Some(LocalTerm::KeyedBNode(_)) => 2,
        Some(LocalTerm::Tail(_)) => 3,
        Some(LocalTerm::BNode) => 4,
        None => 5,
    }
}

fn cmp_keyed_bnode(terms: &Terms, ka: &[u8], kb: &[u8], depth: usize) -> CmpOrdering {
    let kind_of = |k: &[u8]| -> u8 {
        if k.starts_with(SKOLEM_BNODE) {
            0
        } else if k.starts_with(CHASE_NULL) {
            1
        } else {
            2
        }
    };
    let (ta, tb) = (kind_of(ka), kind_of(kb));
    if ta != tb {
        return ta.cmp(&tb);
    }
    match ta {
        0 => cmp_u64_slice_canonical(
            terms,
            &ka[SKOLEM_BNODE.len()..],
            &kb[SKOLEM_BNODE.len()..],
            depth,
        ),
        1 => {
            let ra = &ka[CHASE_NULL.len()..];
            let rb = &kb[CHASE_NULL.len()..];
            if ra.len() >= 16 && rb.len() >= 16 {
                let rule_a = u64::from_le_bytes(ra[0..8].try_into().unwrap());
                let rule_b = u64::from_le_bytes(rb[0..8].try_into().unwrap());
                let ex_a = u64::from_le_bytes(ra[8..16].try_into().unwrap());
                let ex_b = u64::from_le_bytes(rb[8..16].try_into().unwrap());
                (rule_a, ex_a)
                    .cmp(&(rule_b, ex_b))
                    .then_with(|| cmp_u64_slice_canonical(terms, &ra[16..], &rb[16..], depth))
            } else {
                ka.cmp(kb)
            }
        }
        _ => ka.cmp(kb),
    }
}

fn cmp_tail_key(terms: &Terms, ka: &[u8], kb: &[u8], depth: usize) -> CmpOrdering {
    let (Some(ra), Some(rb)) = (ka.strip_prefix(TAIL), kb.strip_prefix(TAIL)) else {
        return ka.cmp(kb);
    };
    if ra.len() >= 8 && rb.len() >= 8 {
        let rel_a = u64::from_le_bytes(ra[0..8].try_into().unwrap());
        let rel_b = u64::from_le_bytes(rb[0..8].try_into().unwrap());
        rel_a
            .cmp(&rel_b)
            .then_with(|| cmp_u64_slice_canonical(terms, &ra[8..], &rb[8..], depth))
    } else {
        ka.cmp(kb)
    }
}

fn cmp_term_id_depth(terms: &Terms, a: u64, b: u64, depth: usize) -> CmpOrdering {
    if a == b {
        return CmpOrdering::Equal;
    }
    if depth >= 32 {
        return a.cmp(&b);
    }
    let la = Id(a).tag() == Tag::Local;
    let lb = Id(b).tag() == Tag::Local;
    match (la, lb) {
        (false, false) => a.cmp(&b),
        (false, true) => CmpOrdering::Less,
        (true, false) => CmpOrdering::Greater,
        (true, true) => {
            let ta = terms.local_ref(a);
            let tb = terms.local_ref(b);
            let rank_ord = local_rank(ta).cmp(&local_rank(tb));
            if rank_ord != CmpOrdering::Equal {
                return rank_ord;
            }
            match (ta, tb) {
                (Some(LocalTerm::Key(ka)), Some(LocalTerm::Key(kb)))
                | (Some(LocalTerm::RuleBNode(ka)), Some(LocalTerm::RuleBNode(kb))) => ka.cmp(kb),
                (Some(LocalTerm::KeyedBNode(ka)), Some(LocalTerm::KeyedBNode(kb))) => {
                    cmp_keyed_bnode(terms, ka, kb, depth)
                }
                (Some(LocalTerm::Tail(ka)), Some(LocalTerm::Tail(kb))) => {
                    cmp_tail_key(terms, ka, kb, depth)
                }
                _ => a.cmp(&b),
            }
        }
    }
}

#[inline]
fn cmp_frontier(terms: &Terms, a: &[u64], b: &[u64]) -> CmpOrdering {
    for (&x, &y) in a.iter().zip(b.iter()) {
        let ord = cmp_term_id(terms, x, y);
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// Filter `frontiers` to those for which NO single assignment to `cr.exists`
/// simultaneously satisfies every head atom in `g`.
fn filter_unsatisfied_frontiers(
    g: &Graph,
    cr: &ChaseRule,
    terms: &Terms,
    limits: &Limits,
    mut frontiers: Vec<FrontierTuple>,
    frontiers_held: &mut Held,
    iteration: usize,
) -> anyhow::Result<Vec<FrontierTuple>> {
    let memory = |e: BudgetFailure| -> anyhow::Error {
        e.with_context(format!(
            " (rule '{}', in iteration {})",
            cr.body.name,
            iteration + 1
        ))
        .into()
    };

    let abort = AtomicBool::new(false);
    // Charge a single compact `Vec<u8>` flag array (1 byte per frontier) + shared error
    // slot so the parallel path allocates zero unmetered `Vec<anyhow::Result<bool>>`.
    let flags_bytes = frontiers.len().saturating_mul(size_of::<u8>());
    let flags_held = Held::try_new_exact(&limits.budget, flags_bytes).map_err(memory)?;
    let mut satisfied: Vec<u8> = vec![0u8; frontiers.len()];

    if frontiers.len() >= 64 && rayon::current_num_threads() > 1 {
        let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
        frontiers
            .par_iter()
            .zip(satisfied.par_iter_mut())
            .for_each(|(f, slot)| {
                if abort.load(Ordering::Relaxed) || limits.stopped() {
                    abort.store(true, Ordering::Relaxed);
                    return;
                }
                let mut probe = WitnessProbe::new(g, terms, cr, &abort, limits);
                match probe.has_witness(f) {
                    Ok(yes) => *slot = u8::from(yes),
                    Err(e) => {
                        abort.store(true, Ordering::Relaxed);
                        let mut guard = first_err.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                    }
                }
            });
        if let Some(e) = first_err.into_inner().unwrap() {
            return Err(match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m),
                None => e,
            });
        }
    } else {
        for (f, slot) in frontiers.iter().zip(satisfied.iter_mut()) {
            if limits.stopped() {
                return Err(limits.stop_error());
            }
            let mut probe = WitnessProbe::new(g, terms, cr, &abort, limits);
            let yes = probe
                .has_witness(f)
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m),
                    None => e,
                })?;
            *slot = u8::from(yes);
        }
    }

    if limits.stopped() {
        return Err(limits.stop_error());
    }

    let spilled_bytes = if cr.frontier.len() > 4 {
        cr.frontier.len() * size_of::<u64>()
    } else {
        0
    };
    let mut idx = 0usize;
    frontiers.retain(|_| {
        let keep = satisfied[idx] == 0;
        idx += 1;
        keep
    });
    let dropped = satisfied.len() - frontiers.len();
    drop(satisfied);
    drop(flags_held);
    if frontiers.is_empty() {
        frontiers = Vec::new();
        frontiers_held.shrink(frontiers_held.bytes());
    } else if dropped > 0 && spilled_bytes > 0 {
        frontiers_held.shrink(
            dropped
                .saturating_mul(spilled_bytes)
                .min(frontiers_held.bytes()),
        );
    }
    Ok(frontiers)
}

/// Base-tier resumable batch scan state inside an iterative witness probe frame.
struct BaseScanState {
    cursor: BaseCursor,
    buf: [Triple; BASE_BATCH],
    len: u8,
    pos: u8,
}

enum FrameIter<'g> {
    Rel1 {
        key: u64,
        a0: Slot,
        cursor: CandsCursor<'g>,
    },
    Rel2 {
        key: u64,
        a0: Slot,
        a1: Slot,
        cursor: CandsCursor<'g>,
    },
    RelNTailBound {
        key: u64,
        h: u64,
        a0: Slot,
        cursor: CandsCursor<'g>,
    },
    RelNScan {
        key: u64,
        a0: Slot,
        cursor: CandsCursor<'g>,
    },
    Triple {
        sa: Slot,
        pa: Slot,
        oa: Slot,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        derived: Option<CandsCursor<'g>>,
        base: Option<Box<BaseScanState>>,
    },
}

struct ProbeFrame<'g> {
    idx: usize,
    newly: SmallVec<[usize; 4]>,
    cursor_extra_bytes: usize,
    newly_extra_bytes: usize,
    base_extra_bytes: usize,
    iter: FrameIter<'g>,
}

impl ProbeFrame<'_> {
    fn new(idx: usize, iter: FrameIter<'_>) -> ProbeFrame<'_> {
        let cursor_extra_bytes = match &iter {
            FrameIter::Rel1 { cursor, .. }
            | FrameIter::Rel2 { cursor, .. }
            | FrameIter::RelNTailBound { cursor, .. }
            | FrameIter::RelNScan { cursor, .. } => cursor.spilled_bytes(),
            FrameIter::Triple { derived, .. } => {
                derived.as_ref().map_or(0, CandsCursor::spilled_bytes)
            }
        };
        ProbeFrame {
            idx,
            newly: SmallVec::new(),
            cursor_extra_bytes,
            newly_extra_bytes: 0,
            base_extra_bytes: 0,
            iter,
        }
    }
}

enum EnterOutcome {
    Matched,
    Failed,
    Pushed,
}

enum AdvanceOutcome {
    Bound,
    Exhausted,
    Stopped,
}

fn push_probe_frame<'g>(
    stack: &mut Vec<ProbeFrame<'g>>,
    held: &mut Held,
    frame: ProbeFrame<'g>,
) -> Result<(), BudgetFailure> {
    let extra = frame.cursor_extra_bytes;
    if extra > 0 {
        held.try_grow(extra)?;
    }
    if let Err(e) = reserve_vec_charged(stack, held, 1) {
        if extra > 0 {
            held.shrink(extra.min(held.bytes()));
        }
        return Err(e);
    }
    stack.push(frame);
    Ok(())
}

fn sync_newly_charge(frame: &mut ProbeFrame<'_>, held: &mut Held) -> Result<(), BudgetFailure> {
    let live = if frame.newly.spilled() {
        frame.newly.capacity().saturating_mul(size_of::<usize>())
    } else {
        0
    };
    if live > frame.newly_extra_bytes {
        held.try_grow(live - frame.newly_extra_bytes)?;
        frame.newly_extra_bytes = live;
    } else if live < frame.newly_extra_bytes {
        held.shrink((frame.newly_extra_bytes - live).min(held.bytes()));
        frame.newly_extra_bytes = live;
    }
    Ok(())
}

/// Read-only conjunctive witness probe for one frontier tuple in restricted chase mode.
struct WitnessProbe<'a> {
    g: &'a Graph,
    terms: &'a Terms,
    cr: &'a ChaseRule,
    abort: &'a AtomicBool,
    limits: &'a Limits,
    memo: Memo,
    has_dead: bool,
    ticks: u32,
    stopped: bool,
    err: Option<anyhow::Error>,
}

impl Drop for WitnessProbe<'_> {
    fn drop(&mut self) {
        if let Some(base) = self.g.base() {
            base.add_scans(self.memo.scans);
        }
    }
}

impl<'a> WitnessProbe<'a> {
    fn new(
        g: &'a Graph,
        terms: &'a Terms,
        cr: &'a ChaseRule,
        abort: &'a AtomicBool,
        limits: &'a Limits,
    ) -> Self {
        Self {
            g,
            terms,
            cr,
            abort,
            limits,
            memo: Memo::default(),
            has_dead: g.dead_rows() > 0,
            ticks: 0,
            stopped: false,
            err: None,
        }
    }

    #[inline(always)]
    fn poll_stop(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks & 0xFF == 0 && (self.abort.load(Ordering::Relaxed) || self.limits.stopped()) {
            self.stopped = true;
            return true;
        }
        false
    }

    #[inline(always)]
    fn opt(s: Slot, b: &[u64]) -> Option<u64> {
        match s {
            Slot::Const(c) => Some(c),
            Slot::Var(v) => match b[v] {
                0 => None,
                x => Some(x),
            },
            Slot::Any => None,
        }
    }

    #[inline(always)]
    fn unify_slot(s: Slot, v: u64, b: &mut [u64], newly: &mut SmallVec<[usize; 4]>) -> bool {
        match s {
            Slot::Const(c) => c == v,
            Slot::Any => true,
            Slot::Var(x) => {
                if b[x] == 0 {
                    b[x] = v;
                    newly.push(x);
                    true
                } else {
                    b[x] == v
                }
            }
        }
    }

    fn has_witness(&mut self, frontier: &[u64]) -> anyhow::Result<bool> {
        let b_bytes = if self.cr.body.nvars > 16 {
            self.cr.body.nvars.saturating_mul(size_of::<u64>())
        } else {
            0
        };
        let _b_held = Held::try_new_exact(&self.limits.budget, b_bytes)?;
        let mut b: SmallVec<[u64; 16]> = smallvec::smallvec![0u64; self.cr.body.nvars];
        for (&v, &val) in self.cr.frontier.iter().zip(frontier.iter()) {
            b[v] = val;
        }
        for comp in &self.cr.witness_components {
            if self.poll_stop() {
                return Err(self.limits.stop_error());
            }
            let ok = self.satisfies_component(&comp.atoms, &mut b);
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            if self.stopped {
                return Err(self.limits.stop_error());
            }
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Iteratively check whether `atoms` can be simultaneously satisfied using an explicit,
    /// budget-metered backtracking stack (zero native recursion).
    fn satisfies_component(&mut self, atoms: &[usize], b: &mut [u64]) -> bool {
        let mut stack: Vec<ProbeFrame<'a>> = Vec::new();
        let mut stack_held = Held::new(&self.limits.budget);
        let mut next_idx: Option<usize> = Some(0);

        let result = loop {
            if self.poll_stop() {
                break false;
            }
            if let Some(idx) = next_idx.take() {
                if idx == atoms.len() {
                    break true;
                }
                match self.enter_atom(atoms[idx], idx, b, &mut stack, &mut stack_held) {
                    EnterOutcome::Matched => {
                        next_idx = Some(idx + 1);
                    }
                    EnterOutcome::Failed | EnterOutcome::Pushed => {}
                }
                continue;
            }

            let Some(top) = stack.last_mut() else {
                break false;
            };
            for &v in &top.newly {
                b[v] = 0;
            }
            top.newly.clear();

            let head = &self.cr.heads[atoms[top.idx]];
            match self.advance_frame(top, head, b, &mut stack_held) {
                AdvanceOutcome::Bound => {
                    if let Err(e) = sync_newly_charge(top, &mut stack_held) {
                        self.err.get_or_insert(e.into());
                        self.stopped = true;
                        break false;
                    }
                    next_idx = Some(top.idx + 1);
                }
                AdvanceOutcome::Exhausted => {
                    let popped = stack.pop().unwrap();
                    let extra = popped
                        .cursor_extra_bytes
                        .saturating_add(popped.newly_extra_bytes)
                        .saturating_add(popped.base_extra_bytes);
                    drop(popped);
                    if extra > 0 {
                        stack_held.shrink(extra.min(stack_held.bytes()));
                    }
                }
                AdvanceOutcome::Stopped => {
                    break false;
                }
            }
        };

        for frame in stack.iter().rev() {
            for &v in &frame.newly {
                b[v] = 0;
            }
        }
        drop(stack);
        drop(stack_held);
        result
    }

    fn push_frame(
        &mut self,
        stack: &mut Vec<ProbeFrame<'a>>,
        stack_held: &mut Held,
        frame: ProbeFrame<'a>,
    ) -> EnterOutcome {
        match push_probe_frame(stack, stack_held, frame) {
            Ok(()) => EnterOutcome::Pushed,
            Err(e) => {
                self.err.get_or_insert(e.into());
                self.stopped = true;
                EnterOutcome::Failed
            }
        }
    }

    fn enter_atom(
        &mut self,
        head_idx: usize,
        idx: usize,
        b: &[u64],
        stack: &mut Vec<ProbeFrame<'a>>,
        stack_held: &mut Held,
    ) -> EnterOutcome {
        let head = &self.cr.heads[head_idx];
        match head {
            ChaseHead::Rel0 { key } => {
                if self.g.position(&[NIL, *key, NIL]).is_some() {
                    EnterOutcome::Matched
                } else {
                    EnterOutcome::Failed
                }
            }
            ChaseHead::Rel1 { key, a0 } => {
                if let Some(sv) = Self::opt(*a0, b) {
                    if self.g.position(&[sv, *key, NIL]).is_some() {
                        EnterOutcome::Matched
                    } else {
                        EnterOutcome::Failed
                    }
                } else {
                    let cursor = self
                        .g
                        .cands(None, Some(*key), Some(NIL), 0, self.g.len())
                        .into_cursor();
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            FrameIter::Rel1 {
                                key: *key,
                                a0: *a0,
                                cursor,
                            },
                        ),
                    )
                }
            }
            ChaseHead::Rel2 { key, a0, a1 } => {
                let (s, o) = (Self::opt(*a0, b), Self::opt(*a1, b));
                if let (Some(sv), Some(ov)) = (s, o) {
                    if self.g.position(&[sv, *key, ov]).is_some() {
                        EnterOutcome::Matched
                    } else {
                        EnterOutcome::Failed
                    }
                } else {
                    let cursor = self
                        .g
                        .cands(s, Some(*key), o, 0, self.g.len())
                        .into_cursor();
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            FrameIter::Rel2 {
                                key: *key,
                                a0: *a0,
                                a1: *a1,
                                cursor,
                            },
                        ),
                    )
                }
            }
            ChaseHead::RelN { key, a0, tail } => {
                let tail_bound = tail.iter().all(|&s| Self::opt(s, b).is_some());
                if tail_bound {
                    let cols_bytes = if tail.len() > 8 {
                        tail.len().saturating_mul(size_of::<u64>())
                    } else {
                        0
                    };
                    let _cols_held = match Held::try_new_exact(&self.limits.budget, cols_bytes) {
                        Ok(h) => h,
                        Err(e) => {
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return EnterOutcome::Failed;
                        }
                    };
                    let cols: SmallVec<[u64; 8]> =
                        tail.iter().map(|&s| Self::opt(s, b).unwrap()).collect();
                    let Some(h) = self.terms.find_tail(*key, &cols) else {
                        return EnterOutcome::Failed;
                    };
                    if let Some(sv) = Self::opt(*a0, b) {
                        if self.g.position(&[sv, *key, h]).is_some() {
                            EnterOutcome::Matched
                        } else {
                            EnterOutcome::Failed
                        }
                    } else {
                        let cursor = self
                            .g
                            .cands(None, Some(*key), Some(h), 0, self.g.len())
                            .into_cursor();
                        self.push_frame(
                            stack,
                            stack_held,
                            ProbeFrame::new(
                                idx,
                                FrameIter::RelNTailBound {
                                    key: *key,
                                    h,
                                    a0: *a0,
                                    cursor,
                                },
                            ),
                        )
                    }
                } else {
                    let s = Self::opt(*a0, b);
                    let cursor = self
                        .g
                        .cands(s, Some(*key), None, 0, self.g.len())
                        .into_cursor();
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            FrameIter::RelNScan {
                                key: *key,
                                a0: *a0,
                                cursor,
                            },
                        ),
                    )
                }
            }
            ChaseHead::Triple([sa, pa, oa]) => {
                let (s, p, o) = (Self::opt(*sa, b), Self::opt(*pa, b), Self::opt(*oa, b));
                if let (Some(sv), Some(pv), Some(ov)) = (s, p, o) {
                    match self.g.try_contains(&[sv, pv, ov]) {
                        Ok(true) => return EnterOutcome::Matched,
                        Ok(false) => return EnterOutcome::Failed,
                        Err(e) => {
                            self.err.get_or_insert(e);
                            self.stopped = true;
                            return EnterOutcome::Failed;
                        }
                    }
                }
                let derived = Some(self.g.cands(s, p, o, 0, self.g.len()).into_cursor());
                self.push_frame(
                    stack,
                    stack_held,
                    ProbeFrame::new(
                        idx,
                        FrameIter::Triple {
                            sa: *sa,
                            pa: *pa,
                            oa: *oa,
                            s,
                            p,
                            o,
                            derived,
                            base: None,
                        },
                    ),
                )
            }
            ChaseHead::Action(action, args) => {
                // All head-action variables are bound by frontier (`ir.rs` enforces this).
                let vals: SmallVec<[u64; 4]> =
                    args.iter().map(|&s| Self::opt(s, b).unwrap_or(0)).collect();
                let list_head = match action {
                    HeadAction::ListMapAsSubject => vals[0],
                    HeadAction::ListMapAsObject => vals[2],
                };
                let mut memo = std::mem::take(&mut self.memo);
                let members = self.g.list(
                    &mut memo,
                    list_head,
                    self.terms.rdf_first,
                    self.terms.rdf_rest,
                    self.terms.rdf_nil,
                    self.g.len(),
                );
                memo.scans += self.memo.scans;
                self.memo = memo;
                let Some(members) = members else {
                    return EnterOutcome::Matched;
                };
                for m in members {
                    if self.poll_stop() {
                        return EnterOutcome::Failed;
                    }
                    let t = match action {
                        HeadAction::ListMapAsSubject => [m, vals[1], vals[2]],
                        HeadAction::ListMapAsObject => [vals[0], vals[1], m],
                    };
                    match self.g.try_contains(&t) {
                        Ok(true) => {}
                        Ok(false) => return EnterOutcome::Failed,
                        Err(e) => {
                            self.err.get_or_insert(e);
                            self.stopped = true;
                            return EnterOutcome::Failed;
                        }
                    }
                }
                EnterOutcome::Matched
            }
        }
    }

    fn advance_frame(
        &mut self,
        frame: &mut ProbeFrame<'a>,
        head: &ChaseHead,
        b: &mut [u64],
        stack_held: &mut Held,
    ) -> AdvanceOutcome {
        match &mut frame.iter {
            FrameIter::Rel1 { key, a0, cursor } => {
                while let Some(row) = cursor.next() {
                    if self.poll_stop() {
                        return AdvanceOutcome::Stopped;
                    }
                    if self.has_dead && !self.g.alive(row) {
                        continue;
                    }
                    let t = self.g.triple(row);
                    if t[1] != *key || t[2] != NIL {
                        continue;
                    }
                    if Self::unify_slot(*a0, t[0], b, &mut frame.newly) {
                        return AdvanceOutcome::Bound;
                    }
                    for &v in &frame.newly {
                        b[v] = 0;
                    }
                    frame.newly.clear();
                }
                AdvanceOutcome::Exhausted
            }
            FrameIter::Rel2 {
                key,
                a0,
                a1,
                cursor,
            } => {
                while let Some(row) = cursor.next() {
                    if self.poll_stop() {
                        return AdvanceOutcome::Stopped;
                    }
                    if self.has_dead && !self.g.alive(row) {
                        continue;
                    }
                    let t = self.g.triple(row);
                    if t[1] != *key {
                        continue;
                    }
                    if Self::unify_slot(*a0, t[0], b, &mut frame.newly)
                        && Self::unify_slot(*a1, t[2], b, &mut frame.newly)
                    {
                        return AdvanceOutcome::Bound;
                    }
                    for &v in &frame.newly {
                        b[v] = 0;
                    }
                    frame.newly.clear();
                }
                AdvanceOutcome::Exhausted
            }
            FrameIter::RelNTailBound { key, h, a0, cursor } => {
                while let Some(row) = cursor.next() {
                    if self.poll_stop() {
                        return AdvanceOutcome::Stopped;
                    }
                    if self.has_dead && !self.g.alive(row) {
                        continue;
                    }
                    let t = self.g.triple(row);
                    if t[1] != *key || t[2] != *h {
                        continue;
                    }
                    if Self::unify_slot(*a0, t[0], b, &mut frame.newly) {
                        return AdvanceOutcome::Bound;
                    }
                    for &v in &frame.newly {
                        b[v] = 0;
                    }
                    frame.newly.clear();
                }
                AdvanceOutcome::Exhausted
            }
            FrameIter::RelNScan { key, a0, cursor } => {
                let ChaseHead::RelN { tail, .. } = head else {
                    unreachable!("RelNScan frame matches ChaseHead::RelN");
                };
                while let Some(row) = cursor.next() {
                    if self.poll_stop() {
                        return AdvanceOutcome::Stopped;
                    }
                    if self.has_dead && !self.g.alive(row) {
                        continue;
                    }
                    let t = self.g.triple(row);
                    if t[1] != *key {
                        continue;
                    }
                    let Some((k2, cols)) = self.terms.tail(t[2]) else {
                        continue;
                    };
                    if k2 != *key {
                        continue;
                    }
                    let mut ok = Self::unify_slot(*a0, t[0], b, &mut frame.newly);
                    if ok {
                        let mut count = 0usize;
                        for (slot, val) in tail.iter().zip(cols) {
                            count += 1;
                            if !Self::unify_slot(*slot, val, b, &mut frame.newly) {
                                ok = false;
                                break;
                            }
                        }
                        if count != tail.len() {
                            ok = false;
                        }
                    }
                    if ok {
                        return AdvanceOutcome::Bound;
                    }
                    for &v in &frame.newly {
                        b[v] = 0;
                    }
                    frame.newly.clear();
                }
                AdvanceOutcome::Exhausted
            }
            FrameIter::Triple {
                sa,
                pa,
                oa,
                s,
                p,
                o,
                derived,
                base,
            } => {
                if let Some(cursor) = derived.as_mut() {
                    while let Some(row) = cursor.next() {
                        if self.poll_stop() {
                            return AdvanceOutcome::Stopped;
                        }
                        if self.has_dead && !self.g.alive(row) {
                            continue;
                        }
                        let t = self.g.triple(row);
                        if p.is_none() && self.g.is_hidden(t[1]) {
                            continue;
                        }
                        if Self::unify_slot(*sa, t[0], b, &mut frame.newly)
                            && Self::unify_slot(*pa, t[1], b, &mut frame.newly)
                            && Self::unify_slot(*oa, t[2], b, &mut frame.newly)
                        {
                            return AdvanceOutcome::Bound;
                        }
                        for &v in &frame.newly {
                            b[v] = 0;
                        }
                        frame.newly.clear();
                    }
                    *derived = None;
                }

                let Some(base_tier) = self.g.base() else {
                    return AdvanceOutcome::Exhausted;
                };
                if base.is_none() {
                    let state_bytes = size_of::<BaseScanState>();
                    if let Err(e) = stack_held.try_grow(state_bytes) {
                        self.err.get_or_insert(e.into());
                        self.stopped = true;
                        return AdvanceOutcome::Stopped;
                    }
                    frame.base_extra_bytes = state_bytes;
                    *base = Some(Box::new(BaseScanState {
                        cursor: base_tier.cursor(*s, *p, *o),
                        buf: [[0u64; 3]; BASE_BATCH],
                        len: 0,
                        pos: 0,
                    }));
                }
                let state = base.as_deref_mut().unwrap();

                loop {
                    while state.pos < state.len {
                        if self.poll_stop() {
                            return AdvanceOutcome::Stopped;
                        }
                        let t = state.buf[state.pos as usize];
                        state.pos += 1;
                        if Self::unify_slot(*sa, t[0], b, &mut frame.newly)
                            && Self::unify_slot(*pa, t[1], b, &mut frame.newly)
                            && Self::unify_slot(*oa, t[2], b, &mut frame.newly)
                        {
                            return AdvanceOutcome::Bound;
                        }
                        for &v in &frame.newly {
                            b[v] = 0;
                        }
                        frame.newly.clear();
                    }

                    let abort = self.abort;
                    let limits = self.limits;
                    let mut meter = |rows: u64| -> anyhow::Result<()> {
                        #[cfg(test)]
                        if let Some(hook) = WITNESS_BASE_METER_HOOK.lock().unwrap().as_mut() {
                            hook(rows);
                        }
                        let _ = rows;
                        if abort.load(Ordering::Relaxed) || limits.stopped() {
                            return Err(limits.stop_error());
                        }
                        Ok(())
                    };
                    let mut memo = std::mem::take(&mut self.memo);
                    let res = base_tier.next_batch_metered(
                        &mut memo,
                        &mut state.cursor,
                        &mut meter,
                        &mut state.buf,
                        |t| self.g.base_triple_visible(t),
                    );
                    memo.scans += self.memo.scans;
                    self.memo = memo;
                    match res {
                        Ok(0) => return AdvanceOutcome::Exhausted,
                        Ok(n) => {
                            state.len = n as u8;
                            state.pos = 0;
                        }
                        Err(e) => {
                            if self.abort.load(Ordering::Relaxed) || self.limits.stopped() {
                                self.stopped = true;
                            } else {
                                self.err.get_or_insert(e);
                                self.stopped = true;
                            }
                            return AdvanceOutcome::Stopped;
                        }
                    }
                }
            }
        }
    }
}

/// Invent fresh deterministic nulls for each surviving frontier tuple, materialize all
/// head atoms, enforce exact `max_inferred` and `Budget`/`Held` limits, and merge into `g`.
#[allow(clippy::too_many_arguments)]
fn emit_and_merge(
    g: &mut Graph,
    cr: &ChaseRule,
    terms: &Terms,
    limits: &Limits,
    base_len: u32,
    iteration: usize,
    frontiers: &[FrontierTuple],
    frontiers_held: Held,
) -> anyhow::Result<u32> {
    let memory = |e: BudgetFailure| -> anyhow::Error {
        e.with_context(format!(
            " (rule '{}', in iteration {})",
            cr.body.name,
            iteration + 1
        ))
        .into()
    };

    let already_counted = limits.counted_since(g, base_len);
    let already_rels = g.relation_rows(base_len);
    let rel_bound = limits.relation_row_bound(g);

    let mut out: Vec<Triple> = Vec::new();
    let mut out_held = Held::new(&limits.budget);
    let mut seen: FxHashSet<Triple> = FxHashSet::default();
    let mut seen_held = Held::new(&limits.budget);
    let mut new_counted = 0usize;
    let mut new_rels = 0usize;

    let b_bytes = if cr.body.nvars > 16 {
        cr.body.nvars.saturating_mul(size_of::<u64>())
    } else {
        0
    };
    let b_held = Held::try_new_exact(&limits.budget, b_bytes).map_err(memory)?;
    let mut b: SmallVec<[u64; 16]> = smallvec::smallvec![0u64; cr.body.nvars];
    let mut list_memo = Memo::default();

    let push_triple = |t: Triple,
                       is_rel: bool,
                       g: &Graph,
                       out: &mut Vec<Triple>,
                       out_held: &mut Held,
                       seen: &mut FxHashSet<Triple>,
                       seen_held: &mut Held,
                       new_counted: &mut usize,
                       new_rels: &mut usize|
     -> anyhow::Result<()> {
        let present = if is_rel {
            g.position(&t).is_some()
        } else {
            g.try_contains(&t)?
        };
        if present || seen.contains(&t) {
            return Ok(());
        }
        // Check exact fact limits BEFORE charging or storing the candidate.
        match limits.relations {
            super::RelationRows::Bounded => {
                if is_rel {
                    *new_rels += 1;
                    if let Some(bound) = rel_bound
                        && already_rels.saturating_add(*new_rels) > bound
                    {
                        return Err(crate::InferredLimitExceeded {
                            limit: limits.max_inferred,
                            context: format!(
                                " (rule '{}' derived {} relation rows, past their bound of {bound}, four for each inferred triple of the limit)",
                                cr.body.name,
                                already_rels.saturating_add(*new_rels),
                            ),
                        }
                        .into());
                    }
                } else {
                    *new_counted += 1;
                    if already_counted.saturating_add(*new_counted) > limits.max_inferred {
                        return Err(crate::InferredLimitExceeded {
                            limit: limits.max_inferred,
                            context: format!(
                                " (rule '{}' exceeded the limit in iteration {})",
                                cr.body.name,
                                iteration + 1,
                            ),
                        }
                        .into());
                    }
                }
            }
            super::RelationRows::Counted | super::RelationRows::Exact => {
                *new_counted += 1;
                if already_counted.saturating_add(*new_counted) > limits.max_inferred {
                    return Err(crate::InferredLimitExceeded {
                        limit: limits.max_inferred,
                        context: format!(
                            " (rule '{}' exceeded the limit in iteration {})",
                            cr.body.name,
                            iteration + 1,
                        ),
                    }
                    .into());
                }
            }
        }
        // Charge `seen` hash table growth before inserting.
        let (cap, len) = (seen.capacity(), seen.len());
        if len == cap {
            let next = table_bytes(table_grown(cap, len, 1), TRIPLE);
            seen_held.try_grow(next).map_err(memory)?;
            seen.reserve(1);
            seen_held.shrink(table_bytes(cap, TRIPLE) + next);
            let new_cap = seen.capacity();
            seen_held
                .grow(table_bytes(new_cap, TRIPLE))
                .map_err(memory)?;
        }
        seen.insert(t);
        // Charge `out` buffer growth before pushing.
        let ocap = out.capacity();
        if out.len() == ocap {
            let next = (ocap * 2).max(64);
            out_held.try_grow(next * TRIPLE).map_err(memory)?;
            out.reserve_exact(next - out.len());
            out_held.shrink(ocap * TRIPLE);
            let spare = out.capacity() - next;
            if spare > 0 {
                out_held.grow(spare * TRIPLE).map_err(memory)?;
            }
        }
        out.push(t);
        Ok(())
    };

    let val = |s: Slot, b: &[u64]| -> u64 {
        match s {
            Slot::Const(c) => c,
            Slot::Var(v) => b[v],
            Slot::Any => 0,
        }
    };

    let semi_oblivious = limits.chase_mode == ChaseMode::SemiOblivious;
    let keyed_nulls = semi_oblivious || terms.has_analysis();
    let has_list_head = cr.heads.iter().any(|h| matches!(h, ChaseHead::Action(..)));

    for (fi, f) in frontiers.iter().enumerate() {
        if (fi & 0xFF) == 0 && limits.stopped() {
            if let Some(base) = g.base() {
                base.add_scans(list_memo.scans);
            }
            return Err(limits.stop_error());
        }
        // In semi-oblivious mode, a `(rule_id, frontier_tuple)` that already fired in an
        // earlier round already emitted all of its head atoms using its deterministic nulls,
        // unless the rule has a list-mapping head action whose RDF list may have gained new
        // members in a later round (in which case we reuse the same deterministic nulls and
        // re-evaluate the list action).
        if semi_oblivious && !has_list_head && terms.find_chase_null(cr.rule_id, 0, f).is_some() {
            continue;
        }
        for (&v, &x) in cr.frontier.iter().zip(f.iter()) {
            b[v] = x;
        }
        for (ei, &ev) in cr.exists.iter().enumerate() {
            let null_id = if keyed_nulls {
                terms.try_chase_null(cr.rule_id, ei, f).map_err(memory)?
            } else {
                terms.try_fresh_bnode().map_err(memory)?
            };
            b[ev] = null_id;
        }
        for head in &cr.heads {
            match head {
                ChaseHead::Triple([s, p, o]) => {
                    let t = [val(*s, &b), val(*p, &b), val(*o, &b)];
                    push_triple(
                        t,
                        false,
                        g,
                        &mut out,
                        &mut out_held,
                        &mut seen,
                        &mut seen_held,
                        &mut new_counted,
                        &mut new_rels,
                    )?;
                }
                ChaseHead::Rel0 { key } => {
                    push_triple(
                        [NIL, *key, NIL],
                        true,
                        g,
                        &mut out,
                        &mut out_held,
                        &mut seen,
                        &mut seen_held,
                        &mut new_counted,
                        &mut new_rels,
                    )?;
                }
                ChaseHead::Rel1 { key, a0 } => {
                    push_triple(
                        [val(*a0, &b), *key, NIL],
                        true,
                        g,
                        &mut out,
                        &mut out_held,
                        &mut seen,
                        &mut seen_held,
                        &mut new_counted,
                        &mut new_rels,
                    )?;
                }
                ChaseHead::Rel2 { key, a0, a1 } => {
                    push_triple(
                        [val(*a0, &b), *key, val(*a1, &b)],
                        true,
                        g,
                        &mut out,
                        &mut out_held,
                        &mut seen,
                        &mut seen_held,
                        &mut new_counted,
                        &mut new_rels,
                    )?;
                }
                ChaseHead::RelN { key, a0, tail } => {
                    let cols_bytes = if tail.len() > 8 {
                        tail.len().saturating_mul(size_of::<u64>())
                    } else {
                        0
                    };
                    let _cols_held =
                        Held::try_new_exact(&limits.budget, cols_bytes).map_err(memory)?;
                    let cols: SmallVec<[u64; 8]> = tail.iter().map(|&s| val(s, &b)).collect();
                    let h = terms.try_tail(*key, &cols).map_err(memory)?;
                    push_triple(
                        [val(*a0, &b), *key, h],
                        true,
                        g,
                        &mut out,
                        &mut out_held,
                        &mut seen,
                        &mut seen_held,
                        &mut new_counted,
                        &mut new_rels,
                    )?;
                }
                ChaseHead::Action(action, args) => {
                    let vals: SmallVec<[u64; 4]> = args.iter().map(|&s| val(s, &b)).collect();
                    let list_head = match action {
                        HeadAction::ListMapAsSubject => vals[0],
                        HeadAction::ListMapAsObject => vals[2],
                    };
                    if let Some(members) = g.list(
                        &mut list_memo,
                        list_head,
                        terms.rdf_first,
                        terms.rdf_rest,
                        terms.rdf_nil,
                        g.len(),
                    ) {
                        for m in members {
                            let t = match action {
                                HeadAction::ListMapAsSubject => [m, vals[1], vals[2]],
                                HeadAction::ListMapAsObject => [vals[0], vals[1], m],
                            };
                            push_triple(
                                t,
                                false,
                                g,
                                &mut out,
                                &mut out_held,
                                &mut seen,
                                &mut seen_held,
                                &mut new_counted,
                                &mut new_rels,
                            )?;
                        }
                    }
                }
            }
        }
    }

    if let Some(base) = g.base() {
        base.add_scans(list_memo.scans);
    }
    drop(b);
    drop(b_held);
    drop(seen);
    drop(seen_held);
    drop(frontiers_held);

    if limits.stopped() {
        return Err(limits.stop_error());
    }
    if out.is_empty() {
        return Ok(0);
    }

    let before = g.len();
    g.merge(vec![out], out_held)
        .map_err(|e| match BudgetFailure::from_anyhow(&e) {
            Some(m) => memory(m),
            None => e,
        })?;

    if limits.counted_since(g, base_len) > limits.max_inferred {
        return Err(crate::InferredLimitExceeded {
            limit: limits.max_inferred,
            context: format!(
                " (rule '{}' exceeded the limit in iteration {})",
                cr.body.name,
                iteration + 1
            ),
        }
        .into());
    }
    if let Some(bound) = limits.relation_row_bound(g) {
        let relation_rows = g.relation_rows(base_len);
        if relation_rows > bound {
            return Err(crate::InferredLimitExceeded {
                limit: limits.max_inferred,
                context: format!(
                    " (the rules derived {relation_rows} relation rows, past their bound of {bound}, four for each inferred triple of the limit)"
                ),
            }
            .into());
        }
    }
    limits.budget.check().map_err(memory)?;
    Ok(g.len() - before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::{Budget, WorkingWarnings};
    use crate::engine::frontend;
    use crate::facts::Base;
    use crate::parser::parse_rules;
    use oxrdf::{NamedNode, Term};
    use sparkles_core::store::{Store, StoreOptions};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    /// P1-6 regression: base-tier witness probe scans over excluded graphs must poll
    /// cancellation through the raw-row metering hook even when zero visible candidates
    /// are yielded.
    #[test]
    fn witness_probe_base_scan_honors_cancellation_over_excluded_graph_rows() {
        const EXCLUDED_ROWS: u64 = 3_500;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let intern = |txn: &mut sparkles_core::store::WriteTxn<'_>, iri: &str| {
            txn.intern(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                .unwrap()
        };
        let included = intern(&mut txn, "http://ex.org/g_included");
        let excluded = intern(&mut txn, "http://ex.org/g_excluded");
        let rdf_type = intern(&mut txn, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        let seed_cls = intern(&mut txn, "http://ex.org/Seed");
        let rel = intern(&mut txn, "http://ex.org/link");
        let s0 = intern(&mut txn, "http://ex.org/s0");

        // Included graph has only the trigger seed; zero visible `ex:link` triples!
        txn.insert([s0, rdf_type, seed_cls, included]).unwrap();
        // Excluded graph has thousands of `ex:link` triples matching `(None, Some(rel), Some(s0))`
        // so `Perm::Pos` sweeps the excluded rows before graph filtering and yields zero visible rows.
        for i in 0..EXCLUDED_ROWS {
            let subj = intern(&mut txn, &format!("http://ex.org/excl_s/{i}"));
            txn.insert([subj, rel, s0, excluded]).unwrap();
        }
        txn.commit().unwrap();

        let snap = store.snapshot();
        let budget = Budget::new(Some(16 << 20));
        let terms = Terms::new_in(snap.clone(), &budget).unwrap();
        let base = Arc::new(Base::new(snap, &[included]).unwrap());
        let mut g = Graph::with_base_in(base, &budget).unwrap();

        let parsed = parse_rules(
            "@prefix ex: <http://ex.org/> .
             (?w ex:link ?x) :- (?x rdf:type ex:Seed).",
        )
        .unwrap();
        let mut warnings = WorkingWarnings::new(&budget);
        let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let lowered = info.program.lower(&budget).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let seen_rows = Arc::new(AtomicU64::new(0));
        let cancel_hook = cancel.clone();
        let seen_hook = seen_rows.clone();
        set_witness_base_meter_hook(Some(Box::new(move |n| {
            let total = seen_hook.fetch_add(n, Ordering::Relaxed) + n;
            if total >= 1_024 {
                cancel_hook.store(true, Ordering::Relaxed);
            }
        })));

        let limits = Limits {
            max_iterations: 100,
            max_inferred: 100_000,
            cancel: Some(cancel),
            deadline: None,
            progress: None,
            budget: budget.clone(),
            closures: true,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: ChaseMode::Restricted,
        };
        let base_len = g.len();
        let res = run_chase_stratum(
            &mut g,
            &lowered.strata[0],
            &lowered.chase[0],
            &terms,
            &limits,
            base_len,
            0,
            Some((terms.rdf_first, terms.rdf_rest)),
        );
        set_witness_base_meter_hook(None);

        let err = res.expect_err("excluded-graph base scan must abort mid-scan on cancellation");
        assert!(
            format!("{err:#}").contains("cancelled"),
            "expected cancellation error, got {err:#}"
        );
        let seen = seen_rows.load(Ordering::Relaxed);
        assert!(
            (1_024..EXCLUDED_ROWS).contains(&seen),
            "expected cancellation strictly inside excluded-graph raw scan (1024 <= seen < {EXCLUDED_ROWS}), got seen={seen}"
        );
    }
}
