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
use crate::facts::Memo;
use crate::graph::{Graph, Triple};
use crate::ir::lower::{ChaseHead, ChaseRule, NIL};
use crate::terms::Terms;
use rayon::prelude::*;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use sparkles_core::id::{Id, Tag};
use std::cmp::Ordering as CmpOrdering;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};

type FrontierTuple = SmallVec<[u64; 4]>;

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
                work.extend(items);
                split_held.absorb(held);
                continue;
            }
        }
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

        let mut sink = |b: &[u64]| -> anyhow::Result<bool> {
            if empty_frontier {
                matched_empty = true;
                empty_matched.store(true, Ordering::Relaxed);
                return Ok(false);
            }
            let mut key: FrontierTuple = FrontierTuple::with_capacity(cr.frontier.len());
            for &v in &cr.frontier {
                key.push(b[v]);
            }
            if local_seen.contains(&key) {
                return Ok(true);
            }
            // Charge hash-table growth before inserting into `local_seen`.
            let (cap, len) = (local_seen.capacity(), local_seen.len());
            if len == cap {
                let next = table_bytes(table_grown(cap, len, 1), size_of::<FrontierTuple>());
                local_held.try_grow(next)?;
                local_seen.reserve(1);
                local_held.shrink(table_bytes(cap, size_of::<FrontierTuple>()) + next);
                let new_cap = local_seen.capacity();
                local_held.grow(table_bytes(new_cap, size_of::<FrontierTuple>()))?;
            }
            if spilled_bytes > 0 {
                local_held.try_grow(spilled_bytes)?;
            }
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
        if err.is_some() {
            abort.store(true, Ordering::Relaxed);
            return (Vec::new(), Held::new(&limits.budget), err);
        }
        if matched_empty {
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
            local_held.shrink(set_bytes);
        }
        (local_out, local_held, None)
    };

    let parts: Vec<WorkerResult> = if work.is_empty() {
        Vec::new()
    } else if work.len() == 1 {
        vec![eval_item(&work[0])]
    } else {
        work.par_iter().map(eval_item).collect()
    };
    drop(split_held);

    if limits.stopped() {
        return Err(limits.stop_error());
    }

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

    if empty_frontier {
        return if total > 0 {
            Ok((vec![FrontierTuple::new()], Held::new(&limits.budget)))
        } else {
            Ok((Vec::new(), Held::new(&limits.budget)))
        };
    }

    if total == 0 {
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
    if a == b {
        return CmpOrdering::Equal;
    }
    let la = Id(a).tag() == Tag::Local;
    let lb = Id(b).tag() == Tag::Local;
    match (la, lb) {
        (false, false) => a.cmp(&b),
        (false, true) => CmpOrdering::Less,
        (true, false) => CmpOrdering::Greater,
        (true, true) => match (terms.local_key(a), terms.local_key(b)) {
            (Some(ka), Some(kb)) => ka.cmp(kb).then_with(|| a.cmp(&b)),
            (Some(_), None) => CmpOrdering::Less,
            (None, Some(_)) => CmpOrdering::Greater,
            (None, None) => a.cmp(&b),
        },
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
    frontiers: Vec<FrontierTuple>,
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
    let check_one = |f: &FrontierTuple| -> anyhow::Result<bool> {
        if abort.load(Ordering::Relaxed) || limits.stopped() {
            return Err(limits.stop_error());
        }
        let mut probe = WitnessProbe::new(g, terms, cr, &abort, limits);
        match probe.has_witness(f) {
            Ok(yes) => Ok(yes),
            Err(e) => {
                abort.store(true, Ordering::Relaxed);
                Err(e)
            }
        }
    };

    let flags_bytes = frontiers.len().saturating_mul(size_of::<bool>());
    let flags_held = Held::try_new_exact(&limits.budget, flags_bytes).map_err(memory)?;

    let satisfied: Vec<bool> = if frontiers.len() >= 64 && rayon::current_num_threads() > 1 {
        let res: Vec<anyhow::Result<bool>> = frontiers.par_iter().map(check_one).collect();
        let mut flags = Vec::with_capacity(res.len());
        for r in res {
            flags.push(r?);
        }
        flags
    } else {
        let mut flags = Vec::with_capacity(frontiers.len());
        for f in &frontiers {
            flags.push(check_one(f)?);
        }
        flags
    };

    if limits.stopped() {
        return Err(limits.stop_error());
    }

    let spilled_bytes = if cr.frontier.len() > 4 {
        cr.frontier.len() * size_of::<u64>()
    } else {
        0
    };
    let mut kept = Vec::new();
    let keep_count = satisfied.iter().filter(|&&yes| !yes).count();
    let kept_bytes = keep_count.saturating_mul(size_of::<FrontierTuple>());
    let old_cap_bytes = frontiers
        .capacity()
        .saturating_mul(size_of::<FrontierTuple>());
    frontiers_held.try_grow(kept_bytes).map_err(memory)?;
    kept.reserve_exact(keep_count);
    let mut dropped = 0usize;
    for (f, yes) in frontiers.into_iter().zip(satisfied) {
        if !yes {
            kept.push(f);
        } else {
            dropped += 1;
        }
    }
    drop(flags_held);
    frontiers_held.shrink(
        old_cap_bytes
            .saturating_add(dropped.saturating_mul(spilled_bytes))
            .min(frontiers_held.bytes()),
    );
    Ok(kept)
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
    fn unify_slot(s: Slot, v: u64, b: &mut [u64], newly: &mut SmallVec<[usize; 8]>) -> bool {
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
        let mut b: SmallVec<[u64; 16]> = smallvec::smallvec![0u64; self.cr.body.nvars];
        for (&v, &val) in self.cr.frontier.iter().zip(frontier.iter()) {
            b[v] = val;
        }
        for comp in &self.cr.witness_components {
            if self.poll_stop() {
                return Err(self.limits.stop_error());
            }
            let ok = self.satisfies_component(&comp.atoms, 0, &mut b);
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

    fn satisfies_component(&mut self, atoms: &[usize], idx: usize, b: &mut [u64]) -> bool {
        if self.poll_stop() {
            return false;
        }
        if idx == atoms.len() {
            return true;
        }
        let head = &self.cr.heads[atoms[idx]];
        match head {
            ChaseHead::Rel0 { key } => {
                if self.g.position(&[NIL, *key, NIL]).is_some() {
                    self.satisfies_component(atoms, idx + 1, b)
                } else {
                    false
                }
            }
            ChaseHead::Rel1 { key, a0 } => {
                if let Some(sv) = Self::opt(*a0, b) {
                    if self.g.position(&[sv, *key, NIL]).is_some() {
                        self.satisfies_component(atoms, idx + 1, b)
                    } else {
                        false
                    }
                } else {
                    let cands = self.g.cands(None, Some(*key), Some(NIL), 0, self.g.len());
                    let mut found = false;
                    cands.try_each(|row| {
                        if self.poll_stop() {
                            return false;
                        }
                        if self.has_dead && !self.g.alive(row) {
                            return true;
                        }
                        let t = self.g.triple(row);
                        if t[1] != *key || t[2] != NIL {
                            return true;
                        }
                        let mut newly = SmallVec::<[usize; 8]>::new();
                        if Self::unify_slot(*a0, t[0], b, &mut newly)
                            && self.satisfies_component(atoms, idx + 1, b)
                        {
                            found = true;
                        }
                        for &v in &newly {
                            b[v] = 0;
                        }
                        !found && !self.stopped
                    });
                    found
                }
            }
            ChaseHead::Rel2 { key, a0, a1 } => {
                let (s, o) = (Self::opt(*a0, b), Self::opt(*a1, b));
                if let (Some(sv), Some(ov)) = (s, o) {
                    if self.g.position(&[sv, *key, ov]).is_some() {
                        self.satisfies_component(atoms, idx + 1, b)
                    } else {
                        false
                    }
                } else {
                    let cands = self.g.cands(s, Some(*key), o, 0, self.g.len());
                    let mut found = false;
                    cands.try_each(|row| {
                        if self.poll_stop() {
                            return false;
                        }
                        if self.has_dead && !self.g.alive(row) {
                            return true;
                        }
                        let t = self.g.triple(row);
                        if t[1] != *key {
                            return true;
                        }
                        let mut newly = SmallVec::<[usize; 8]>::new();
                        let ok = Self::unify_slot(*a0, t[0], b, &mut newly)
                            && Self::unify_slot(*a1, t[2], b, &mut newly);
                        if ok && self.satisfies_component(atoms, idx + 1, b) {
                            found = true;
                        }
                        for &v in &newly {
                            b[v] = 0;
                        }
                        !found && !self.stopped
                    });
                    found
                }
            }
            ChaseHead::RelN { key, a0, tail } => {
                let tail_bound = tail.iter().all(|&s| Self::opt(s, b).is_some());
                if tail_bound {
                    let cols: SmallVec<[u64; 8]> =
                        tail.iter().map(|&s| Self::opt(s, b).unwrap()).collect();
                    let Some(h) = self.terms.find_tail(*key, &cols) else {
                        return false;
                    };
                    if let Some(sv) = Self::opt(*a0, b) {
                        if self.g.position(&[sv, *key, h]).is_some() {
                            self.satisfies_component(atoms, idx + 1, b)
                        } else {
                            false
                        }
                    } else {
                        let cands = self.g.cands(None, Some(*key), Some(h), 0, self.g.len());
                        let mut found = false;
                        cands.try_each(|row| {
                            if self.poll_stop() {
                                return false;
                            }
                            if self.has_dead && !self.g.alive(row) {
                                return true;
                            }
                            let t = self.g.triple(row);
                            if t[1] != *key || t[2] != h {
                                return true;
                            }
                            let mut newly = SmallVec::<[usize; 8]>::new();
                            if Self::unify_slot(*a0, t[0], b, &mut newly)
                                && self.satisfies_component(atoms, idx + 1, b)
                            {
                                found = true;
                            }
                            for &v in &newly {
                                b[v] = 0;
                            }
                            !found && !self.stopped
                        });
                        found
                    }
                } else {
                    let s = Self::opt(*a0, b);
                    let cands = self.g.cands(s, Some(*key), None, 0, self.g.len());
                    let mut found = false;
                    cands.try_each(|row| {
                        if self.poll_stop() {
                            return false;
                        }
                        if self.has_dead && !self.g.alive(row) {
                            return true;
                        }
                        let t = self.g.triple(row);
                        if t[1] != *key {
                            return true;
                        }
                        let Some((k2, cols)) = self.terms.tail(t[2]) else {
                            return true;
                        };
                        if k2 != *key {
                            return true;
                        }
                        let mut newly = SmallVec::<[usize; 8]>::new();
                        let mut ok = Self::unify_slot(*a0, t[0], b, &mut newly);
                        if ok {
                            let mut count = 0usize;
                            for (slot, val) in tail.iter().zip(cols) {
                                count += 1;
                                if !Self::unify_slot(*slot, val, b, &mut newly) {
                                    ok = false;
                                    break;
                                }
                            }
                            if count != tail.len() {
                                ok = false;
                            }
                        }
                        if ok && self.satisfies_component(atoms, idx + 1, b) {
                            found = true;
                        }
                        for &v in &newly {
                            b[v] = 0;
                        }
                        !found && !self.stopped
                    });
                    found
                }
            }
            ChaseHead::Triple([sa, pa, oa]) => {
                let (s, p, o) = (Self::opt(*sa, b), Self::opt(*pa, b), Self::opt(*oa, b));
                if let (Some(sv), Some(pv), Some(ov)) = (s, p, o) {
                    match self.g.try_contains(&[sv, pv, ov]) {
                        Ok(true) => return self.satisfies_component(atoms, idx + 1, b),
                        Ok(false) => return false,
                        Err(e) => {
                            self.err.get_or_insert(e);
                            self.stopped = true;
                            return false;
                        }
                    }
                }
                // Check derived tier first (in-memory).
                let cands = self.g.cands(s, p, o, 0, self.g.len());
                let mut found = false;
                cands.try_each(|row| {
                    if self.poll_stop() {
                        return false;
                    }
                    if self.has_dead && !self.g.alive(row) {
                        return true;
                    }
                    let t = self.g.triple(row);
                    if p.is_none() && self.g.is_hidden(t[1]) {
                        return true;
                    }
                    let mut newly = SmallVec::<[usize; 8]>::new();
                    let ok = Self::unify_slot(*sa, t[0], b, &mut newly)
                        && Self::unify_slot(*pa, t[1], b, &mut newly)
                        && Self::unify_slot(*oa, t[2], b, &mut newly);
                    if ok && self.satisfies_component(atoms, idx + 1, b) {
                        found = true;
                    }
                    for &v in &newly {
                        b[v] = 0;
                    }
                    !found && !self.stopped
                });
                if found || self.stopped {
                    return found;
                }
                // Check base tier (asserted facts).
                if let Some(base) = self.g.base() {
                    let mut memo = std::mem::take(&mut self.memo);
                    let res = base.for_each_with(&mut memo, s, p, o, |t| {
                        if !self.g.base_triple_visible(&t) {
                            return true;
                        }
                        if self.poll_stop() {
                            return false;
                        }
                        let mut newly = SmallVec::<[usize; 8]>::new();
                        let ok = Self::unify_slot(*sa, t[0], b, &mut newly)
                            && Self::unify_slot(*pa, t[1], b, &mut newly)
                            && Self::unify_slot(*oa, t[2], b, &mut newly);
                        if ok && self.satisfies_component(atoms, idx + 1, b) {
                            found = true;
                        }
                        for &v in &newly {
                            b[v] = 0;
                        }
                        !found && !self.stopped
                    });
                    memo.scans += self.memo.scans;
                    self.memo = memo;
                    if let Err(e) = res {
                        self.err.get_or_insert(e);
                        self.stopped = true;
                        return false;
                    }
                }
                found
            }
            ChaseHead::Action(action, args) => {
                // All head-action variables are bound by frontier.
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
                    return self.satisfies_component(atoms, idx + 1, b);
                };
                for m in members {
                    if self.poll_stop() {
                        return false;
                    }
                    let t = match action {
                        HeadAction::ListMapAsSubject => [m, vals[1], vals[2]],
                        HeadAction::ListMapAsObject => [vals[0], vals[1], m],
                    };
                    match self.g.try_contains(&t) {
                        Ok(true) => {}
                        Ok(false) => return false,
                        Err(e) => {
                            self.err.get_or_insert(e);
                            self.stopped = true;
                            return false;
                        }
                    }
                }
                self.satisfies_component(atoms, idx + 1, b)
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

    for (fi, f) in frontiers.iter().enumerate() {
        if (fi & 0xFF) == 0 && limits.stopped() {
            if let Some(base) = g.base() {
                base.add_scans(list_memo.scans);
            }
            return Err(limits.stop_error());
        }
        // In semi-oblivious mode, a `(rule_id, frontier_tuple)` that already fired in an
        // earlier round already emitted all of its head atoms using its deterministic nulls.
        if semi_oblivious && terms.find_chase_null(cr.rule_id, 0, f).is_some() {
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
