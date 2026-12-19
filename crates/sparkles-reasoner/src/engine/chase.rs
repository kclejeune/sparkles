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
use crate::budget::{Budget, BudgetFailure, table_bytes, table_grown};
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
use std::cell::Cell;
use std::cmp::Ordering as CmpOrdering;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type FrontierTuple = SmallVec<[u64; 4]>;

const BASE_BATCH: usize = 8;

#[cfg(test)]
thread_local! {
    static PROBES: Cell<usize> = const { Cell::new(0) };
}

/// Count work across a whole phase, including the inside of a single comparison.
fn frontier_poll(limits: &Limits) -> impl Fn() -> anyhow::Result<()> {
    let ticks = Cell::new(0u8);
    move || {
        let n = ticks.get().wrapping_add(1);
        ticks.set(n);
        if n.is_multiple_of(32) && limits.stopped() {
            return Err(limits.stop_error());
        }
        Ok(())
    }
}

/// Compact in place, preserving the order that determines fresh null identities.
/// Drop discarded spills as we go so a long run of duplicates stays interruptible.
fn compact_frontiers(
    rows: &mut Vec<FrontierTuple>,
    poll: &impl Fn() -> anyhow::Result<()>,
    mut keep: impl FnMut(usize, &FrontierTuple, Option<&FrontierTuple>) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let mut written = 0usize;
    for read in 0..rows.len() {
        poll()?;
        if keep(read, &rows[read], rows[..written].last())? {
            rows.swap(written, read);
            written += 1;
        } else {
            rows[read] = FrontierTuple::new();
        }
    }
    rows.truncate(written);
    Ok(())
}

fn different_frontier(
    a: &FrontierTuple,
    b: &FrontierTuple,
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    if a.len() != b.len() {
        return Ok(true);
    }
    for (x, y) in a.iter().zip(b) {
        poll()?;
        if x != y {
            return Ok(true);
        }
    }
    Ok(false)
}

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
    let _schedule = Held::try_new_exact(
        &limits.budget,
        chase
            .len()
            .checked_mul(size_of::<Option<u32>>())
            .ok_or_else(|| limits.budget.overflow())?,
    )?;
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
                record_base: 0,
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
            // Advance past unrelated growth without charging an iteration.
            // Implicit reads and list cells can wake a rule without an atom delta.
            rule_seen[ci] = Some(de);
            if !naive
                && !implicit_fact_delta(g, &cr.body, ds, de)
                && !list_delta(g, &cr.body, ds, de, lists)
            {
                let mut relevant = false;
                for atom in &cr.body.atoms {
                    if limits.stopped() {
                        return Err(limits.stop_error());
                    }
                    if !matches!(atom.p, Slot::Const(p) if g.count_p(p, ds, de) == 0) {
                        relevant = true;
                        break;
                    }
                }
                if !relevant {
                    continue;
                }
            }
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
    let tasks = plan_iteration_with(g, body_slice, naive, ds, de, None, Some(limits), lists);
    if limits.stopped() {
        return Err(limits.stop_error());
    }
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

    let eval_chunk = |items: &[Item<'_>]| -> WorkerResult {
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
        let poll = frontier_poll(limits);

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
                poll()?;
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

        let mut err = None;
        for item in items {
            if abort.load(Ordering::Relaxed)
                || limits.stopped()
                || (empty_frontier && empty_matched.load(Ordering::Relaxed))
            {
                break;
            }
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
            err = ev.err.take();
            if err.is_some() {
                abort.store(true, Ordering::Relaxed);
                break;
            }
        }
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
            for row in local_seen.drain() {
                if let Err(e) = poll() {
                    abort.store(true, Ordering::Relaxed);
                    return (Vec::new(), Held::new(&limits.budget), Some(e));
                }
                local_out.push(row);
            }
            drop(local_seen);
            local_held.shrink(set_bytes.min(local_held.bytes()));
        }
        (local_out, local_held, None)
    };

    // Keep one set per parallel chunk, independent of how many shares
    // produce the same frontier. A worker streams matches into that set.
    let chunk = work.len().div_ceil(rayon::current_num_threads()).max(1);
    let parts_held = Held::try_new_exact(
        &limits.budget,
        work.len()
            .div_ceil(chunk)
            .checked_mul(size_of::<WorkerResult>())
            .ok_or_else(|| limits.budget.overflow())?,
    )
    .map_err(memory)?;
    let parts: Vec<WorkerResult> = if work.is_empty() {
        Vec::new()
    } else if work.len() == chunk {
        vec![eval_chunk(&work)]
    } else {
        work.par_chunks(chunk).map(eval_chunk).collect()
    };
    drop(work);
    drop(work_held);
    drop(split_held);

    consolidate_frontiers(
        parts,
        parts_held,
        cr.frontier.len(),
        terms,
        limits,
        &frontier_poll(limits),
    )
    .map_err(|e| match BudgetFailure::from_anyhow(&e) {
        Some(m) => memory(m),
        None => e,
    })
}

type WorkerResult = (Vec<FrontierTuple>, Held, Option<anyhow::Error>);

/// Workers have joined. Keep their charges until the rows move into the global
/// buffer and carry each spilled tuple's charge through sorting and deduplication.
fn consolidate_frontiers(
    mut parts: Vec<WorkerResult>,
    parts_held: Held,
    width: usize,
    terms: &Terms,
    limits: &Limits,
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(Vec<FrontierTuple>, Held)> {
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    if parts.len() == 1 {
        let (mut rows, held, err) = parts.pop().unwrap();
        if let Some(e) = err {
            return Err(e);
        }
        sort_frontiers(&mut rows, terms, &limits.budget, poll)?;
        return Ok((rows, held));
    }
    let mut total = 0usize;
    for (rows, _, err) in &mut parts {
        poll()?;
        if let Some(e) = err.take() {
            return Err(e);
        }
        total = total.saturating_add(rows.len());
    }
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    if total == 0 {
        return Ok((Vec::new(), Held::new(&limits.budget)));
    }
    if width == 0 {
        drop(parts);
        drop(parts_held);
        let h = Held::try_new_exact(&limits.budget, size_of::<FrontierTuple>())?;
        return Ok((vec![FrontierTuple::new()], h));
    }

    let spilled_bytes = if width > 4 {
        width * size_of::<u64>()
    } else {
        0
    };
    let mut held = Held::new(&limits.budget);
    held.try_grow(total.saturating_mul(size_of::<FrontierTuple>()))?;
    let mut frontiers = Vec::with_capacity(total);
    for (rows, mut h, _) in parts {
        poll()?;
        let spill = rows.len().saturating_mul(spilled_bytes);
        held.absorb(h.split(spill.min(h.bytes())));
        for row in rows {
            poll()?;
            frontiers.push(row);
        }
    }
    drop(parts_held);

    // Sort deterministically across workers, then deduplicate by raw identity.
    sort_frontiers(&mut frontiers, terms, &limits.budget, poll)?;
    let before_dedup = frontiers.len();
    compact_frontiers(&mut frontiers, poll, |_, row, prev| match prev {
        Some(prev) => different_frontier(row, prev, poll),
        None => Ok(true),
    })?;
    if limits.stopped() {
        return Err(limits.stop_error());
    }
    let dropped = before_dedup - frontiers.len();
    if dropped > 0 && spilled_bytes > 0 {
        held.shrink((dropped * spilled_bytes).min(held.bytes()));
    }
    Ok((frontiers, held))
}

struct CmpSlice<'t> {
    a: &'t [u8],
    b: &'t [u8],
    pos: usize,
}

enum CmpTask<'t> {
    Term(u64, u64),
    Slice(CmpSlice<'t>),
}

struct CmpScratch<'t> {
    stack: Vec<CmpSlice<'t>>,
    held: Held,
}

impl<'t> CmpScratch<'t> {
    fn new(budget: &Arc<Budget>) -> Self {
        Self {
            stack: Vec::new(),
            held: Held::new(budget),
        }
    }

