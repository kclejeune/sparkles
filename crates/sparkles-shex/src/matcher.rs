//! Matching a neighbourhood against a shape's triple expression: candidates per arc from
//! the typing, per-constraint counting for flat shapes, and, for the others,
//! distributions of the arcs over their candidate constraints, each resulting count
//! vector tested for membership in the expression and charged to the partition budget.
//! Semantic actions are enumerated within a matching vector under the same budget.
//!
//! **Membership.** Every triple constraint occurs once in a shape's expression (after
//! `&include` expansion), so a count vector `c` matches the expression iff it can be
//! cut into iterations of every group. For an expression `e` with cardinality `{m,n}`,
//! the set of `j` such that `c` (restricted to `e`'s constraints) splits into `j` parts
//! that each match `e` is an interval:
//!
//! * a triple constraint with `k` arcs: `{ j : j·m ≤ k ≤ j·n }`;
//! * a group: its body's iteration counts `B` are the intersection of the children's
//!   intervals for EachOf (every iteration takes a part of each child) and their sum for
//!   OneOf (every iteration takes one branch); then `{ j : [j·m, j·n] ∩ B ≠ ∅ }`.
//!
//! The vector matches iff the root's interval holds 1. Why this is exact: the children
//! of a group have disjoint constraints, so how one child's arcs are cut into
//! iterations never constrains another's; `j` iterations of an EachOf exist iff every
//! child splits into `j` parts, and of a OneOf iff the branches' part counts add up to
//! `j`. Parts are bags, so `I` body iterations group into `j` iterations of `{m,n}`
//! iff `j·m ≤ I ≤ j·n`. Sums and intersections of integer intervals are intervals, so
//! nothing is lost by keeping only the bounds. The cost is linear in the expression
//! whatever the counts (`(a|b){2}` matches `{a, b}` because the two iterations take
//! different branches); a brute-force enumeration of the partitions the definition
//! describes is the property test's oracle. Bag derivatives by `k` copies of a symbol
//! would compute the same, but they copy group bodies when the copies spread over
//! iterations.
//!
//! **Three-valued reads.** During discovery the typing is unknown. An arc whose value
//! may satisfy a constraint may be assigned to it; an EXTRA arc that satisfies nothing
//! for sure may also stay unmatched. The result is `False` when no choice matches
//! (whatever the unknown values turn out to be), `Unknown` when one does and some read
//! was unknown, and `True` only when every read was known.

use crate::ast::SemAct;
use crate::ir::{Dir, ShapeClass, ShapeIr, TcId, Te, TeId, Tri};
use crate::neigh::Neigh;
use crate::semact::ActCtx;
use crate::typing::Limits;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use sparkles_core::id::Id;
use sparkles_core::sparql::output::{OutputBudget, OutputReservation};
use sparkles_core::{Budget as Exceeded, BudgetKind};

/// The partitions one match may still try ([`crate::ValidateOptions::max_partitions`]).
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// `None`: unlimited
    pub limit: Option<u64>,
    pub used: u64,
}

impl Budget {
    pub fn new(limit: Option<u64>) -> Budget {
        Budget { limit, used: 0 }
    }

    /// Check whether `n` more partitions would fit without modifying [`Budget::used`].
    fn check_charge(&self, n: u64) -> sparkles_core::Result<()> {
        let next = self.used.saturating_add(n);
        match self.limit {
            Some(limit) if next > limit => Err(sparkles_core::Error::BudgetExceeded(Exceeded {
                kind: BudgetKind::ValidationWork,
                limit,
                requested: next,
            })),
            _ => Ok(()),
        }
    }

    /// Count `n` more partitions; [`sparkles_core::Error::BudgetExceeded`] with the
    /// `validation-work` budget once past the limit.
    pub fn charge(&mut self, n: u64) -> sparkles_core::Result<()> {
        self.used = self.used.saturating_add(n);
        match self.limit {
            Some(limit) if self.used > limit => {
                Err(sparkles_core::Error::BudgetExceeded(Exceeded {
                    kind: BudgetKind::ValidationWork,
                    limit,
                    requested: self.used,
                }))
            }
            _ => Ok(()),
        }
    }
}

/// Does `neigh` match `shape`? `read(value, tc)` tells whether an arc's value satisfies
/// a triple constraint's value expression under the current typing (`Unknown` during
/// discovery); it is not called for constraints without a value expression. Budget
/// errors are [`sparkles_core::Error::BudgetExceeded`].
pub fn matches(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut ActCtx<'_>,
) -> anyhow::Result<Tri> {
    matches_inner(shape, neigh, read, budget, acts, MatchOpts::default())
}

/// [`matches`], charging temporary classification and flow-network buffers to `memory`
/// before allocation, polling `limits` for cancellation and deadlines, and using the
/// flow-eligibility flag precomputed on [`crate::CompiledSchema`] when bound to the
/// same IR instance (otherwise deriving per-shape eligibility lazily with memory
/// admission and control polling).
#[allow(clippy::too_many_arguments)]
pub(crate) fn matches_budgeted(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut ActCtx<'_>,
    memory: &OutputBudget,
    limits: &Limits,
    flat_each_of: Option<bool>,
) -> anyhow::Result<Tri> {
    matches_inner(
        shape,
        neigh,
        read,
        budget,
        acts,
        MatchOpts {
            memory: Some(memory),
            limits: Some(limits),
            use_flow: true,
            flat_each_of,
        },
    )
}

/// What matching needs of semantic actions: the registry through an [`ActCtx`], or a
/// recorder in tests.
pub(crate) trait Acts {
    fn can_fail(&self, acts: &[SemAct]) -> bool;
    fn on_tc(&mut self, acts: &[SemAct], triple: [Id; 3]) -> anyhow::Result<bool>;
    fn on_group(&mut self, acts: &[SemAct], triples: &[[Id; 3]]) -> anyhow::Result<bool>;
    fn on_shape(&mut self, acts: &[SemAct], focus: Id) -> anyhow::Result<bool>;
    /// Forget what the actions run since [`Acts::mark`] recorded (an assignment whose
    /// actions failed).
    fn mark(&self) -> ActMark;
    fn rollback(&mut self, mark: ActMark);
}

/// A position in what semantic actions recorded.
pub(crate) struct ActMark {
    prints: usize,
    unknown: FxHashMap<String, usize>,
}

impl Acts for ActCtx<'_> {
    fn can_fail(&self, acts: &[SemAct]) -> bool {
        self.registry.can_fail(acts)
    }
    fn on_tc(&mut self, acts: &[SemAct], triple: [Id; 3]) -> anyhow::Result<bool> {
        let r = self.registry;
        r.on_tc(acts, triple, self)
    }
    fn on_group(&mut self, acts: &[SemAct], triples: &[[Id; 3]]) -> anyhow::Result<bool> {
        let r = self.registry;
        r.on_group(acts, triples, self)
    }
    fn on_shape(&mut self, acts: &[SemAct], focus: Id) -> anyhow::Result<bool> {
        let r = self.registry;
        r.on_shape(acts, focus, self)
    }
    fn mark(&self) -> ActMark {
        ActMark {
            prints: self.prints.len(),
            unknown: self.unknown.clone(),
        }
    }
    fn rollback(&mut self, mark: ActMark) {
        self.prints.truncate(mark.prints);
        self.unknown = mark.unknown;
    }
}