    #[inline]
    fn push(&mut self, slice: CmpSlice<'t>) -> Result<(), BudgetFailure> {
        if self.stack.len() == self.stack.capacity() {
            reserve_vec_charged(&mut self.stack, &mut self.held, 1)?;
        }
        self.stack.push(slice);
        Ok(())
    }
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

/// A literal or rule label can have an arbitrarily long common prefix.
fn cmp_bytes(
    a: &[u8],
    b: &[u8],
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<CmpOrdering> {
    for (x, y) in a.iter().zip(b) {
        poll()?;
        let ord = x.cmp(y);
        if ord != CmpOrdering::Equal {
            return Ok(ord);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

/// Canonical, thread-count-independent comparator over term IDs using an explicit
/// iterative continuation stack charged to `Budget` via `scratch` (no arbitrary
/// recursion depth cutoff and no unbudgeted heap spills). Terms form an append-only
/// DAG, so every nested local reference has a strictly smaller local payload and
/// termination is guaranteed.
fn cmp_term_id<'t>(
    terms: &'t Terms,
    a: u64,
    b: u64,
    scratch: &mut CmpScratch<'t>,
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<CmpOrdering> {
    if a == b {
        return Ok(CmpOrdering::Equal);
    }
    let la = Id(a).tag() == Tag::Local;
    let lb = Id(b).tag() == Tag::Local;
    match (la, lb) {
        (false, false) => return Ok(a.cmp(&b)),
        (false, true) => return Ok(CmpOrdering::Less),
        (true, false) => return Ok(CmpOrdering::Greater),
        (true, true) => {}
    }

    let kind_of = |k: &[u8]| -> u8 {
        if k.starts_with(SKOLEM_BNODE) {
            0
        } else if k.starts_with(CHASE_NULL) {
            1
        } else {
            2
        }
    };

    scratch.stack.clear();
    let mut current = CmpTask::Term(a, b);

    'outer: loop {
        poll()?;
        match current {
            CmpTask::Term(x, y) => {
                if x != y {
                    let lx = Id(x).tag() == Tag::Local;
                    let ly = Id(y).tag() == Tag::Local;
                    match (lx, ly) {
                        (false, false) => return Ok(x.cmp(&y)),
                        (false, true) => return Ok(CmpOrdering::Less),
                        (true, false) => return Ok(CmpOrdering::Greater),
                        (true, true) => {}
                    }
                    let tx = terms.local_ref(x);
                    let ty = terms.local_ref(y);
                    let rank_ord = local_rank(tx).cmp(&local_rank(ty));
                    if rank_ord != CmpOrdering::Equal {
                        return Ok(rank_ord);
                    }
                    match (tx, ty) {
                        (Some(LocalTerm::Key(kx)), Some(LocalTerm::Key(ky)))
                        | (Some(LocalTerm::RuleBNode(kx)), Some(LocalTerm::RuleBNode(ky))) => {
                            let ord = cmp_bytes(kx, ky, poll)?;
                            if ord != CmpOrdering::Equal {
                                return Ok(ord);
                            }
                        }
                        (Some(LocalTerm::KeyedBNode(kx)), Some(LocalTerm::KeyedBNode(ky))) => {
                            let (kind_x, kind_y) = (kind_of(kx), kind_of(ky));
                            if kind_x != kind_y {
                                return Ok(kind_x.cmp(&kind_y));
                            }
                            match kind_x {
                                0 => {
                                    current = CmpTask::Slice(CmpSlice {
                                        a: &kx[SKOLEM_BNODE.len()..],
                                        b: &ky[SKOLEM_BNODE.len()..],
                                        pos: 0,
                                    });
                                    continue 'outer;
                                }
                                1 => {
                                    let rx = &kx[CHASE_NULL.len()..];
                                    let ry = &ky[CHASE_NULL.len()..];
                                    if rx.len() >= 16 && ry.len() >= 16 {
                                        let rule_x =
                                            u64::from_le_bytes(rx[0..8].try_into().unwrap());
                                        let rule_y =
                                            u64::from_le_bytes(ry[0..8].try_into().unwrap());
                                        let ex_x =
                                            u64::from_le_bytes(rx[8..16].try_into().unwrap());
                                        let ex_y =
                                            u64::from_le_bytes(ry[8..16].try_into().unwrap());
                                        let hdr_ord = (rule_x, ex_x).cmp(&(rule_y, ex_y));
                                        if hdr_ord != CmpOrdering::Equal {
                                            return Ok(hdr_ord);
                                        }
                                        current = CmpTask::Slice(CmpSlice {
                                            a: &rx[16..],
                                            b: &ry[16..],
                                            pos: 0,
                                        });
                                        continue 'outer;
                                    }
                                    let ord = cmp_bytes(kx, ky, poll)?;
                                    if ord != CmpOrdering::Equal {
                                        return Ok(ord);
                                    }
                                }
                                _ => {
                                    let ord = cmp_bytes(kx, ky, poll)?;
                                    if ord != CmpOrdering::Equal {
                                        return Ok(ord);
                                    }
                                }
                            }
                        }
                        (Some(LocalTerm::Tail(kx)), Some(LocalTerm::Tail(ky))) => {
                            if let (Some(rx), Some(ry)) =
                                (kx.strip_prefix(TAIL), ky.strip_prefix(TAIL))
                                && rx.len() >= 8
                                && ry.len() >= 8
                            {
                                current = CmpTask::Slice(CmpSlice {
                                    a: rx,
                                    b: ry,
                                    pos: 0,
                                });
                                continue 'outer;
                            }
                            let ord = cmp_bytes(kx, ky, poll)?;
                            if ord != CmpOrdering::Equal {
                                return Ok(ord);
                            }
                        }
                        _ => return Ok(x.cmp(&y)),
                    }
                }
            }
            CmpTask::Slice(CmpSlice {
                a: sa,
                b: sb,
                mut pos,
            }) => {
                let (wa, ta) = sa.as_chunks::<8>();
                let (wb, tb) = sb.as_chunks::<8>();
                let min_len = wa.len().min(wb.len());
                while pos < min_len {
                    poll()?;
                    let xa = u64::from_le_bytes(wa[pos]);
                    let xb = u64::from_le_bytes(wb[pos]);
                    pos += 1;
                    if xa != xb {
                        if pos < wa.len() || pos < wb.len() || !ta.is_empty() || !tb.is_empty() {
                            scratch.push(CmpSlice { a: sa, b: sb, pos })?;
                        }
                        current = CmpTask::Term(xa, xb);
                        continue 'outer;
                    }
                }
                let ord = wa.len().cmp(&wb.len()).then_with(|| ta.cmp(tb));
                if ord != CmpOrdering::Equal {
                    return Ok(ord);
                }
            }
        }
        match scratch.stack.pop() {
            Some(next) => current = CmpTask::Slice(next),
            None => return Ok(CmpOrdering::Equal),
        }
    }
}

#[inline]
fn cmp_frontier<'t>(
    terms: &'t Terms,
    a: &[u64],
    b: &[u64],
    scratch: &mut CmpScratch<'t>,
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<CmpOrdering> {
    for (&x, &y) in a.iter().zip(b.iter()) {
        poll()?;
        let ord = cmp_term_id(terms, x, y, scratch, poll)?;
        if ord != CmpOrdering::Equal {
            return Ok(ord);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

/// Sort `frontiers` in place using [`cmp_frontier`] and a reusable, budget-charged
/// [`CmpScratch`]. Releases the scratch `Held` immediately when sorting finishes or
/// fails on budget admission.
fn sort_frontiers(
    frontiers: &mut [FrontierTuple],
    terms: &Terms,
    budget: &Arc<Budget>,
    poll: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut scratch = CmpScratch::new(budget);
    sparkles_budget::sort_checked_by(frontiers, poll, |a, b| {
        cmp_frontier(terms, a, b, &mut scratch, poll)
    })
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
    // The snapshot cannot change until emission. Components that share no
    // variable with the body have the same answer for every frontier.
    let shared = frontiers.len() > 1 && cr.witness_components.iter().any(|c| c.independent);
    if shared {
        let mut probe = WitnessProbe::new(g, terms, cr, &abort, limits);
        if probe.check_components(&[], Some(true)).map_err(
            |e| match BudgetFailure::from_anyhow(&e) {
                Some(m) => memory(m),
                None => e,
            },
        )? == ProbeOutcome::Unsatisfied
        {
            return Ok(frontiers);
        }
    }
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
                if abort.load(Ordering::Acquire) {
                    return;
                }
                if limits.stopped() {
                    {
                        let mut guard = first_err.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(limits.stop_error());
                        }
                    }
                    abort.store(true, Ordering::Release);
                    return;
                }
                let mut probe = WitnessProbe::new(g, terms, cr, &abort, limits);
                match probe.check_components(f, shared.then_some(false)) {
                    Ok(ProbeOutcome::Satisfied) => *slot = 1,
                    Ok(ProbeOutcome::Unsatisfied) => *slot = 0,
                    Ok(ProbeOutcome::PeerAborted) => {}
                    Err(e) => {
                        {
                            let mut guard = first_err.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(e);
                            }
                        }
                        abort.store(true, Ordering::Release);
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
            match probe
                .check_components(f, shared.then_some(false))
                .map_err(|e| match BudgetFailure::from_anyhow(&e) {
                    Some(m) => memory(m),
                    None => e,
                })? {
                ProbeOutcome::Satisfied => *slot = 1,
                ProbeOutcome::Unsatisfied => *slot = 0,
                ProbeOutcome::PeerAborted => return Err(limits.stop_error()),
            }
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
    compact_frontiers(&mut frontiers, &frontier_poll(limits), |i, _, _| {
        Ok(satisfied[i] == 0)
    })?;
    if limits.stopped() {
        return Err(limits.stop_error());
    }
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
    fn new(idx: usize, cursor_extra_bytes: usize, iter: FrameIter<'_>) -> ProbeFrame<'_> {
        debug_assert_eq!(
            cursor_extra_bytes,
            match &iter {
                FrameIter::Rel1 { cursor, .. }
                | FrameIter::Rel2 { cursor, .. }
                | FrameIter::RelNTailBound { cursor, .. }
                | FrameIter::RelNScan { cursor, .. } => cursor.spilled_bytes(),
                FrameIter::Triple { derived, .. } => {
                    derived.as_ref().map_or(0, CandsCursor::spilled_bytes)
                }
            }
        );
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Satisfied,
    Unsatisfied,
    /// A peer worker already published an error and aborted the parallel witness batch.
    PeerAborted,
}

#[derive(Debug)]
struct PeerAbortError;

impl std::fmt::Display for PeerAbortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("witness probe aborted by peer worker")
    }
}

impl std::error::Error for PeerAbortError {}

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
    if let Err(e) = reserve_vec_charged(stack, held, 1) {
        drop(frame);
        if extra > 0 {
            held.shrink(extra.min(held.bytes()));
        }
        return Err(e);
    }
    stack.push(frame);
    Ok(())
}

#[inline(always)]
fn push_newly_charged(
    newly: &mut SmallVec<[usize; 4]>,
    newly_extra_bytes: &mut usize,
    held: &mut Held,
    x: usize,
) -> Result<(), BudgetFailure> {
    if newly.len() == newly.capacity() {
        let old_bytes = *newly_extra_bytes;
        let next = newly.capacity().saturating_mul(2).max(8);
        let next_bytes = next
            .checked_mul(size_of::<usize>())
            .ok_or_else(|| BudgetFailure::parent(sparkles_budget::ParentRefused::Overflow))?;
        held.try_grow(next_bytes)?;
        newly.reserve_exact(next - newly.len());
        if old_bytes > 0 {
            held.shrink(old_bytes.min(held.bytes()));
        }
        let actual = newly.capacity().saturating_mul(size_of::<usize>());
        *newly_extra_bytes = next_bytes;
        if actual > next_bytes {
            held.grow(actual - next_bytes)?;
            *newly_extra_bytes = actual;
        }
    }
    newly.push(x);
    Ok(())
}

#[inline(always)]
fn clear_newly(
    newly: &mut SmallVec<[usize; 4]>,
    newly_extra_bytes: &mut usize,
    b: &mut [u64],
    held: &mut Held,
) {
    for &v in newly.iter() {
        b[v] = 0;
    }
    if *newly_extra_bytes > 0 {
        *newly = SmallVec::new();
        held.shrink((*newly_extra_bytes).min(held.bytes()));
        *newly_extra_bytes = 0;
    } else {
        newly.clear();
    }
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
    peer_aborted: bool,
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
            peer_aborted: false,
            err: None,
        }
    }

    #[inline(always)]
    fn poll_stop(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(32) {
            if self.limits.stopped() {
                self.stopped = true;
                return true;
            }
            if self.abort.load(Ordering::Acquire) {
                self.stopped = true;
                self.peer_aborted = true;
                return true;
            }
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
    fn unify_slot(
        s: Slot,
        v: u64,
        b: &mut [u64],
        newly: &mut SmallVec<[usize; 4]>,
        newly_extra_bytes: &mut usize,
        held: &mut Held,
    ) -> Result<bool, BudgetFailure> {
        match s {
            Slot::Const(c) => Ok(c == v),
            Slot::Any => Ok(true),
            Slot::Var(x) => {
                if b[x] == 0 {
                    push_newly_charged(newly, newly_extra_bytes, held, x)?;
                    b[x] = v;
                    Ok(true)
                } else {
                    Ok(b[x] == v)
                }
            }
        }
    }

    #[cfg(test)]
    fn has_witness(&mut self, frontier: &[u64]) -> anyhow::Result<ProbeOutcome> {
        self.check_components(frontier, None)
    }

    fn check_components(
        &mut self,
        frontier: &[u64],
        independent: Option<bool>,
    ) -> anyhow::Result<ProbeOutcome> {
        let b_bytes = if self.cr.body.nvars > 16 {
            self.cr.body.nvars.saturating_mul(size_of::<u64>())
        } else {
            0
        };
        let _b_held = Held::try_new_exact(&self.limits.budget, b_bytes)?;
        let mut b: SmallVec<[u64; 16]> = smallvec::smallvec![0u64; self.cr.body.nvars];
        for (&v, &val) in self.cr.frontier.iter().zip(frontier.iter()) {
            if self.poll_stop() {
                return if self.peer_aborted {
                    Ok(ProbeOutcome::PeerAborted)
                } else {
                    Err(self.limits.stop_error())
                };
            }
            b[v] = val;
        }
        for comp in &self.cr.witness_components {
            if self.poll_stop() {
                return if self.peer_aborted {
                    Ok(ProbeOutcome::PeerAborted)
                } else {
                    Err(self.limits.stop_error())
                };
            }
            if independent.is_some_and(|want| want != comp.independent) {
                continue;
            }
            #[cfg(test)]
            PROBES.with(|p| p.set(p.get() + 1));
            let ok = self.satisfies_component(&comp.atoms, &mut b);
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            if self.stopped {
                return if self.peer_aborted {
                    Ok(ProbeOutcome::PeerAborted)
                } else {
                    Err(self.limits.stop_error())
                };
            }
            if !ok {
                return Ok(ProbeOutcome::Unsatisfied);
            }
        }
        Ok(ProbeOutcome::Satisfied)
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
            clear_newly(
                &mut top.newly,
                &mut top.newly_extra_bytes,
                b,
                &mut stack_held,
            );

            let head = &self.cr.heads[atoms[top.idx]];
            match self.advance_frame(top, head, b, &mut stack_held) {
                AdvanceOutcome::Bound => {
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

    fn cands_cursor_charged(
        &mut self,
        s: Option<u64>,
        p: Option<u64>,
        o: Option<u64>,
        stack_held: &mut Held,
    ) -> Option<(CandsCursor<'a>, usize)> {
        match self
            .g
            .try_cands_charged(s, p, o, 0, self.g.len(), stack_held)
        {
            Ok((cands, extra)) => Some((cands.into_cursor(), extra)),
            Err(e) => {
                self.err.get_or_insert(e.into());
                self.stopped = true;
                None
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
                    let Some((cursor, cursor_extra)) =
                        self.cands_cursor_charged(None, Some(*key), Some(NIL), stack_held)
                    else {
                        return EnterOutcome::Failed;
                    };
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            cursor_extra,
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
                    let Some((cursor, cursor_extra)) =
                        self.cands_cursor_charged(s, Some(*key), o, stack_held)
                    else {
                        return EnterOutcome::Failed;
                    };
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            cursor_extra,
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
                let mut tail_bound = true;
                for &slot in tail {
                    if self.poll_stop() {
                        return EnterOutcome::Failed;
                    }
                    if Self::opt(slot, b).is_none() {
                        tail_bound = false;
                        break;
                    }
                }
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
                    let mut cols = SmallVec::<[u64; 8]>::with_capacity(tail.len());
                    for &slot in tail {
                        if self.poll_stop() {
                            return EnterOutcome::Failed;
                        }
                        cols.push(Self::opt(slot, b).unwrap());
                    }
                    let terms = self.terms;
                    let h = match terms.try_find_tail(*key, &cols, || self.poll_stop()) {
                        Ok(Some(h)) => h,
                        Ok(None) => return EnterOutcome::Failed,
                        Err(e) => {
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return EnterOutcome::Failed;
                        }
                    };
                    if let Some(sv) = Self::opt(*a0, b) {
                        if self.g.position(&[sv, *key, h]).is_some() {
                            EnterOutcome::Matched
                        } else {
                            EnterOutcome::Failed
                        }
                    } else {
                        let Some((cursor, cursor_extra)) =
                            self.cands_cursor_charged(None, Some(*key), Some(h), stack_held)
                        else {
                            return EnterOutcome::Failed;
                        };
                        self.push_frame(
                            stack,
                            stack_held,
                            ProbeFrame::new(
                                idx,
                                cursor_extra,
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
                    let Some((cursor, cursor_extra)) =
                        self.cands_cursor_charged(s, Some(*key), None, stack_held)
                    else {
                        return EnterOutcome::Failed;
                    };
                    self.push_frame(
                        stack,
                        stack_held,
                        ProbeFrame::new(
                            idx,
                            cursor_extra,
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
                let Some((cursor, cursor_extra)) = self.cands_cursor_charged(s, p, o, stack_held)
                else {
                    return EnterOutcome::Failed;
                };
                self.push_frame(
                    stack,
                    stack_held,
                    ProbeFrame::new(
                        idx,
                        cursor_extra,
                        FrameIter::Triple {
                            sa: *sa,
                            pa: *pa,
                            oa: *oa,
                            s,
                            p,
                            o,
                            derived: Some(cursor),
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
                let abort = self.abort;
                let limits = self.limits;
                let mut meter = |rows: u64| -> anyhow::Result<()> {
                    #[cfg(test)]
                    if let Some(hook) = WITNESS_BASE_METER_HOOK.lock().unwrap().as_mut() {
                        hook(rows);
                    }
                    let _ = rows;
                    if limits.stopped() {
                        return Err(limits.stop_error());
                    }
                    if abort.load(Ordering::Acquire) {
                        return Err(PeerAbortError.into());
                    }
                    Ok(())
                };
                let mut memo = std::mem::take(&mut self.memo);
                let list_res = self.g.list_metered(
                    &mut memo,
                    list_head,
                    self.terms.rdf_first,
                    self.terms.rdf_rest,
                    self.terms.rdf_nil,
                    self.g.len(),
                    &mut meter,
                );
                memo.scans += self.memo.scans;
                self.memo = memo;
                let members = match list_res {
                    Ok(Some(members)) => members,
                    Ok(None) => return EnterOutcome::Matched,
                    Err(e) => {
                        if e.is::<PeerAbortError>() {
                            self.peer_aborted = true;
                            self.stopped = true;
                        } else {
                            self.err.get_or_insert(e);
                            self.stopped = true;
                        }
                        return EnterOutcome::Failed;
                    }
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
        let unify = |s: Slot,
                     v: u64,
                     b: &mut [u64],
                     newly: &mut SmallVec<[usize; 4]>,
                     newly_extra_bytes: &mut usize,
                     held: &mut Held|
         -> Result<bool, BudgetFailure> {
            Self::unify_slot(s, v, b, newly, newly_extra_bytes, held)
        };
        let newly = &mut frame.newly;
        let newly_extra_bytes = &mut frame.newly_extra_bytes;
        let base_extra_bytes = &mut frame.base_extra_bytes;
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
                    match unify(*a0, t[0], b, newly, newly_extra_bytes, stack_held) {
                        Ok(true) => return AdvanceOutcome::Bound,
                        Ok(false) => clear_newly(newly, newly_extra_bytes, b, stack_held),
                        Err(e) => {
                            clear_newly(newly, newly_extra_bytes, b, stack_held);
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return AdvanceOutcome::Stopped;
                        }
                    }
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
                    let matched = match unify(*a0, t[0], b, newly, newly_extra_bytes, stack_held) {
                        Ok(true) => unify(*a1, t[2], b, newly, newly_extra_bytes, stack_held),
                        other => other,
                    };
                    match matched {
                        Ok(true) => return AdvanceOutcome::Bound,
                        Ok(false) => clear_newly(newly, newly_extra_bytes, b, stack_held),
                        Err(e) => {
                            clear_newly(newly, newly_extra_bytes, b, stack_held);
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return AdvanceOutcome::Stopped;
                        }
                    }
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
                    match unify(*a0, t[0], b, newly, newly_extra_bytes, stack_held) {
                        Ok(true) => return AdvanceOutcome::Bound,
                        Ok(false) => clear_newly(newly, newly_extra_bytes, b, stack_held),
                        Err(e) => {
                            clear_newly(newly, newly_extra_bytes, b, stack_held);
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return AdvanceOutcome::Stopped;
                        }
                    }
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
                    let mut ok = match unify(*a0, t[0], b, newly, newly_extra_bytes, stack_held) {
                        Ok(v) => v,
                        Err(e) => {
                            clear_newly(newly, newly_extra_bytes, b, stack_held);
                            self.err.get_or_insert(e.into());
                            self.stopped = true;
                            return AdvanceOutcome::Stopped;
                        }
                    };
                    if ok {
                        let mut count = 0usize;
                        for (slot, val) in tail.iter().zip(cols) {
                            if self.poll_stop() {
                                return AdvanceOutcome::Stopped;
                            }
                            count += 1;
                            match unify(*slot, val, b, newly, newly_extra_bytes, stack_held) {
                                Ok(true) => {}
                                Ok(false) => {
                                    ok = false;
                                    break;
                                }
                                Err(e) => {
                                    clear_newly(newly, newly_extra_bytes, b, stack_held);
                                    self.err.get_or_insert(e.into());
                                    self.stopped = true;
                                    return AdvanceOutcome::Stopped;
                                }
                            }
                        }
                        if count != tail.len() {
                            ok = false;
                        }
                    }
                    if ok {
                        return AdvanceOutcome::Bound;
                    }
                    clear_newly(newly, newly_extra_bytes, b, stack_held);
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
                        let matched =
                            match unify(*sa, t[0], b, newly, newly_extra_bytes, stack_held) {
                                Ok(true) => {
                                    match unify(*pa, t[1], b, newly, newly_extra_bytes, stack_held)
                                    {
                                        Ok(true) => unify(
                                            *oa,
                                            t[2],
                                            b,
                                            newly,
                                            newly_extra_bytes,
                                            stack_held,
                                        ),
                                        other => other,
                                    }
                                }
                                other => other,
                            };
                        match matched {
                            Ok(true) => return AdvanceOutcome::Bound,
                            Ok(false) => clear_newly(newly, newly_extra_bytes, b, stack_held),
                            Err(e) => {
                                clear_newly(newly, newly_extra_bytes, b, stack_held);
                                self.err.get_or_insert(e.into());
                                self.stopped = true;
                                return AdvanceOutcome::Stopped;
                            }
                        }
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
                    *base_extra_bytes = state_bytes;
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
                        let matched =
                            match unify(*sa, t[0], b, newly, newly_extra_bytes, stack_held) {
                                Ok(true) => {
                                    match unify(*pa, t[1], b, newly, newly_extra_bytes, stack_held)
                                    {
                                        Ok(true) => unify(
                                            *oa,
                                            t[2],
                                            b,
                                            newly,
                                            newly_extra_bytes,
                                            stack_held,
                                        ),
                                        other => other,
                                    }
                                }
                                other => other,
                            };
                        match matched {
                            Ok(true) => return AdvanceOutcome::Bound,
                            Ok(false) => clear_newly(newly, newly_extra_bytes, b, stack_held),
                            Err(e) => {
                                clear_newly(newly, newly_extra_bytes, b, stack_held);
                                self.err.get_or_insert(e.into());
                                self.stopped = true;
                                return AdvanceOutcome::Stopped;
                            }
                        }
                    }

                    let abort = self.abort;
                    let limits = self.limits;
                    let mut meter = |rows: u64| -> anyhow::Result<()> {
                        #[cfg(test)]
                        if let Some(hook) = WITNESS_BASE_METER_HOOK.lock().unwrap().as_mut() {
                            hook(rows);
                        }
                        let _ = rows;
                        if limits.stopped() {
                            return Err(limits.stop_error());
                        }
                        if abort.load(Ordering::Acquire) {
                            return Err(PeerAbortError.into());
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
                            if e.is::<PeerAbortError>() {
                                self.peer_aborted = true;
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

    let tick = frontier_poll(limits);
    let poll = |memo: &Memo| {
        tick().inspect_err(|_| {
            if let Some(base) = g.base() {
                base.add_scans(memo.scans);
            }
        })
    };
    for f in frontiers {
        poll(&list_memo)?;
        // In semi-oblivious mode, a `(rule_id, frontier_tuple)` that already fired in an
        // earlier round already emitted all of its head atoms using its deterministic nulls,
        // unless the rule has a list-mapping head action whose RDF list may have gained new
        // members in a later round (in which case we reuse the same deterministic nulls and
        // re-evaluate the list action).
        if semi_oblivious
            && !has_list_head
            && terms
                .try_find_chase_null(cr.rule_id, 0, f)
                .map_err(memory)?
                .is_some()
        {
            continue;
        }
        for (&v, &x) in cr.frontier.iter().zip(f.iter()) {
            poll(&list_memo)?;
            b[v] = x;
        }
        for (ei, &ev) in cr.exists.iter().enumerate() {
            poll(&list_memo)?;
            let null_id = if keyed_nulls {
                terms.try_chase_null(cr.rule_id, ei, f).map_err(memory)?
            } else {
                terms.try_fresh_bnode().map_err(memory)?
            };
            b[ev] = null_id;
        }
        for head in &cr.heads {
            poll(&list_memo)?;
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
                    let mut cols = SmallVec::<[u64; 8]>::with_capacity(tail.len());
                    for &s in tail {
                        poll(&list_memo)?;
                        cols.push(val(s, &b));
                    }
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
                    let mut emit_meter = |_rows: u64| -> anyhow::Result<()> {
                        if limits.stopped() {
                            return Err(limits.stop_error());
                        }
                        Ok(())
                    };
                    let list_res = g.list_metered(
                        &mut list_memo,
                        list_head,
                        terms.rdf_first,
                        terms.rdf_rest,
                        terms.rdf_nil,
                        g.len(),
                        &mut emit_meter,
                    );
                    let members = match list_res {
                        Ok(members) => members,
                        Err(e) => {
                            if let Some(base) = g.base() {
                                base.add_scans(list_memo.scans);
                            }
                            return Err(e);
                        }
                    };
                    if let Some(members) = members {
                        for m in members {
                            poll(&list_memo)?;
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
    g.append_admitted([out], out_held, || limits.stopped(), || limits.stop_error())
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
    use crate::budget::WorkingWarnings;
    use crate::engine::frontend;
    use crate::facts::Base;
    use crate::parser::parse_rules;
    use oxrdf::{NamedNode, Term};
    use rustc_hash::FxHashSet;
    use sparkles_core::store::{Store, StoreOptions};
    use std::sync::atomic::AtomicU64;

    #[test]
    fn relevant_growth_matches_full_chase_and_shares_only_snapshot_witnesses() {
        use sparkles_core::io::{RdfFormat, Source};
        let store = Store::in_memory(Default::default());
        let mut data = String::from("@prefix ex: <urn:ch:> . ex:root ex:fixed ex:known .\n");
        for i in 0..8 {
            data += &format!("ex:x{i} ex:input ex:a, ex:b, ex:c .\n");
            if i < 4 {
                data += &format!("ex:x{i} ex:link ex:known .\n");
            }
        }
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let parsed = parse_rules(
            "@prefix ex: <urn:ch:> .
            (?x ex:link ?w), (ex:root ex:fixed ?u) :- (?x ex:input ?v).
            (?x ex:derived ?z) :- (?x ex:link ?w).",
        )
        .unwrap();

        for mode in [ChaseMode::Restricted, ChaseMode::SemiOblivious] {
            let evaluate = |full: bool, cap| -> anyhow::Result<_> {
                let budget = Budget::new(Some(8 << 20));
                let mut limits = crate::witness_limits(&budget, &Default::default());
                limits.chase_mode = mode;
                limits.max_iterations = cap;
                let terms = Terms::new_in(store.snapshot(), &budget)?;
                let mut warnings = WorkingWarnings::new(&budget);
                let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
                let mut lowered = info.program.lower(&budget).unwrap();
                let rules = &mut lowered.chase[0];
                assert_eq!(rules.len(), 2);
                let base = Arc::new(Base::new(store.snapshot(), &[Id::DEFAULT_GRAPH])?);
                let mut g = Graph::with_base_in(base, &budget)?;
                let base_len = g.len();
                PROBES.set(0);
                let queued = if full {
                    for rule in rules.iter_mut() {
                        for c in &mut rule.witness_components {
                            c.independent = false;
                        }
                    }
                    let mut count = 0;
                    loop {
                        let before = g.len();
                        for cr in rules.iter() {
                            let end = g.len();
                            eval_chase_rule(
                                &mut g, cr, &terms, &limits, base_len, count, true, 0, end, None,
                            )?;
                            count += 1;
                        }
                        if g.len() == before {
                            break;
                        }
                        assert!(count < 10);
                    }
                    count
                } else {
                    run_chase_stratum(&mut g, &[], rules, &terms, &limits, base_len, 0, None)?
                };
                // Every head introduces a separate existential. Compare up
                // to fresh null renaming and check that none were conflated.
                let mut nulls = FxHashSet::default();
                let mut pairs = Vec::new();
                for [s, p, o] in g.facts() {
                    assert!(matches!(terms.term(o), Some(Term::BlankNode(_))));
                    assert!(nulls.insert(o));
                    pairs.push((s, p));
                }
                pairs.sort_unstable();
                Ok((pairs, queued, PROBES.get()))
            };
            assert!(
                evaluate(false, 1)
                    .unwrap_err()
                    .to_string()
                    .contains("fixpoint")
            );
            let (result, queued, probes) = evaluate(false, 2).unwrap();
            let (reference, full_queued, full_probes) = evaluate(true, 10).unwrap();
            assert_eq!(result, reference);
            assert_eq!((queued, full_queued), (2, 4));
            if mode == ChaseMode::Restricted {
                assert_eq!(result.len(), 16);
                assert_eq!(probes, 17);
                assert!(probes < full_probes);
            } else {
                assert_eq!(result.len(), 24);
                assert_eq!((probes, full_probes), (0, 0));
            }
            eprintln!(
                "{mode:?} scheduled/full evaluations {queued}/{full_queued}, component probes {probes}/{full_probes}"
            );
        }
    }

    static WITNESS_METER_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct MeterHookGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl MeterHookGuard {
        fn install(hook: BaseMeterHook) -> Self {
            let lock = WITNESS_METER_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set_witness_base_meter_hook(Some(hook));
            Self { _lock: lock }
        }
    }

    impl Drop for MeterHookGuard {
        fn drop(&mut self) {
            set_witness_base_meter_hook(None);
        }
    }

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
        let _hook = MeterHookGuard::install(Box::new(move |n| {
            let total = seen_hook.fetch_add(n, Ordering::Relaxed) + n;
            if total >= 1_024 {
                cancel_hook.store(true, Ordering::Relaxed);
            }
        }));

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
        drop(_hook);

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

    /// P1-2 regression: list-head witness scans (`g.list_metered`) over excluded-graph
    /// `rdf:first` rows must observe cancellation mid-scan rather than scanning with `NoMeter`.
    #[test]
    fn witness_probe_list_head_scan_honors_cancellation_over_excluded_graph_rows() {
        const EXCLUDED_ROWS: u64 = 3_500;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let intern = |txn: &mut sparkles_core::store::WriteTxn<'_>, iri: &str| {
            txn.intern(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                .unwrap()
        };
        let included_a = intern(&mut txn, "http://ex.org/g_inc_a");
        let included_b = intern(&mut txn, "http://ex.org/g_inc_b");
        let excluded = intern(&mut txn, "http://ex.org/g_excluded");
        let rdf_first = intern(&mut txn, "http://www.w3.org/1999/02/22-rdf-syntax-ns#first");
        let has_list = intern(&mut txn, "http://ex.org/hasList");
        let tag = intern(&mut txn, "http://ex.org/tag");
        let s0 = intern(&mut txn, "http://ex.org/s0");
        let list0 = intern(&mut txn, "http://ex.org/list0");
        let dummy = intern(&mut txn, "http://ex.org/dummy");

        // Two included graphs force multi-graph `Perm::Pso` lookup for `(list0, rdf:first, *)`,
        // which sweeps excluded-graph rows before graph filtering.
        txn.insert([s0, has_list, list0, included_a]).unwrap();
        txn.insert([dummy, tag, dummy, included_b]).unwrap();
        for i in 0..EXCLUDED_ROWS {
            let member = intern(&mut txn, &format!("http://ex.org/excl_m/{i}"));
            txn.insert([list0, rdf_first, member, excluded]).unwrap();
        }
        txn.commit().unwrap();

        let snap = store.snapshot();
        let budget = Budget::new(Some(16 << 20));
        let terms = Terms::new_in(snap.clone(), &budget).unwrap();
        let base = Arc::new(Base::new(snap, &[included_a, included_b]).unwrap());
        let mut g = Graph::with_base_in(base, &budget).unwrap();

        let parsed = parse_rules(
            "@prefix ex: <http://ex.org/> .
             [r_list: (?x ex:hasList ?l) -> (?x ex:witness !w) listMapAsObject(?x, ex:item, ?l)]",
        )
        .unwrap();
        let mut warnings = WorkingWarnings::new(&budget);
        let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let lowered = info.program.lower(&budget).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let seen_rows = Arc::new(AtomicU64::new(0));
        let cancel_hook = cancel.clone();
        let seen_hook = seen_rows.clone();
        let _hook = MeterHookGuard::install(Box::new(move |n| {
            let total = seen_hook.fetch_add(n, Ordering::Relaxed) + n;
            if total >= 1_024 {
                cancel_hook.store(true, Ordering::Relaxed);
            }
        }));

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
        drop(_hook);

        let err =
            res.expect_err("list-head excluded-graph scan must abort mid-scan on cancellation");
        assert!(
            format!("{err:#}").contains("cancelled"),
            "expected cancellation error, got {err:#}"
        );
        let seen = seen_rows.load(Ordering::Relaxed);
        assert!(
            (1_024..EXCLUDED_ROWS).contains(&seen),
            "expected cancellation strictly inside list-head excluded-graph scan (1024 <= seen < {EXCLUDED_ROWS}), got seen={seen}"
        );
    }

    #[test]
    fn wide_witness_tail_polls_during_bound_check_and_candidate_comparison() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let mut warnings = WorkingWarnings::new(&terms.budget());
        let parsed = parse_rules(
            "@prefix ex: <http://ex.org/> .
             .decl wide(x, a, b)
             wide(?x, ?a, ?a) :- (?x rdf:type ex:Seed).",
        )
        .unwrap();
        let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let mut lowered = info.program.lower(&terms.budget()).unwrap();
        let cr = &mut lowered.chase[0][0];
        let ChaseHead::RelN { key, tail, .. } = &mut cr.heads[0] else {
            panic!("expected a relation tail");
        };
        let key = *key;
        tail.resize(128, tail[0]);
        let mut g = Graph::default();
        let h = terms.try_tail(key, &[42; 128]).unwrap();
        g.add_batch([[42, key, h]]);
        let budget = Budget::unlimited();
        let cancel = Arc::new(AtomicBool::new(true));
        let limits = crate::witness_limits(
            &budget,
            &crate::ReasonOptions {
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
        );
        let abort = AtomicBool::new(false);
        // All slots bound forces the lookup path. An unbound first tail
        // slot forces the cursor path with one long matching candidate.
        for bound in [true, false] {
            let mut b = vec![42; cr.body.nvars];
            if !bound {
                b[cr.exists[0]] = 0;
            }
            let mut probe = WitnessProbe::new(&g, &terms, cr, &abort, &limits);
            assert!(!probe.satisfies_component(&[0], &mut b));
            assert!(probe.stopped);
            assert_eq!(probe.ticks, 32);
            assert_eq!(budget.used(), 0);
            cancel.store(false, Ordering::Relaxed);
            let mut retry = WitnessProbe::new(&g, &terms, cr, &abort, &limits);
            assert!(retry.satisfies_component(&[0], &mut b));
            assert_eq!(budget.used(), 0);
            cancel.store(true, Ordering::Relaxed);
        }

        // Let both slot passes finish, then cancel just after the 32nd
        // serialized column. Count actual writes, independent of probe ticks.
        cancel.store(false, Ordering::Relaxed);
        let written = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let count = written.clone();
        let stop = cancel.clone();
        crate::terms::TAIL_COLUMN_WRITTEN.set(Some(Box::new(move || {
            count.set(count.get() + 1);
            if count.get() == 32 {
                stop.store(true, Ordering::Relaxed);
            }
        })));
        let mut b = vec![42; cr.body.nvars];
        let baseline = terms.budget().used();
        let mut probe = WitnessProbe::new(&g, &terms, cr, &abort, &limits);
        let matched = probe.satisfies_component(&[0], &mut b);
        crate::terms::TAIL_COLUMN_WRITTEN.set(None);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!matched && probe.stopped && probe.err.is_none());
        assert!(
            (32..=64).contains(&written.get()),
            "wrote {} columns",
            written.get()
        );
        assert_eq!(terms.budget().used(), baseline);
        assert_eq!(budget.used(), 0);
        cancel.store(false, Ordering::Relaxed);
        let mut retry = WitnessProbe::new(&g, &terms, cr, &abort, &limits);
        assert!(retry.satisfies_component(&[0], &mut b));
        assert_eq!(terms.budget().used(), baseline);
        assert_eq!(budget.used(), 0);
    }

    /// P1-1 regression: wide n-ary witness unification must pre-admit `frame.newly` spill
    /// bytes BEFORE pushing the 5th bound variable (even when unification subsequently
    /// mismatches on a later column), pre-admit candidate cursor spills before allocation,
    /// and avoid unmetered heap allocations in `Terms::try_find_tail`.
    #[test]
    fn wide_nary_witness_unification_pre_admits_newly_cursor_and_tail_lookup() {
        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let intern = |txn: &mut sparkles_core::store::WriteTxn<'_>, iri: &str| {
            txn.intern(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                .unwrap()
        };
        let def = intern(&mut txn, "http://ex.org/g");
        let rdf_type = intern(&mut txn, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        let seed_cls = intern(&mut txn, "http://ex.org/Seed");
        let s0 = intern(&mut txn, "http://ex.org/s0");
        let u1 = intern(&mut txn, "http://ex.org/u1");
        let u2 = intern(&mut txn, "http://ex.org/u2");
        let u3 = intern(&mut txn, "http://ex.org/u3");
        let u4 = intern(&mut txn, "http://ex.org/u4");
        let u5 = intern(&mut txn, "http://ex.org/u5");
        let other = intern(&mut txn, "http://ex.org/other");
        let want = intern(&mut txn, "http://ex.org/want");
        let link = intern(&mut txn, "http://ex.org/link");
        txn.insert([s0, rdf_type, seed_cls, def]).unwrap();
        txn.commit().unwrap();

        let snap = store.snapshot();
        let setup_budget = Budget::new(Some(16 << 20));
        let terms = Terms::new_in(snap.clone(), &setup_budget).unwrap();
        let parsed = parse_rules(
            "@prefix ex: <http://ex.org/> .
             .decl wide(x, a, b, c, d, e, tag)
             wide(?x, ?a, ?b, ?c, ?d, ?e, ex:want) :- (?x rdf:type ex:Seed).",
        )
        .unwrap();
        let mut warnings = WorkingWarnings::new(&setup_budget);
        let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let lowered = info.program.lower(&setup_budget).unwrap();
        let cr = &lowered.chase[0][0];
        let ChaseHead::RelN { key: rel_key, .. } = cr.heads[0] else {
            panic!("expected RelN chase head");
        };

        // Insert a candidate row that binds all 5 existential vars (?a..?e) and then
        // MISMATCHES on the 7th column (`ex:other != ex:want`).
        let mut g = Graph::try_with_capacity(0, &setup_budget).unwrap();
        let tail_h = terms
            .try_tail(rel_key, &[u1.0, u2.0, u3.0, u4.0, u5.0, other.0])
            .unwrap();
        let held_row = Held::try_new_exact(&setup_budget, TRIPLE).unwrap();
        g.merge(vec![vec![[s0.0, rel_key, tail_h]]], held_row)
            .unwrap();
        assert_ne!(other.0, want.0);

        // 1. Tight probe budget: enough for the 8-slot `stack: Vec<ProbeFrame>` allocation,
        //    but strictly less than the 64-byte (`8 * size_of::<usize>()`) spill required
        //    when pushing the 5th newly bound variable into `frame.newly`.
        const INITIAL_SPILL_CAP: usize = 8;
        let stack_initial_bytes = INITIAL_SPILL_CAP * size_of::<ProbeFrame<'_>>();
        let spill_bytes = INITIAL_SPILL_CAP * size_of::<usize>();
        let tight_budget = Budget::new(Some(stack_initial_bytes + spill_bytes - 8));
        let abort = AtomicBool::new(false);
        let tight_limits = Limits {
            max_iterations: 10,
            max_inferred: 100,
            cancel: None,
            deadline: None,
            progress: None,
            budget: tight_budget.clone(),
            closures: true,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: ChaseMode::Restricted,
        };
        let mut probe = WitnessProbe::new(&g, &terms, cr, &abort, &tight_limits);
        let err = probe
            .has_witness(&[s0.0])
            .expect_err("5th variable spill must fail pre-admission BEFORE mismatching slot 6");
        drop(probe);
        assert!(
            BudgetFailure::from_anyhow(&err).is_some(),
            "expected BudgetFailure on 5th-var spill, got {err:#}"
        );
        assert_eq!(tight_budget.used(), 0, "all probe charges must be released");

        // 2. With room for the 5th-var spill, the probe mismatches on slot 6 (`ex:other != ex:want`)
        //    and releases the spill charge cleanly on rollback/pop.
        let ample_probe_budget = Budget::new(Some(stack_initial_bytes + spill_bytes + 64));
        let ample_limits = Limits {
            budget: ample_probe_budget.clone(),
            ..tight_limits
        };
        let mut probe = WitnessProbe::new(&g, &terms, cr, &abort, &ample_limits);
        let outcome = probe.has_witness(&[s0.0]).unwrap();
        assert_eq!(outcome, ProbeOutcome::Unsatisfied);
        assert_eq!(
            ample_probe_budget.used(),
            0,
            "spilled frame.newly bytes must be released on backtrack/pop"
        );

        // 3. Candidate cursor spill pre-admission: create >= 5 runs on one predicate with
        //    compaction floor protecting them so `try_cands_charged` must spill `Cands.parts`.
        let mut g_runs = Graph::try_with_capacity(0, &setup_budget).unwrap();
        for i in 0..6u64 {
            g_runs.set_compaction_floor(0);
            let h = Held::try_new_exact(&setup_budget, TRIPLE).unwrap();
            g_runs
                .merge(vec![vec![[s0.0, link.0, u1.0 + i]]], h)
                .unwrap();
        }
        let cursor_tight = Budget::new(Some(16));
        let mut cursor_held = Held::new(&cursor_tight);
        let err = g_runs
            .try_cands_charged(
                Some(s0.0),
                Some(link.0),
                None,
                0,
                g_runs.len(),
                &mut cursor_held,
            )
            .err()
            .expect("6-run Cands spill must fail pre-admission under 16-byte budget");
        let err_any: anyhow::Error = err.into();
        assert!(BudgetFailure::from_anyhow(&err_any).is_some());
        assert_eq!(cursor_held.bytes(), 0);
        drop(cursor_held);
        assert_eq!(cursor_tight.used(), 0);

        // 4. `Terms::try_find_tail`: short tails (key <= 128 bytes) allocate zero heap bytes;
        //    wide tails (key > 128 bytes) pre-admit before allocating.
        let short_cols = [u1.0; 8];
        let zero_headroom = Budget::new(Some(terms.heap_bytes()));
        terms.set_budget(&zero_headroom).unwrap();
        assert_eq!(
            terms.try_find_tail(rel_key, &short_cols, || false).unwrap(),
            None
        );
        let wide_cols = [u1.0; 20];
        let err = terms
            .try_find_tail(rel_key, &wide_cols, || false)
            .expect_err("wide tail lookup (>128B key) must fail pre-admission with zero headroom");
        let err_any: anyhow::Error = err.into();
        assert!(BudgetFailure::from_anyhow(&err_any).is_some());
        terms.set_budget(&setup_budget).unwrap();
    }

    #[test]
    fn after_workers_join_cancellation_interrupts_a_single_large_part() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = crate::witness_limits(
            &budget,
            &crate::ReasonOptions {
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
        );
        let rows: Vec<FrontierTuple> = (0..4096).rev().map(|i| smallvec::smallvec![i]).collect();
        let charge =
            Held::try_new_exact(&budget, rows.capacity() * size_of::<FrontierTuple>()).unwrap();
        let parts = vec![(rows, charge, None)];
        let parts_held = Held::try_new_exact(&budget, size_of::<WorkerResult>()).unwrap();
        let tick = frontier_poll(&limits);
        let calls = Cell::new(0);
        let result = consolidate_frontiers(parts, parts_held, 1, &terms, &limits, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 300 {
                cancel.store(true, Ordering::Relaxed);
            }
            tick()
        });
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert!((300..=332).contains(&calls.get()));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn chase_polls_inside_the_sort_nested_terms_and_duplicate_prefixes() {
        let store = Store::in_memory(StoreOptions::default());
        let terms = Terms::new(store.snapshot());
        let budget = Budget::unlimited();
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = crate::witness_limits(
            &budget,
            &crate::ReasonOptions {
                cancel: Some(cancel.clone()),
                ..Default::default()
            },
        );
        let mut a = 1;
        let mut b = 2;
        for _ in 0..512 {
            a = terms.try_skolem(&[a, 3]).unwrap();
            b = terms.try_skolem(&[b, 3]).unwrap();
        }
        let mut rows = [smallvec::smallvec![b], smallvec::smallvec![a]];
        let tick = frontier_poll(&limits);
        let calls = Cell::new(0);
        let err = sort_frontiers(&mut rows, &terms, &budget, &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 100 {
                cancel.store(true, Ordering::Relaxed);
            }
            tick()
        })
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!((100..=132).contains(&calls.get()));
        assert!(budget.peak() > 0);
        assert_eq!(budget.used(), 0);

        let long = smallvec::smallvec![1; 1024];
        let mut duplicates = vec![long; 2];
        let poll = frontier_poll(&limits);
        let err = compact_frontiers(&mut duplicates, &poll, |_, row, prev| match prev {
            None => Ok(true),
            Some(prev) => different_frontier(row, prev, &poll),
        })
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        let bytes = vec![0; 1 << 17];
        assert!(
            cmp_bytes(&bytes, &bytes, &poll)
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );

        cancel.store(false, Ordering::Relaxed);
        let limits = Limits {
            deadline: Some(std::time::Instant::now()),
            ..crate::witness_limits(&budget, &Default::default())
        };
        let mut rows: Vec<_> = (0..2048).rev().map(|i| smallvec::smallvec![i]).collect();
        let err = sort_frontiers(&mut rows, &terms, &budget, &frontier_poll(&limits)).unwrap_err();
        assert!(err.to_string().contains("deadline"));
    }

    /// P1-3 regression: `cmp_term_id` must compare nested `makeSkolem` chains beyond depth
    /// 32 without falling back to raw worker-arrival local IDs.
    #[test]
    fn cmp_term_id_orders_deep_35_stage_makeskolem_chains_deterministically() {
        const STAGES: usize = 35;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let a0 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/a",
            )))
            .unwrap();
        let b0 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/b",
            )))
            .unwrap();
        let tag = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/shared",
            )))
            .unwrap();
        txn.commit().unwrap();
        let (lo_root, hi_root) = if a0.0 < b0.0 {
            (a0.0, b0.0)
        } else {
            (b0.0, a0.0)
        };

        let budget = Budget::new(Some(16 << 20));
        let terms = Terms::new_in(store.snapshot(), &budget).unwrap();

        // Unary 35-stage chain: allocate `hi_root`'s chain FIRST so `id(lo_chain) > id(hi_chain)`!
        let mut hi_unary = hi_root;
        for _ in 0..STAGES {
            hi_unary = terms.try_skolem(&[hi_unary]).unwrap();
        }
        let mut lo_unary = lo_root;
        for _ in 0..STAGES {
            lo_unary = terms.try_skolem(&[lo_unary]).unwrap();
        }
        assert!(
            lo_unary > hi_unary,
            "local IDs must be reversed relative to root order"
        );
        let mut scratch = CmpScratch::new(&budget);
        assert_eq!(
            cmp_term_id(&terms, lo_unary, hi_unary, &mut scratch, &|| Ok(())).unwrap(),
            CmpOrdering::Less
        );
        assert_eq!(
            cmp_term_id(&terms, hi_unary, lo_unary, &mut scratch, &|| Ok(())).unwrap(),
            CmpOrdering::Greater
        );
        assert_eq!(
            scratch.stack.capacity(),
            0,
            "unary chains must stay tail-recursive with zero heap scratch"
        );

        // Multi-arg (binary) 35-stage chain exercising stack push/pop beyond 32 frames.
        let mut hi_bin = hi_root;
        for _ in 0..STAGES {
            hi_bin = terms.try_skolem(&[hi_bin, tag.0]).unwrap();
        }
        let mut lo_bin = lo_root;
        for _ in 0..STAGES {
            lo_bin = terms.try_skolem(&[lo_bin, tag.0]).unwrap();
        }
        assert!(lo_bin > hi_bin);
        assert_eq!(
            cmp_term_id(&terms, lo_bin, hi_bin, &mut scratch, &|| Ok(())).unwrap(),
            CmpOrdering::Less
        );
        assert_eq!(
            cmp_term_id(&terms, hi_bin, lo_bin, &mut scratch, &|| Ok(())).unwrap(),
            CmpOrdering::Greater
        );
        drop(scratch);
    }

    /// P1 regression (r3): `sort_frontiers` must pre-admit comparator continuation stack
    /// growth through `Budget`/`Held` on deep binary `makeSkolem` chains (>32 levels) and
    /// return `BudgetFailure` cleanly when the stack exceeds `max_memory`, releasing the
    /// scratch `Held` immediately on both failure and success.
    #[test]
    fn sort_frontiers_budgets_deep_35_stage_binary_makeskolem_stack() {
        const STAGES: usize = 35;

        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let a0 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/a",
            )))
            .unwrap();
        let b0 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/b",
            )))
            .unwrap();
        let c0 = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/c",
            )))
            .unwrap();
        let tag = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/shared",
            )))
            .unwrap();
        txn.commit().unwrap();
        let mut roots = [a0.0, b0.0, c0.0];
        roots.sort_unstable();
        let [lo_root, mid_root, hi_root] = roots;

        let setup_budget = Budget::new(Some(16 << 20));
        let terms = Terms::new_in(store.snapshot(), &setup_budget).unwrap();

        // Build 35-stage binary chains in reverse root order so raw local IDs disagree
        // with canonical order and every comparison traverses all 35 stages.
        let build_chain = |root: u64| {
            let mut cur = root;
            for _ in 0..STAGES {
                cur = terms.try_skolem(&[cur, tag.0]).unwrap();
            }
            cur
        };
        let hi_bin = build_chain(hi_root);
        let mid_bin = build_chain(mid_root);
        let lo_bin = build_chain(lo_root);
        assert!(lo_bin > mid_bin && mid_bin > hi_bin);

        // Stack grows 0 -> 8 -> 16 -> 32 -> 64 (`CmpSlice` entries). Growing 16 -> 32
        // transiently needs (16 + 32) = 48 entries; growing 32 -> 64 transiently needs
        // (32 + 64) = 96 entries. Cap `max_memory` at 48 entries so 32-entry growth
        // succeeds, while crossing 32 levels into 64 entries fails pre-admission BEFORE
        // allocating the 64-entry buffer.
        let elem = size_of::<CmpSlice<'_>>();
        let tight_limit = 48 * elem;
        let tight_budget = Budget::new(Some(tight_limit));
        let mut tight_frontiers: Vec<FrontierTuple> = vec![
            smallvec::smallvec![lo_bin],
            smallvec::smallvec![hi_bin],
            smallvec::smallvec![mid_bin],
        ];
        let (res, peak_heap) = crate::alloc_probe::peak_of(|| {
            sort_frontiers(&mut tight_frontiers, &terms, &tight_budget, &|| Ok(()))
        });
        let err = res.expect_err("35-stage binary chain comparator stack must exceed tight budget");
        assert!(
            BudgetFailure::from_anyhow(&err).is_some(),
            "expected BudgetFailure, got {err:#}"
        );
        assert_eq!(
            tight_budget.used(),
            0,
            "scratch Held must be released immediately after BudgetFailure"
        );
        assert!(
            peak_heap <= tight_limit,
            "comparator must not allocate beyond max_memory: peak_heap={peak_heap} > tight_limit={tight_limit}"
        );

        // With room for the 32 -> 64 growth peak (96 entries), sorting succeeds, orders
        // deterministically, charges the budget during sort, and releases scratch `Held`
        // immediately after sorting.
        let ample_limit = 96 * elem;
        let ample_budget = Budget::new(Some(ample_limit));
        let mut frontiers: Vec<FrontierTuple> = vec![
            smallvec::smallvec![hi_bin],
            smallvec::smallvec![lo_bin],
            smallvec::smallvec![mid_bin],
            smallvec::smallvec![hi_bin],
        ];
        sort_frontiers(&mut frontiers, &terms, &ample_budget, &|| Ok(()))
            .expect("ample budget must sort 35-stage binary makeSkolem frontiers");
        let expected: Vec<FrontierTuple> = vec![
            smallvec::smallvec![lo_bin],
            smallvec::smallvec![mid_bin],
            smallvec::smallvec![hi_bin],
            smallvec::smallvec![hi_bin],
        ];
        assert_eq!(frontiers, expected);
        assert_eq!(
            ample_budget.used(),
            0,
            "scratch Held must be released immediately after sorting"
        );
        assert!(
            ample_budget.peak() >= 64 * elem,
            "expected comparator stack peak >= {}, got {}",
            64 * elem,
            ample_budget.peak()
        );
    }

    /// P1-4 regression: on the parallel witness path, a budget or read failure must be
    /// published to `first_err` before setting `abort = true`, and peer workers observing
    /// `abort` must bail cleanly without fabricating a deadline error when `deadline: None`.
    #[test]
    fn parallel_witness_failure_never_masked_as_deadline_without_deadline() {
        let store = Store::in_memory(StoreOptions::default());
        let mut txn = store.write();
        let intern = |txn: &mut sparkles_core::store::WriteTxn<'_>, iri: &str| {
            txn.intern(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                .unwrap()
        };
        let def = intern(&mut txn, "http://ex.org/g");
        let rdf_type = intern(&mut txn, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        let seed_cls = intern(&mut txn, "http://ex.org/Seed");
        let link = intern(&mut txn, "http://ex.org/link");
        let mut seeds = Vec::with_capacity(128);
        for i in 0..128 {
            let s = intern(&mut txn, &format!("http://ex.org/s{i}"));
            txn.insert([s, rdf_type, seed_cls, def]).unwrap();
            seeds.push(s.0);
        }
        // Populate 1,200 base `ex:link` rows for `seeds[0]` so a base-tier scan crosses
        // `METER_BATCH` (32) raw rows too.
        for i in 0..1_200 {
            let o = intern(&mut txn, &format!("http://ex.org/bo{i}"));
            txn.insert([Id(seeds[0]), link, o, def]).unwrap();
        }
        txn.commit().unwrap();

        let snap = store.snapshot();
        let setup_budget = Budget::new(Some(64 << 20));
        let terms = Terms::new_in(snap.clone(), &setup_budget).unwrap();
        let base = Arc::new(Base::new(snap, &[def]).unwrap());
        let mut g = Graph::with_base_in(base, &setup_budget).unwrap();
        // Give every seed 300 derived `ex:link` rows (none matching `ex:tag ex:want`) so
        // every frontier's witness probe crosses the 32-tick `poll_stop` threshold while
        // scanning candidates.
        let mut derived_rows = Vec::with_capacity(seeds.len() * 300);
        for &s in &seeds {
            for j in 0..300u64 {
                derived_rows.push([s, link.0, 100_000 + j]);
            }
        }
        let d_held = Held::try_new_exact(&setup_budget, derived_rows.len() * TRIPLE).unwrap();
        g.merge(vec![derived_rows], d_held).unwrap();

        let parsed = parse_rules(
            "@prefix ex: <http://ex.org/> .
             (?x ex:link ?w), (?w ex:tag ex:want) :- (?x rdf:type ex:Seed).",
        )
        .unwrap();
        let mut warnings = WorkingWarnings::new(&setup_budget);
        let info = frontend::compile(&parsed, &terms, &mut warnings, false).unwrap();
        let lowered = info.program.lower(&setup_budget).unwrap();
        let cr = &lowered.chase[0][0];

        // 1. Direct unit check: a probe whose `abort` flag is already set with `deadline: None`
        //    and `cancel: None` must return `Ok(ProbeOutcome::PeerAborted)`, never a bogus
        //    deadline error (both on derived-row `poll_stop` and on base-tier `BatchMeter`).
        let pre_aborted = AtomicBool::new(true);
        let ample_limits = Limits {
            max_iterations: 10,
            max_inferred: 1000,
            cancel: None,
            deadline: None,
            progress: None,
            budget: setup_budget.clone(),
            closures: true,
            magic: None,
            sampled_planning: false,
            relations: crate::engine::RelationRows::Bounded,
            chase_mode: ChaseMode::Restricted,
        };
        let mut probe = WitnessProbe::new(&g, &terms, cr, &pre_aborted, &ample_limits);
        assert_eq!(
            probe.has_witness(&[seeds[0]]).unwrap(),
            ProbeOutcome::PeerAborted
        );

        // Also exercise the base-tier metered path with `pre_aborted = true` (zero derived
        // rows on `g_base_only`, 1,200 base rows on `seeds[0]`).
        let g_base_only = Graph::with_base_in(
            Arc::new(Base::new(store.snapshot(), &[def]).unwrap()),
            &setup_budget,
        )
        .unwrap();
        let mut base_probe =
            WitnessProbe::new(&g_base_only, &terms, cr, &pre_aborted, &ample_limits);
        assert_eq!(
            base_probe.has_witness(&[seeds[0]]).unwrap(),
            ProbeOutcome::PeerAborted
        );

        // 2. Parallel witness path (`>= 64` frontiers on 4 threads) with tight budget that
        //    allows `flags_held` (128 bytes) + 1-2 worker frames, then trips `BudgetFailure`
        //    concurrently while peer workers are scanning: must NEVER report a deadline error.
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let per_worker_stack = 8 * size_of::<ProbeFrame<'_>>();
        for round in 0..16 {
            let frontiers: Vec<FrontierTuple> =
                seeds.iter().map(|&s| smallvec::smallvec![s]).collect();
            let limit = frontiers.len() + per_worker_stack + (round % 3) * 128;
            let tight_budget = Budget::new(Some(limit));
            let limits = Limits {
                max_iterations: 10,
                max_inferred: 1000,
                cancel: None,
                deadline: None,
                progress: None,
                budget: tight_budget.clone(),
                closures: true,
                magic: None,
                sampled_planning: false,
                relations: crate::engine::RelationRows::Bounded,
                chase_mode: ChaseMode::Restricted,
            };
            let mut frontiers_held = Held::new(&tight_budget);
            let res = pool.install(|| {
                filter_unsatisfied_frontiers(
                    &g,
                    cr,
                    &terms,
                    &limits,
                    frontiers,
                    &mut frontiers_held,
                    0,
                )
            });
            let err = res.expect_err("tight parallel witness budget must fail with BudgetFailure");
            let msg = format!("{err:#}");
            assert!(
                !msg.contains("deadline"),
                "round {round}: parallel budget failure was masked as deadline error: {msg}"
            );
            assert!(
                BudgetFailure::from_anyhow(&err).is_some() || msg.contains("memory"),
                "round {round}: expected BudgetFailure, got {msg}"
            );
        }
    }
}