/// Unbounded, in counts and intervals.
const INF: u64 = u64::MAX;

/// An arc: its `preds` entry and its value.
type ArcAt = (u32, Id);

/// Arcs with the same choices: the constraints they may be assigned to (and `drop`, the
/// shape's constraint count, for an EXTRA arc that may stay unmatched).
struct Class {
    opts: SmallVec<[u32; 4]>,
    arcs: Vec<ArcAt>,
}

/// Work steps between cancellation and deadline checks inside matching and flow.
const CONTROL_CHECK_EVERY: usize = 1024;

/// Execution controls for matching.
#[derive(Clone, Copy)]
struct MatchOpts<'a> {
    memory: Option<&'a OutputBudget>,
    limits: Option<&'a Limits>,
    use_flow: bool,
    /// Precomputed flow eligibility from [`crate::typing::Env::new`]; `None` on raw
    /// `&ShapeIr` entry points so eligibility is always derived from the shape's IR.
    flat_each_of: Option<bool>,
}

impl Default for MatchOpts<'_> {
    fn default() -> Self {
        Self {
            memory: None,
            limits: None,
            use_flow: true,
            flat_each_of: None,
        }
    }
}

impl MatchOpts<'_> {
    #[inline]
    fn check(&self) -> anyhow::Result<()> {
        if let Some(limits) = self.limits {
            limits.check()?;
        }
        if let Some(memory) = self.memory {
            memory.check()?;
        }
        Ok(())
    }
}

#[inline]
fn poll_controls(
    work: &mut usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    *work = work.wrapping_add(1);
    if (*work).is_multiple_of(CONTROL_CHECK_EVERY) {
        check()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn matches_with<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
) -> anyhow::Result<Tri> {
    matches_inner(shape, neigh, read, budget, acts, MatchOpts::default())
}

#[cfg(test)]
pub(crate) fn matches_with_memory<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
    memory: &OutputBudget,
) -> anyhow::Result<Tri> {
    matches_inner(
        shape,
        neigh,
        read,
        budget,
        acts,
        MatchOpts {
            memory: Some(memory),
            limits: None,
            use_flow: true,
            flat_each_of: None,
        },
    )
}

#[cfg(test)]
pub(crate) fn matches_with_limits<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
    limits: &Limits,
) -> anyhow::Result<Tri> {
    matches_inner(
        shape,
        neigh,
        read,
        budget,
        acts,
        MatchOpts {
            memory: None,
            limits: Some(limits),
            use_flow: true,
            flat_each_of: None,
        },
    )
}

#[cfg(test)]
pub(crate) fn matches_backtrack<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
) -> anyhow::Result<Tri> {
    matches_inner(
        shape,
        neigh,
        read,
        budget,
        acts,
        MatchOpts {
            memory: None,
            limits: None,
            use_flow: false,
            flat_each_of: None,
        },
    )
}

fn matches_inner<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
    opts: MatchOpts<'_>,
) -> anyhow::Result<Tri> {
    opts.check()?;
    if neigh.closed_violation.is_some() {
        return Ok(Tri::False);
    }
    let mut work = 0usize;
    let mut check = || opts.check();
    let mut arc_acts = false;
    for tc in &shape.tcs {
        poll_controls(&mut work, &mut check)?;
        if !tc.sem_acts.is_empty() {
            arc_acts = true;
            break;
        }
    }
    if !arc_acts {
        for t in &shape.te {
            poll_controls(&mut work, &mut check)?;
            match t {
                Te::Tc(_) => {}
                Te::EachOf { acts, .. } | Te::OneOf { acts, .. } if !acts.is_empty() => {
                    arc_acts = true;
                    break;
                }
                _ => {}
            }
        }
    }
    let verdict =
        if shape.class == ShapeClass::Flat && !arc_acts && is_flat(shape, &mut work, &mut check)? {
            flat(shape, neigh, read, opts)?
        } else {
            general(shape, neigh, read, budget, acts, arc_acts, opts)?
        };
    if verdict == Tri::True
        && !shape.sem_acts.is_empty()
        && !acts.on_shape(&shape.sem_acts, neigh.node)?
    {
        return Ok(Tri::False);
    }
    Ok(verdict)
}

/// Is the shape what the counting path assumes: a triple constraint, or an EachOf of
/// triple constraints matched once, with one constraint per (predicate, direction)?
fn is_flat(
    shape: &ShapeIr,
    work: &mut usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let root_ok = match shape.root {
        None => true,
        Some(r) => match &shape.te[r.index()] {
            Te::Tc(_) => true,
            Te::EachOf {
                kids,
                min: 1,
                max: Some(1),
                ..
            } => {
                let mut ok = true;
                for k in kids {
                    poll_controls(work, check)?;
                    if !matches!(shape.te[k.index()], Te::Tc(_)) {
                        ok = false;
                        break;
                    }
                }
                ok
            }
            _ => false,
        },
    };
    if !root_ok {
        return Ok(false);
    }
    for (_, _, tcs) in &shape.preds {
        poll_controls(work, check)?;
        if tcs.len() != 1 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Does `shape`'s root consist solely of independently bounded triple constraints?
/// Uses the flag precomputed once on [`crate::CompiledSchema`] when available; on raw
/// or rebound IR entry points (`opts.flat_each_of == None`), derives eligibility lazily
/// for this shape only while pre-admitting temporary buffers to `OutputBudget` and
/// polling controls every [`CONTROL_CHECK_EVERY`] steps.
fn is_flat_each_of_checked(
    shape: &ShapeIr,
    opts: MatchOpts<'_>,
    work: &mut usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    if let Some(precomputed) = opts.flat_each_of {
        return Ok(precomputed);
    }
    let Some(root) = shape.root else {
        return Ok(false);
    };
    let ntc = shape.tcs.len();
    let nte = shape.te.len();
    let root_idx = root.index();
    if root_idx >= nte {
        return Ok(false);
    }
    // Inspect the root operator before reserving scratch memory: reject `OneOf` and
    // non-unit `EachOf` with zero allocation, and resolve single-constraint / empty
    // roots directly.
    match &shape.te[root_idx] {
        Te::Tc(tc) => return Ok(ntc == 1 && tc.index() == 0),
        Te::EachOf {
            kids,
            min: 1,
            max: Some(1),
            ..
        } => {
            if kids.is_empty() {
                return Ok(ntc == 0);
            }
        }
        _ => return Ok(false),
    }
    let stack_bytes = nte
        .checked_mul(std::mem::size_of::<TeId>())
        .ok_or_else(mem_overflow)?;
    let total_bytes = u64::try_from(
        ntc.checked_add(nte)
            .and_then(|n| n.checked_add(stack_bytes))
            .ok_or_else(mem_overflow)?,
    )
    .map_err(|_| mem_overflow())?;
    // Keep `_res` declared before the scratch Vecs so locals drop in reverse order and
    // heap buffers are freed before `OutputReservation` releases credit.
    let _res = match opts.memory {
        Some(mem) if total_bytes > 0 => Some(mem.reserve(total_bytes)?),
        _ => None,
    };
    let mut seen_tc = Vec::with_capacity(ntc);
    while seen_tc.len() < ntc {
        check()?;
        let next = (seen_tc.len() + CONTROL_CHECK_EVERY).min(ntc);
        seen_tc.resize(next, false);
    }
    let mut seen_te = Vec::with_capacity(nte);
    while seen_te.len() < nte {
        check()?;
        let next = (seen_te.len() + CONTROL_CHECK_EVERY).min(nte);
        seen_te.resize(next, false);
    }
    let mut stack = Vec::with_capacity(nte);
    let mut visited = 0usize;
    seen_te[root_idx] = true;
    stack.push(root);
    while let Some(id) = stack.pop() {
        poll_controls(work, check)?;
        match &shape.te[id.index()] {
            Te::Tc(tc) => {
                let idx = tc.index();
                if idx >= ntc || seen_tc[idx] {
                    return Ok(false);
                }
                seen_tc[idx] = true;
                visited += 1;
            }
            Te::EachOf {
                kids,
                min: 1,
                max: Some(1),
                ..
            } => {
                for &k in kids {
                    poll_controls(work, check)?;
                    let kid_idx = k.index();
                    if kid_idx >= nte || seen_te[kid_idx] {
                        return Ok(false);
                    }
                    seen_te[kid_idx] = true;
                    stack.push(k);
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(visited == ntc)
}

fn is_extra(
    extra: &[String],
    pred: &str,
    work: &mut usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    for x in extra {
        poll_controls(work, check)?;
        if x == pred {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The value of an arc for a constraint: `True` without a value expression.
#[inline]
fn cand(shape: &ShapeIr, read: &dyn Fn(Id, TcId) -> Tri, v: Id, tc: TcId) -> Tri {
    if shape.tcs[tc.index()].value.is_none() {
        Tri::True
    } else {
        read(v, tc)
    }
}

/// Flat shapes: count per constraint while reading the arcs, and stop at the first arc
/// that settles the answer.
fn flat(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    opts: MatchOpts<'_>,
) -> anyhow::Result<Tri> {
    let mut unknown = false;
    let mut work = 0usize;
    let mut check = || opts.check();
    for (e, (pred, _, tcs)) in shape.preds.iter().enumerate() {
        poll_controls(&mut work, &mut check)?;
        let tc = tcs[0];
        let t = &shape.tcs[tc.index()];
        let max = t.max.map_or(INF, u64::from);
        let extra = is_extra(&shape.extra, pred, &mut work, &mut check)?;
        // arcs that must be assigned to tc, and EXTRA arcs that may be
        let (mut sure, mut maybe) = (0u64, 0u64);
        for &v in neigh.values.get(e).map_or(&[][..], |v| v) {
            poll_controls(&mut work, &mut check)?;
            match cand(shape, read, v, tc) {
                Tri::True => sure += 1,
                Tri::Unknown => {
                    unknown = true;
                    if extra { maybe += 1 } else { sure += 1 }
                }
                Tri::False if extra => {}
                Tri::False => return Ok(Tri::False),
            }
            if sure > max {
                return Ok(Tri::False);
            }
        }
        if sure + maybe < u64::from(t.min) {
            return Ok(Tri::False);
        }
    }
    Ok(if unknown { Tri::Unknown } else { Tri::True })
}

fn mem_overflow() -> sparkles_core::Error {
    sparkles_core::Error::BudgetExceeded(Exceeded {
        kind: BudgetKind::Memory,
        limit: 0,
        requested: u64::MAX,
    })
}

#[inline]
fn opts_heap_bytes(opts: &SmallVec<[u32; 4]>) -> u64 {
    if opts.len() > 4 {
        (opts.len() as u64).saturating_mul(std::mem::size_of::<u32>() as u64)
    } else {
        0
    }
}

fn class_index_table_bytes(cap: usize) -> Option<u64> {
    if cap == 0 {
        return Some(0);
    }
    let min_buckets = cap.checked_mul(8)?.div_ceil(7).max(4);
    let buckets = min_buckets.checked_next_power_of_two()?;
    let per_bucket = std::mem::size_of::<(SmallVec<[u32; 4]>, usize)>().checked_add(1)?;
    let raw = buckets.checked_mul(per_bucket)?.checked_add(16)?;
    u64::try_from(raw).ok()
}

/// Memory-admitted storage for arc candidate classes and their lookup index.
struct ClassStore {
    classes: Vec<Class>,
    index: Option<FxHashMap<SmallVec<[u32; 4]>, usize>>,
    scratch_bytes: u64,
    classes_bytes: u64,
    index_table_bytes: u64,
    index_key_heap_bytes: u64,
    // Keep the reservation last so `classes` and `index` drop before credit is released.
    reservation: Option<OutputReservation>,
}

impl ClassStore {
    fn new(scratch_opts_len: usize, memory: Option<&OutputBudget>) -> anyhow::Result<Self> {
        let scratch_bytes = if scratch_opts_len > 4 {
            u64::try_from(scratch_opts_len)
                .ok()
                .and_then(|n| n.checked_mul(std::mem::size_of::<u32>() as u64))
                .ok_or_else(mem_overflow)?
        } else {
            0
        };
        let reservation = match (memory, scratch_bytes) {
            (Some(mem), b) if b > 0 => Some(mem.reserve(b)?),
            _ => None,
        };
        Ok(Self {
            classes: Vec::new(),
            index: None,
            scratch_bytes,
            classes_bytes: 0,
            index_table_bytes: 0,
            index_key_heap_bytes: 0,
            reservation,
        })
    }

    fn total_bytes(&self) -> Option<u64> {
        self.scratch_bytes
            .checked_add(self.classes_bytes)?
            .checked_add(self.index_table_bytes)?
            .checked_add(self.index_key_heap_bytes)
    }

    fn admit_to(&mut self, next_total: u64, memory: Option<&OutputBudget>) -> anyhow::Result<()> {
        if let Some(mem) = memory {
            match &mut self.reservation {
                Some(res) => res.grow_to(next_total)?,
                None if next_total > 0 => self.reservation = Some(mem.reserve(next_total)?),
                None => {}
            }
        }
        Ok(())
    }

    fn push_arc(
        &mut self,
        opts: &SmallVec<[u32; 4]>,
        arc: ArcAt,
        memory: Option<&OutputBudget>,
    ) -> anyhow::Result<()> {
        let existing = match &self.index {
            Some(map) => map.get(opts).copied(),
            None => self.classes.iter().position(|c| c.opts == *opts),
        };
        if let Some(ci) = existing {
            let arcs = &self.classes[ci].arcs;
            if arcs.len() == arcs.capacity() {
                let cur_cap = arcs.capacity();
                let next_cap = if cur_cap == 0 {
                    4
                } else {
                    cur_cap.checked_mul(2).ok_or_else(mem_overflow)?
                };
                let delta = u64::try_from(next_cap - cur_cap)
                    .ok()
                    .and_then(|n| n.checked_mul(std::mem::size_of::<ArcAt>() as u64))
                    .ok_or_else(mem_overflow)?;
                let next_total = self
                    .total_bytes()
                    .and_then(|b| b.checked_add(delta))
                    .ok_or_else(mem_overflow)?;
                self.admit_to(next_total, memory)?;
                self.classes_bytes = self
                    .classes_bytes
                    .checked_add(delta)
                    .ok_or_else(mem_overflow)?;
            }
            self.classes[ci].arcs.push(arc);
            return Ok(());
        }

        let ci = self.classes.len();
        let vec_delta = if self.classes.len() == self.classes.capacity() {
            let cur_cap = self.classes.capacity();
            let next_cap = if cur_cap == 0 {
                4
            } else {
                cur_cap.checked_mul(2).ok_or_else(mem_overflow)?
            };
            u64::try_from(next_cap - cur_cap)
                .ok()
                .and_then(|n| n.checked_mul(std::mem::size_of::<Class>() as u64))
                .ok_or_else(mem_overflow)?
        } else {
            0
        };
        let opts_bytes = opts_heap_bytes(opts);
        let class_delta = vec_delta
            .checked_add(opts_bytes)
            .and_then(|b| b.checked_add(std::mem::size_of::<ArcAt>() as u64))
            .ok_or_else(mem_overflow)?;

        let (new_index_table_bytes, add_index_key_bytes) = if let Some(map) = &self.index {
            let next_table = if map.len() == map.capacity() {
                let next_cap = if map.capacity() == 0 {
                    8
                } else {
                    map.capacity().checked_mul(2).ok_or_else(mem_overflow)?
                };
                class_index_table_bytes(next_cap)
                    .ok_or_else(mem_overflow)?
                    .max(self.index_table_bytes)
            } else {
                self.index_table_bytes
            };
            (next_table, opts_bytes)
        } else if ci == 16 {
            let table = class_index_table_bytes(32).ok_or_else(mem_overflow)?;
            let mut key_bytes = opts_bytes;
            for c in &self.classes {
                key_bytes = key_bytes
                    .checked_add(opts_heap_bytes(&c.opts))
                    .ok_or_else(mem_overflow)?;
            }
            (table, key_bytes)
        } else {
            (0, 0)
        };

        let next_classes_bytes = self
            .classes_bytes
            .checked_add(class_delta)
            .ok_or_else(mem_overflow)?;
        let next_index_keys = self
            .index_key_heap_bytes
            .checked_add(add_index_key_bytes)
            .ok_or_else(mem_overflow)?;
        let next_total = self
            .scratch_bytes
            .checked_add(next_classes_bytes)
            .and_then(|b| b.checked_add(new_index_table_bytes))
            .and_then(|b| b.checked_add(next_index_keys))
            .ok_or_else(mem_overflow)?;
        self.admit_to(next_total, memory)?;

        if let Some(map) = &mut self.index {
            map.insert(SmallVec::from_slice(opts), ci);
            self.index_table_bytes = class_index_table_bytes(map.capacity())
                .ok_or_else(mem_overflow)?
                .max(new_index_table_bytes);
        } else if ci == 16 {
            let mut map = FxHashMap::with_capacity_and_hasher(32, Default::default());
            for (i, c) in self.classes.iter().enumerate() {
                map.insert(SmallVec::from_slice(&c.opts), i);
            }
            map.insert(SmallVec::from_slice(opts), ci);
            self.index_table_bytes = class_index_table_bytes(map.capacity())
                .ok_or_else(mem_overflow)?
                .max(new_index_table_bytes);
            self.index = Some(map);
        }
        self.index_key_heap_bytes = next_index_keys;
        self.classes_bytes = next_classes_bytes;
        self.classes.push(Class {
            opts: SmallVec::from_slice(opts),
            arcs: vec![arc],
        });
        Ok(())
    }

    /// Free the temporary lookup index and scratch credit once classification completes.
    fn finish_classification(&mut self) {
        let had_index = self.index.take().is_some();
        let had_scratch = self.scratch_bytes > 0;
        if had_index || had_scratch {
            self.index_table_bytes = 0;
            self.index_key_heap_bytes = 0;
            self.scratch_bytes = 0;
            if let Some(res) = &mut self.reservation {
                let _ = res.release_to(self.classes_bytes);
            }
        }
    }
}

/// Shapes in general: candidates per arc, classes of arcs with the same candidates,
/// and distributions of each class over its candidates.
fn general<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
    arc_acts: bool,
    match_opts: MatchOpts<'_>,
) -> anyhow::Result<Tri> {
    let ntc = shape.tcs.len();
    let drop = ntc as u32;
    // arcs with a single choice are counted (and kept when actions need them)
    let mut fixed = vec![0u64; ntc];
    let mut fixed_arcs: Vec<Vec<ArcAt>> = if arc_acts {
        vec![Vec::new(); ntc]
    } else {
        Vec::new()
    };
    let mut work = 0usize;
    let mut check = || match_opts.check();
    let mut max_pred_tcs = 0usize;
    for (_, _, tcs) in &shape.preds {
        poll_controls(&mut work, &mut check)?;
        max_pred_tcs = max_pred_tcs.max(tcs.len() + 1);
    }
    let mut class_store = ClassStore::new(max_pred_tcs, match_opts.memory)?;
    let mut opts: SmallVec<[u32; 4]> = if max_pred_tcs > 4 {
        SmallVec::with_capacity(max_pred_tcs)
    } else {
        SmallVec::new()
    };
    let mut unknown = false;
    for (e, (pred, _, tcs)) in shape.preds.iter().enumerate() {
        poll_controls(&mut work, &mut check)?;
        let extra = is_extra(&shape.extra, pred, &mut work, &mut check)?;
        for &v in neigh.values.get(e).map_or(&[][..], |v| v) {
            poll_controls(&mut work, &mut check)?;
            opts.clear();
            let mut sure = false;
            for &tc in tcs {
                poll_controls(&mut work, &mut check)?;
                match cand(shape, read, v, tc) {
                    Tri::True => sure = true,
                    Tri::Unknown => unknown = true,
                    Tri::False => continue,
                }
                opts.push(tc.0);
            }
            if opts.is_empty() {
                if extra {
                    continue;
                }
                return Ok(Tri::False);
            }
            if extra && !sure {
                opts.push(drop);
            }
            if let [tc] = opts[..] {
                fixed[tc as usize] += 1;
                if arc_acts {
                    fixed_arcs[tc as usize].push((e as u32, v));
                }
            } else {
                class_store.push_arc(&opts, (e as u32, v), match_opts.memory)?;
            }
        }
    }
    std::mem::drop(opts);
    class_store.finish_classification();
    match_opts.check()?;
    let classes = &class_store.classes;
    let Some(root) = shape.root else {
        // no expression: no `preds`, so no arcs
        return Ok(if unknown { Tri::Unknown } else { Tri::True });
    };
    // Exact lower-bound flow feasibility for independently bounded flat `EachOf` shapes.
    // Nested/repeating `OneOf` and repeating/optional `EachOf` remain on `Search` below.
    // Run before backtracking-only setup (`cap`, `need`, `min_need`, `avail`) so
    // non-advisory flow avoids unused allocations and scans. When semantic actions must
    // still enumerate assignments (`advisory == true`), flow only prunes infeasible
    // shapes and does not charge an extra partition.
    if match_opts.use_flow && is_flat_each_of_checked(shape, match_opts, &mut work, &mut check)? {
        let advisory = arc_acts && !unknown;
        let feasible = flat_each_of_feasible(shape, &fixed, classes, budget, match_opts, advisory)?;
        if !feasible {
            return Ok(Tri::False);
        }
        if !advisory {
            if classes.is_empty() {
                budget.charge(1)?;
            }
            return Ok(if unknown { Tri::Unknown } else { Tri::True });
        }
    }
    // caps (the drop choice is unbounded) and the minimum counts every match needs
    let mut cap = Vec::with_capacity(ntc + 1);
    for m in &shape.max_occ {
        poll_controls(&mut work, &mut check)?;
        cap.push(m.unwrap_or(INF));
    }
    while cap.len() < ntc {
        poll_controls(&mut work, &mut check)?;
        cap.push(INF);
    }
    cap.push(INF);
    let mut need = vec![0u64; ntc];
    min_need(shape, root, 1, &mut need, &mut work, &mut check)?;
    for t in 0..ntc {
        poll_controls(&mut work, &mut check)?;
        if fixed[t] > cap[t] {
            return Ok(Tri::False);
        }
    }
    // avail[ci * ntc + t]: the arcs of classes ci.. that may go to t
    let mut avail = vec![0u64; (classes.len() + 1) * ntc];
    for ci in (0..classes.len()).rev() {
        poll_controls(&mut work, &mut check)?;
        let (head, tail) = avail.split_at_mut((ci + 1) * ntc);
        for (dst, src) in head[ci * ntc..]
            .chunks_mut(CONTROL_CHECK_EVERY)
            .zip(tail[..ntc].chunks(CONTROL_CHECK_EVERY))
        {
            check()?;
            dst.copy_from_slice(src);
        }
        for &o in &classes[ci].opts {
            poll_controls(&mut work, &mut check)?;
            if o != drop {
                head[ci * ntc + o as usize] += classes[ci].arcs.len() as u64;
            }
        }
    }
    for t in 0..ntc {
        poll_controls(&mut work, &mut check)?;
        if fixed[t] + avail[t] < need[t] {
            return Ok(Tri::False);
        }
    }
    let mut counts = fixed.clone();
    counts.push(0);
    let mut search = Search {
        shape,
        root,
        ntc,
        cap,
        need,
        avail,
        classes,
        counts,
        dist: classes.iter().map(|c| vec![0; c.opts.len()]).collect(),
        memo: FxHashMap::default(),
        found: false,
        act_check: (arc_acts && !unknown).then_some(ActCheck {
            neigh,
            fixed_arcs: &fixed_arcs,
        }),
    };
    search.class(0, budget, acts)?;
    Ok(match (search.found, unknown) {
        (false, _) => Tri::False,
        (true, true) => Tri::Unknown,
        (true, false) => Tri::True,
    })
}

const FLOW_NONE: u32 = u32::MAX;
const FLOW_SRC: u32 = 0;
const FLOW_SNK: u32 = 1;
const FLOW_OVERFLOW: u32 = 2;

#[derive(Clone, Copy)]
struct FlowEdge {
    to: u32,
    next: u32,
    cap: u64,
}

/// Iterative Dinic max-flow network with pre-admitted buffer memory.
struct FlowNet {
    head: Vec<u32>,
    edges: Vec<FlowEdge>,
    level: Vec<u32>,
    cur: Vec<u32>,
    queue: Vec<u32>,
    dfs_node: Vec<u32>,
    dfs_edge: Vec<u32>,
    // Keep the reservation last so all buffers are freed before credit is released.
    _reservation: Option<OutputReservation>,
}

fn flow_network_bytes(n_nodes: usize, n_edges: usize) -> Option<u64> {
    let per_node = 6u64.checked_mul(std::mem::size_of::<u32>() as u64)?;
    let node_bytes = u64::try_from(n_nodes).ok()?.checked_mul(per_node)?;
    let edge_bytes = u64::try_from(n_edges)
        .ok()?
        .checked_mul(std::mem::size_of::<FlowEdge>() as u64)?;
    node_bytes
        .checked_add(edge_bytes)?
        .checked_add(std::mem::size_of::<FlowNet>() as u64)
}

impl FlowNet {
    fn new(
        n_nodes: usize,
        n_edges: usize,
        memory: Option<&OutputBudget>,
        check: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let bytes = flow_network_bytes(n_nodes, n_edges)
            .filter(|_| n_nodes < FLOW_NONE as usize && n_edges < FLOW_NONE as usize)
            .ok_or_else(mem_overflow)?;
        let reservation = match memory {
            Some(mem) => Some(mem.reserve(bytes)?),
            None => None,
        };
        let mut head = Vec::with_capacity(n_nodes);
        let mut level = Vec::with_capacity(n_nodes);
        let mut cur = Vec::with_capacity(n_nodes);
        while head.len() < n_nodes {
            check()?;
            let next = (head.len() + CONTROL_CHECK_EVERY).min(n_nodes);
            head.resize(next, FLOW_NONE);
            level.resize(next, FLOW_NONE);
            cur.resize(next, FLOW_NONE);
        }
        Ok(Self {
            head,
            edges: Vec::with_capacity(n_edges),
            level,
            cur,
            queue: Vec::with_capacity(n_nodes),
            dfs_node: Vec::with_capacity(n_nodes),
            dfs_edge: Vec::with_capacity(n_nodes),
            _reservation: reservation,
        })
    }

    #[inline]
    fn add_edge(&mut self, u: u32, v: u32, cap: u64) {
        let fwd = self.edges.len() as u32;
        self.edges.push(FlowEdge {
            to: v,
            next: self.head[u as usize],
            cap,
        });
        self.head[u as usize] = fwd;
        let rev = self.edges.len() as u32;
        self.edges.push(FlowEdge {
            to: u,
            next: self.head[v as usize],
            cap: 0,
        });
        self.head[v as usize] = rev;
    }

    fn bfs(
        &mut self,
        work: &mut usize,
        check: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        for chunk in self.level.chunks_mut(CONTROL_CHECK_EVERY) {
            check()?;
            chunk.fill(FLOW_NONE);
        }
        self.level[FLOW_SRC as usize] = 0;
        self.queue.clear();
        self.queue.push(FLOW_SRC);
        let mut head = 0usize;
        while head < self.queue.len() {
            let u = self.queue[head];
            head += 1;
            let snk_level = self.level[FLOW_SNK as usize];
            if snk_level != FLOW_NONE && self.level[u as usize] >= snk_level {
                break;
            }
            let next_level = self.level[u as usize] + 1;
            let mut e = self.head[u as usize];
            while e != FLOW_NONE {
                poll_controls(work, check)?;
                let edge = self.edges[e as usize];
                if edge.cap > 0 && self.level[edge.to as usize] == FLOW_NONE {
                    self.level[edge.to as usize] = next_level;
                    self.queue.push(edge.to);
                }
                e = edge.next;
            }
        }
        Ok(self.level[FLOW_SNK as usize] != FLOW_NONE)
    }

    fn max_flow(&mut self, check: &mut dyn FnMut() -> anyhow::Result<()>) -> anyhow::Result<u64> {
        let mut total = 0u64;
        let mut work = 0usize;
        while self.bfs(&mut work, check)? {
            for (dst, src) in self
                .cur
                .chunks_mut(CONTROL_CHECK_EVERY)
                .zip(self.head.chunks(CONTROL_CHECK_EVERY))
            {
                check()?;
                dst.copy_from_slice(src);
            }
            self.dfs_node.clear();
            self.dfs_edge.clear();
            self.dfs_node.push(FLOW_SRC);
            while let Some(&u) = self.dfs_node.last() {
                if u == FLOW_SNK {
                    let mut pushed = u64::MAX;
                    for &e in &self.dfs_edge {
                        poll_controls(&mut work, check)?;
                        pushed = pushed.min(self.edges[e as usize].cap);
                    }
                    let mut first_sat = usize::MAX;
                    for (i, &e) in self.dfs_edge.iter().enumerate() {
                        poll_controls(&mut work, check)?;
                        self.edges[e as usize].cap -= pushed;
                        self.edges[(e ^ 1) as usize].cap += pushed;
                        if self.edges[e as usize].cap == 0 && first_sat == usize::MAX {
                            first_sat = i;
                        }
                    }
                    total += pushed;
                    debug_assert!(first_sat < self.dfs_edge.len());
                    let sat_node = self.dfs_node[first_sat] as usize;
                    let sat_edge = self.dfs_edge[first_sat];
                    if self.cur[sat_node] == sat_edge {
                        self.cur[sat_node] = self.edges[sat_edge as usize].next;
                    }
                    self.dfs_node.truncate(first_sat + 1);
                    self.dfs_edge.truncate(first_sat);
                    continue;
                }
                let want_level = self.level[u as usize] + 1;
                let mut advanced = false;
                while self.cur[u as usize] != FLOW_NONE {
                    poll_controls(&mut work, check)?;
                    let e = self.cur[u as usize];
                    let edge = self.edges[e as usize];
                    if edge.cap > 0 && self.level[edge.to as usize] == want_level {
                        self.dfs_edge.push(e);
                        self.dfs_node.push(edge.to);
                        advanced = true;
                        break;
                    }
                    self.cur[u as usize] = edge.next;
                }
                if !advanced {
                    self.level[u as usize] = FLOW_NONE;
                    self.dfs_node.pop();
                    if let Some(prev_e) = self.dfs_edge.pop() {
                        let parent = *self.dfs_node.last().unwrap() as usize;
                        if self.cur[parent] == prev_e {
                            self.cur[parent] = self.edges[prev_e as usize].next;
                        }
                    }
                }
            }
        }
        check()?;
        Ok(total)
    }
}

/// Exact lower-bound circulation / max-flow feasibility for one flat `EachOf` shape.
///
/// Every class `ci` must route all `classes[ci].arcs.len()` arcs to its allowed choices
/// (`opts`, including the `drop` choice for legal `EXTRA` arcs), while every triple
/// constraint `t` receives between `rem_lo[t]` and `rem_hi[t]` arcs beyond `fixed[t]`.
///
/// Reducing the lower-bound circulation to a single standard `SRC -> SNK` max-flow:
/// * `SRC -> C_ci` has capacity `count_ci` (sum = `total_arcs`);
/// * `C_ci -> U_t` (for `t < ntc`) has capacity `count_ci`;
/// * `C_ci -> OVERFLOW` (for `drop`) has capacity `count_ci`;
/// * `U_t -> SNK` has capacity `rem_lo[t]` (demands the lower bound);
/// * `U_t -> OVERFLOW` has capacity `rem_hi[t] - rem_lo[t]` (slack up to upper bound);
/// * `OVERFLOW -> SNK` has capacity `total_arcs - sum(rem_lo)`.
///
/// A valid integer assignment exists iff the maximum `SRC -> SNK` flow equals `total_arcs`.
fn flat_each_of_feasible(
    shape: &ShapeIr,
    fixed: &[u64],
    classes: &[Class],
    budget: &mut Budget,
    match_opts: MatchOpts<'_>,
    advisory: bool,
) -> anyhow::Result<bool> {
    let ntc = shape.tcs.len();
    let drop = ntc as u32;
    let mut work = 0usize;
    let mut check = || match_opts.check();
    let mut total_arcs = 0u64;
    let mut has_drop = false;
    for c in classes {
        poll_controls(&mut work, &mut check)?;
        total_arcs = total_arcs.saturating_add(c.arcs.len() as u64);
        has_drop |= c.opts.last() == Some(&drop);
    }
    if classes.is_empty() {
        for (t, tc) in shape.tcs.iter().enumerate() {
            poll_controls(&mut work, &mut check)?;
            let lo = u64::from(tc.min);
            let hi = tc.max.map_or(INF, u64::from);
            if fixed[t] < lo || fixed[t] > hi {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let mut total_rem_lo = 0u64;
    let mut total_rem_hi = 0u64;
    let mut n_fwd = classes.len();
    for (t, tc) in shape.tcs.iter().enumerate() {
        poll_controls(&mut work, &mut check)?;
        let lo = u64::from(tc.min);
        let hi = tc.max.map_or(INF, u64::from);
        if lo > hi || fixed[t] > hi {
            return Ok(false);
        }
        let rlo = lo.saturating_sub(fixed[t]);
        let rhi = hi.saturating_sub(fixed[t]).min(total_arcs);
        if rlo > rhi {
            return Ok(false);
        }
        total_rem_lo = match total_rem_lo.checked_add(rlo) {
            Some(sum) if sum <= total_arcs => sum,
            _ => return Ok(false),
        };
        total_rem_hi = total_rem_hi.saturating_add(rhi);
        if rlo > 0 {
            n_fwd += 1;
        }
        if rhi > rlo {
            n_fwd += 1;
        }
    }
    if !has_drop && total_rem_hi < total_arcs {
        return Ok(false);
    }

    let slack = total_arcs - total_rem_lo;
    if slack > 0 {
        n_fwd += 1;
    }
    let tc_rhi = |t: usize| -> u64 {
        shape.tcs[t]
            .max
            .map_or(INF, u64::from)
            .saturating_sub(fixed[t])
            .min(total_arcs)
    };
    for c in classes {
        for &o in &c.opts {
            poll_controls(&mut work, &mut check)?;
            if o == drop {
                if slack > 0 {
                    n_fwd += 1;
                }
            } else if tc_rhi(o as usize) > 0 {
                n_fwd += 1;
            }
        }
    }

    if !advisory {
        budget.check_charge(1)?;
    }
    check()?;
    let n_nodes = 3usize
        .checked_add(classes.len())
        .and_then(|n| n.checked_add(ntc))
        .ok_or_else(mem_overflow)?;
    let n_edges = n_fwd.checked_mul(2).ok_or_else(mem_overflow)?;
    let mut net = FlowNet::new(n_nodes, n_edges, match_opts.memory, &mut check)?;
    // Charge the partition only after FlowNet memory admission succeeds so a memory
    // refusal (e.g. before a cache-eviction retry) never consumes partition budget.
    if !advisory {
        budget.charge(1)?;
    }
    let class_base = 3u32;
    let tc_base = 3u32 + classes.len() as u32;

    for (ci, c) in classes.iter().enumerate() {
        poll_controls(&mut work, &mut check)?;
        let count = c.arcs.len() as u64;
        let cn = class_base + ci as u32;
        net.add_edge(FLOW_SRC, cn, count);
        for &o in &c.opts {
            poll_controls(&mut work, &mut check)?;
            if o == drop {
                if slack > 0 {
                    net.add_edge(cn, FLOW_OVERFLOW, count);
                }
            } else {
                let rhi = tc_rhi(o as usize);
                if rhi > 0 {
                    net.add_edge(cn, tc_base + o, count.min(rhi));
                }
            }
        }
    }
    for (t, tc) in shape.tcs.iter().enumerate() {
        poll_controls(&mut work, &mut check)?;
        let lo = u64::from(tc.min);
        let rlo = lo.saturating_sub(fixed[t]);
        let rhi = tc_rhi(t);
        let un = tc_base + t as u32;
        if rlo > 0 {
            net.add_edge(un, FLOW_SNK, rlo);
        }
        if rhi > rlo {
            net.add_edge(un, FLOW_OVERFLOW, rhi - rlo);
        }
    }
    if slack > 0 {
        net.add_edge(FLOW_OVERFLOW, FLOW_SNK, slack);
    }
    debug_assert_eq!(net.edges.len(), n_edges);

    Ok(net.max_flow(&mut check)? == total_arcs)
}

/// The least number of arcs of each constraint in any match: the product of the
/// minimum cardinalities from the constraint up to the root, 0 below a OneOf with
/// several branches.
fn min_need(
    shape: &ShapeIr,
    te: TeId,
    factor: u64,
    need: &mut [u64],
    work: &mut usize,
    check: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    poll_controls(work, check)?;
    match &shape.te[te.index()] {
        Te::Tc(tc) => {
            need[tc.index()] = factor.saturating_mul(u64::from(shape.tcs[tc.index()].min));
        }
        Te::EachOf { kids, min, .. } => {
            let f = factor.saturating_mul(u64::from(*min));
            for &k in kids {
                min_need(shape, k, f, need, work, check)?;
            }
        }
        Te::OneOf { kids, min, .. } => {
            let f = if kids.len() == 1 {
                factor.saturating_mul(u64::from(*min))
            } else {
                0
            };
            for &k in kids {
                min_need(shape, k, f, need, work, check)?;
            }
        }
    }
    Ok(())
}

/// Does the count vector match the expression once?
pub(crate) fn member(shape: &ShapeIr, root: TeId, counts: &[u64]) -> bool {
    iters(shape, root, counts).is_some_and(|(lo, hi)| lo <= 1 && 1 <= hi)
}

/// The numbers of parts `counts` (restricted to `te`'s constraints) splits into, each
/// matching `te` with its cardinality: an interval, `None` when empty.
fn iters(shape: &ShapeIr, te: TeId, counts: &[u64]) -> Option<(u64, u64)> {
    let (body, min, max) = match &shape.te[te.index()] {
        Te::Tc(tc) => {
            let t = &shape.tcs[tc.index()];
            // each part holds between min and max arcs
            return split(
                counts[tc.index()],
                u64::from(t.min),
                t.max.map_or(INF, u64::from),
            );
        }
        Te::EachOf { kids, min, max, .. } => {
            let mut b = (0, INF);
            for &k in kids {
                let (lo, hi) = iters(shape, k, counts)?;
                b = (b.0.max(lo), b.1.min(hi));
                if b.0 > b.1 {
                    return None;
                }
            }
            (b, min, max)
        }
        Te::OneOf { kids, min, max, .. } => {
            let mut b = (0u64, 0u64);
            for &k in kids {
                let (lo, hi) = iters(shape, k, counts)?;
                b = (b.0.saturating_add(lo), b.1.saturating_add(hi));
            }
            (b, min, max)
        }
    };
    // j parts of m..n iterations each: [j·m, j·n] meets the body's iteration counts
    let (m, n) = (u64::from(*min), max.map_or(INF, u64::from));
    let (blo, bhi) = body;
    let lo = if blo == 0 {
        0
    } else if n == 0 {
        return None;
    } else {
        blo.div_ceil(n)
    };
    let hi = if m == 0 || bhi == INF { INF } else { bhi / m };
    (lo <= hi).then_some((lo, hi))
}

/// `{ j : j·m ≤ k ≤ j·n }` for `k` arcs in parts of `m..=n` arcs.
fn split(k: u64, m: u64, n: u64) -> Option<(u64, u64)> {
    if k == 0 {
        return Some((0, if m == 0 { INF } else { 0 }));
    }
    if n == 0 {
        return None;
    }
    let lo = k.div_ceil(n).max(1);
    let hi = k.checked_div(m).unwrap_or(INF);
    (lo <= hi).then_some((lo, hi))
}

/// What checking semantic actions on an assignment needs.
struct ActCheck<'a> {
    neigh: &'a Neigh,
    fixed_arcs: &'a [Vec<ArcAt>],
}

/// The depth-first enumeration of distributions, class by class.
struct Search<'a> {
    shape: &'a ShapeIr,
    root: TeId,
    ntc: usize,
    cap: Vec<u64>,
    need: Vec<u64>,
    avail: Vec<u64>,
    classes: &'a [Class],
    /// the counts so far (the drop choice last)
    counts: Vec<u64>,
    /// per class, the arcs given to each choice
    dist: Vec<Vec<u64>>,
    /// the membership of the count vectors tested so far
    memo: FxHashMap<Vec<u64>, bool>,
    found: bool,
    act_check: Option<ActCheck<'a>>,
}

impl Search<'_> {
    /// Distribute the classes from `ci` on; stops once `found`.
    fn class<A: Acts>(
        &mut self,
        ci: usize,
        budget: &mut Budget,
        acts: &mut A,
    ) -> anyhow::Result<()> {
        if ci == self.classes.len() {
            return self.leaf(budget, acts);
        }
        let n = self.classes[ci].arcs.len() as u64;
        self.choice(ci, 0, n, budget, acts)
    }

    /// Give `left` arcs of class `ci` to its choices from `oi` on.
    fn choice<A: Acts>(
        &mut self,
        ci: usize,
        oi: usize,
        left: u64,
        budget: &mut Budget,
        acts: &mut A,
    ) -> anyhow::Result<()> {
        let opts = &self.classes[ci].opts;
        if oi == opts.len() {
            if left > 0 {
                return Ok(());
            }
            // the constraints of this class can still reach their minimum
            let base = (ci + 1) * self.ntc;
            let reachable = opts.iter().all(|&o| {
                let o = o as usize;
                o == self.ntc || self.counts[o] + self.avail[base + o] >= self.need[o]
            });
            if reachable {
                self.class(ci + 1, budget, acts)?;
            }
            return Ok(());
        }
        let o = opts[oi] as usize;
        let room = |s: &Self, o: usize| s.cap[o].saturating_sub(s.counts[o]);
        let later: u64 = opts[oi + 1..]
            .iter()
            .fold(0u64, |a, &o| a.saturating_add(room(self, o as usize)));
        let lo = left.saturating_sub(later);
        let hi = left.min(room(self, o));
        for x in lo..=hi {
            self.counts[o] += x;
            self.dist[ci][oi] = x;
            let r = self.choice(ci, oi + 1, left - x, budget, acts);
            self.counts[o] -= x;
            r?;
            if self.found {
                break;
            }
        }
        Ok(())
    }

    /// A complete count vector: test it, then the semantic actions.
    fn leaf<A: Acts>(&mut self, budget: &mut Budget, acts: &mut A) -> anyhow::Result<()> {
        let key = &self.counts[..self.ntc];
        let member = match self.memo.get(key) {
            Some(&m) => m,
            None => {
                budget.charge(1)?;
                let m = member(self.shape, self.root, key);
                self.memo.insert(key.to_vec(), m);
                m
            }
        };
        if member {
            self.found = match &self.act_check {
                None => true,
                Some(check) => assign(self.shape, self.classes, &self.dist, check, budget, acts)?,
            };
        }
        Ok(())
    }
}

/// Enumerate the assignments of the class arcs to choices that a distribution allows,
/// until the semantic actions of one succeed. Each assignment costs one partition.
fn assign<A: Acts>(
    shape: &ShapeIr,
    classes: &[Class],
    dist: &[Vec<u64>],
    check: &ActCheck<'_>,
    budget: &mut Budget,
    acts: &mut A,
) -> anyhow::Result<bool> {
    let can_fail = shape.tcs.iter().any(|t| acts.can_fail(&t.sem_acts))
        || shape.te.iter().any(|t| match t {
            Te::Tc(_) => false,
            Te::EachOf { acts: a, .. } | Te::OneOf { acts: a, .. } => acts.can_fail(a),
        });
    // the class arcs in order, each with its class
    let arcs: Vec<(usize, ArcAt)> = classes
        .iter()
        .enumerate()
        .flat_map(|(ci, c)| c.arcs.iter().map(move |&a| (ci, a)))
        .collect();
    let mut quota: Vec<Vec<u64>> = dist.to_vec();
    let mut choice = vec![0usize; arcs.len()];
    let (mut i, mut next) = (0usize, 0usize);
    loop {
        if i == arcs.len() {
            budget.charge(1)?;
            let mark = can_fail.then(|| acts.mark());
            if run_acts(shape, classes, &arcs, &choice, check, acts)? {
                return Ok(true);
            }
            if let Some(mark) = mark {
                acts.rollback(mark);
            }
            if !can_fail || arcs.is_empty() {
                return Ok(false);
            }
            i -= 1;
            quota[arcs[i].0][choice[i]] += 1;
            next = choice[i] + 1;
            continue;
        }
        let ci = arcs[i].0;
        let e = classes[ci].opts.len();
        let mut o = next;
        while o < e && quota[ci][o] == 0 {
            o += 1;
        }
        if o < e {
            quota[ci][o] -= 1;
            choice[i] = o;
            i += 1;
            next = 0;
        } else {
            if i == 0 {
                return Ok(false);
            }
            i -= 1;
            quota[arcs[i].0][choice[i]] += 1;
            next = choice[i] + 1;
        }
    }
}

/// Run the triple-constraint and group actions on one assignment.
fn run_acts<A: Acts>(
    shape: &ShapeIr,
    classes: &[Class],
    arcs: &[(usize, ArcAt)],
    choice: &[usize],
    check: &ActCheck<'_>,
    acts: &mut A,
) -> anyhow::Result<bool> {
    let ntc = shape.tcs.len();
    // the arcs of each constraint: the fixed ones, then the assigned class arcs
    let mut by_tc: Vec<Vec<ArcAt>> = check.fixed_arcs.to_vec();
    by_tc.resize(ntc, Vec::new());
    for (&(ci, arc), &o) in arcs.iter().zip(choice) {
        let tc = classes[ci].opts[o] as usize;
        if tc < ntc {
            by_tc[tc].push(arc);
        }
    }
    let triple = |&(e, v): &ArcAt| {
        let dir: Dir = shape.preds[e as usize].1;
        check.neigh.triple(dir, e as usize, v)
    };
    for (t, tc) in shape.tcs.iter().enumerate() {
        if tc.sem_acts.is_empty() {
            continue;
        }
        for arc in &by_tc[t] {
            if !acts.on_tc(&tc.sem_acts, triple(arc))? {
                return Ok(false);
            }
        }
    }
    for (i, te) in shape.te.iter().enumerate() {
        let (Te::EachOf { acts: a, .. } | Te::OneOf { acts: a, .. }) = te else {
            continue;
        };
        if a.is_empty() {
            continue;
        }
        let mut tcs = Vec::new();
        tcs_under(shape, TeId(i as u32), &mut tcs);
        let triples: Vec<[Id; 3]> = tcs
            .iter()
            .flat_map(|t| by_tc[t.index()].iter().map(triple))
            .collect();
        if !acts.on_group(a, &triples)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The triple constraints of a triple expression, in order.
fn tcs_under(shape: &ShapeIr, te: TeId, out: &mut Vec<TcId>) {
    match &shape.te[te.index()] {
        Te::Tc(tc) => out.push(*tc),
        Te::EachOf { kids, .. } | Te::OneOf { kids, .. } => {
            for &k in kids {
                tcs_under(shape, k, out);
            }
        }
    }
}

/// Shapes built by hand, for the tests of the matcher and the typing.
#[cfg(test)]
#[path = "matcher_build_tests.rs"]
pub(crate) mod build;

#[cfg(test)]
#[path = "matcher_tests.rs"]
mod tests;
