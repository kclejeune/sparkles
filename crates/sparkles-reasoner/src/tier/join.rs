//! Columnar sorted-run semi-naive join kernel for 2-atom constant-predicate rules.
//!
//! Each predicate relation in [`super::Tier`] already maintains sorted runs by subject
//! (`Rel::subj`) and by object (`Rel::obj`). For 2-atom rules with constant predicates
//! (such as `cax-sco`, `scm-dom1/2`, `scm-rng1/2`, `scm-eqc2`, `scm-eqp2`,
//! `prp-inv-dom/rng/fp/ifp`, `prp-fp-sub/ifp-sub`, and binary Datalog joins), iterating
//! the derived delta relation in its sorted join-key order eliminates per-tuple recursive
//! unification, per-tuple relation-map lookups, and repeated inner probes for duplicate
//! join keys:
//!
//! - **Derived × Derived (`merge_runs`)**: zero-allocation two-pointer galloping
//!   merge-join directly over sorted `(key, id)` runs on both sides.
//! - **Derived × Hybrid (`grouped_join`)**: groups contiguous equal-key delta rows in the
//!   outer sorted run, probes the inner base tier + monotone derived run cursors once per
//!   distinct join key, and streams outputs through 16-wide batched head probes.

use super::{Rel, Row, Triple};
use crate::budget::{Budget, BudgetFailure, Held, table_bytes, table_grown};
use crate::builtins::{BuiltinKind, same_value};
use crate::engine::{CHead, CRule, Slot, Step};
use crate::facts::Memo;
use crate::graph::Graph;
use crate::terms::{Kind, Terms};
use rustc_hash::FxHashSet;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Number of heads probed together to overlap hash-table cache misses.
const PROBE_BATCH: usize = 16;

/// Target number of outer run entries per parallel work slice.
pub(crate) const JOIN_CHUNK: usize = 4096;

/// Which column of a triple holds the join key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyCol {
    Subj,
    Obj,
}

impl KeyCol {
    #[inline(always)]
    fn of_row(self, r: &Row) -> u64 {
        match self {
            KeyCol::Subj => r.s,
            KeyCol::Obj => r.o,
        }
    }

    #[inline(always)]
    fn other_of_row(self, r: &Row) -> u64 {
        match self {
            KeyCol::Subj => r.o,
            KeyCol::Obj => r.s,
        }
    }

    #[inline(always)]
    fn of_triple(self, t: &Triple) -> u64 {
        match self {
            KeyCol::Subj => t[0],
            KeyCol::Obj => t[2],
        }
    }

    #[inline(always)]
    fn other_of_triple(self, t: &Triple) -> u64 {
        match self {
            KeyCol::Subj => t[2],
            KeyCol::Obj => t[0],
        }
    }

    #[inline(always)]
    fn order(self, rel: &Rel) -> &super::order::Order {
        match self {
            KeyCol::Subj => &rel.subj,
            KeyCol::Obj => &rel.obj,
        }
    }
}

/// Source of a head or filter value in a 2-atom binary join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValSrc {
    /// The shared join key.
    JoinKey,
    /// The non-join column of the outer atom.
    OuterOther,
    /// The non-join column of the inner atom.
    InnerOther,
    /// A constant term ID.
    Const(u64),
}

impl ValSrc {
    #[inline(always)]
    fn eval(self, k: u64, o0: u64, o1: u64) -> u64 {
        match self {
            ValSrc::JoinKey => k,
            ValSrc::OuterOther => o0,
            ValSrc::InnerOther => o1,
            ValSrc::Const(c) => c,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Filter {
    NotEqual(ValSrc, ValSrc),
    NotLiteral(ValSrc),
    Named(ValSrc),
    Literal(ValSrc),
}

/// Compiled specification for a 2-atom columnar semi-naive join.
#[derive(Clone, Debug)]
pub(crate) struct BinaryJoinSpec {
    /// Sources of rule variables in slot order for a retained merge.
    bindings: smallvec::SmallVec<[ValSrc; 3]>,
    pub outer_p: u64,
    pub outer_col: KeyCol,
    pub outer_lo: u32,
    pub outer_hi: u32,
    /// Optional constant equality filter on the non-join column of the outer atom.
    outer_const: Option<u64>,

    pub inner_p: u64,
    pub inner_col: KeyCol,
    pub inner_lo: u32,
    pub inner_hi: u32,
    /// Optional constant equality filter on the non-join column of the inner atom.
    inner_const: Option<u64>,

    /// When true, the non-join columns of both atoms bind the same variable and must match.
    other_must_equal: bool,

    filters: smallvec::SmallVec<[Filter; 4]>,
    head: [ValSrc; 3],
    /// Constant predicate of the head, if known (used to fast-path `owl:sameAs` checks).
    head_const_p: Option<u64>,
    /// Whether an `owl:sameAs` head may legally derive a diagonal `(x, owl:sameAs, x)`
    /// self-pair (i.e., the rule has no `notEqual(hs, ho)` filter).
    head_allows_self_same_as: bool,
}

/// One parallelizable slice of a [`BinaryJoinSpec`]: a contiguous range of entries within
/// one sorted run of the outer relation, aligned to join-key group boundaries.
#[derive(Clone, Copy, Debug)]
pub(crate) struct JoinSlice {
    pub run_idx: usize,
    pub start: usize,
    pub end: usize,
}

type Joined = (
    Vec<Triple>,
    Held,
    Option<anyhow::Error>,
    super::records::Captured,
);

impl BinaryJoinSpec {
    /// If the inner value reaches neither a filter nor the head, a
    /// single live match proves the same head as the whole key group.
    fn semijoin(&self) -> bool {
        !self.other_must_equal
            && self.filters.is_empty()
            && !self.head.iter().any(|v| matches!(v, ValSrc::InnerOther))
    }

    /// Detect whether `(rule, steps)` can be executed by the columnar binary join kernel.
    ///
    /// Requires a 2-atom constant-predicate rule with a single triple head, at least one
    /// atom reading strictly from the derived tier (`!g.reads_base(lo, hi)`), a single
    /// join variable between the two atoms' subject/object positions, and only `notEqual` /
    /// `notLiteral` or term-kind guards. Equality classes require the interpreter
    /// for SWRL namedness because any member can supply the IRI.
    pub(crate) fn detect(
        g: &Graph,
        rule: &CRule,
        steps: &[Step],
        skip_head_preds: Option<[u64; 2]>,
    ) -> Option<BinaryJoinSpec> {
        if rule.atoms.len() != 2 || rule.head.len() != 1 {
            return None;
        }
        let [CHead::Triple(hs, hp, ho)] = rule.head.as_slice() else {
            return None;
        };
        if let (Some(skip), Slot::Const(p)) = (skip_head_preds, *hp)
            && skip.contains(&p)
        {
            return None;
        }
        // Extract the two atom ranges from `steps`.
        let mut ranges = [(0u32, 0u32); 2];
        let mut seen_atoms = 0u8;
        for step in steps {
            if let Step::Atom { atom, lo, hi } = *step {
                ranges[atom] = (lo, hi);
                seen_atoms |= 1 << atom;
            }
        }
        if seen_atoms != 0b11 {
            return None;
        }
        let a0 = &rule.atoms[0];
        let a1 = &rule.atoms[1];
        let (Slot::Const(p0), Slot::Const(p1)) = (a0.p, a1.p) else {
            return None;
        };
        if g.is_hidden(p0) || g.is_hidden(p1) {
            return None;
        }
        // Reject self-join on the same variable within one atom (`(?x p ?x)`).
        if matches!(a0.s, Slot::Var(_)) && a0.s == a0.o {
            return None;
        }
        if matches!(a1.s, Slot::Var(_)) && a1.s == a1.o {
            return None;
        }

        // Choose which atom is outer (must read strictly from the derived tier).
        let r0_derived = !g.reads_base(ranges[0].0, ranges[0].1);
        let r1_derived = !g.reads_base(ranges[1].0, ranges[1].1);
        let (outer_idx, inner_idx) = match (r0_derived, r1_derived) {
            (false, false) => return None,
            (true, false) => (0, 1),
            (false, true) => (1, 0),
            (true, true) => {
                // Both are derived: pick the smaller range as outer.
                let c0 = g.count_p(p0, ranges[0].0, ranges[0].1);
                let c1 = g.count_p(p1, ranges[1].0, ranges[1].1);
                if c0 <= c1 { (0, 1) } else { (1, 0) }
            }
        };

        let outer_a = &rule.atoms[outer_idx];
        let inner_a = &rule.atoms[inner_idx];
        let (outer_p, inner_p) = if outer_idx == 0 { (p0, p1) } else { (p1, p0) };
        let (outer_lo, outer_hi) = ranges[outer_idx];
        let (inner_lo, inner_hi) = ranges[inner_idx];

        // Find the shared join variable between outer and inner (subject/object positions).
        let outer_slots = [(KeyCol::Subj, outer_a.s), (KeyCol::Obj, outer_a.o)];
        let inner_slots = [(KeyCol::Subj, inner_a.s), (KeyCol::Obj, inner_a.o)];
        let mut join_match = None;
        for (oc, os) in outer_slots {
            if let Slot::Var(v) = os {
                for (ic, is) in inner_slots {
                    if is == Slot::Var(v) {
                        join_match = Some((v, oc, ic));
                        break;
                    }
                }
            }
            if join_match.is_some() {
                break;
            }
        }
        let (join_var, outer_col, inner_col) = join_match?;

        let outer_other_slot = match outer_col {
            KeyCol::Subj => outer_a.o,
            KeyCol::Obj => outer_a.s,
        };
        let inner_other_slot = match inner_col {
            KeyCol::Subj => inner_a.o,
            KeyCol::Obj => inner_a.s,
        };

        let outer_const = match outer_other_slot {
            Slot::Const(c) => Some(c),
            _ => None,
        };
        let inner_const = match inner_other_slot {
            Slot::Const(c) => Some(c),
            _ => None,
        };
        let other_must_equal =
            matches!(outer_other_slot, Slot::Var(_)) && outer_other_slot == inner_other_slot;

        let map_slot = |s: Slot| -> Option<ValSrc> {
            match s {
                Slot::Const(c) => Some(ValSrc::Const(c)),
                Slot::Var(v) if v == join_var => Some(ValSrc::JoinKey),
                Slot::Var(v) if outer_other_slot == Slot::Var(v) => Some(ValSrc::OuterOther),
                Slot::Var(v) if inner_other_slot == Slot::Var(v) => Some(ValSrc::InnerOther),
                _ => None,
            }
        };

        // Stay inline, including the three named guards of a SWRL path.
        if rule.builtins.len() > 4 {
            return None;
        }
        let mut filters = smallvec::SmallVec::new();
        let mut ne_vars: smallvec::SmallVec<[usize; 4]> = smallvec::SmallVec::new();
        let mut head_has_ne = false;
        for b in &rule.builtins {
            match b.kind {
                BuiltinKind::NotEqual if b.args.len() == 2 => {
                    let s0 = map_slot(b.args[0])?;
                    let s1 = map_slot(b.args[1])?;
                    // Preserve `bi.args[0] != bi.args[1]` semantics for `equiv_plural`.
                    if b.args[0] == b.args[1] {
                        return None;
                    }
                    // Reject overlapping `notEqual` variables under `owl:sameAs` compression.
                    if g.has_equiv() {
                        for &arg in &b.args {
                            if let Slot::Var(v) = arg {
                                if ne_vars.contains(&v) {
                                    return None;
                                }
                                ne_vars.push(v);
                            }
                        }
                    }
                    if (b.args[0] == *hs && b.args[1] == *ho)
                        || (b.args[0] == *ho && b.args[1] == *hs)
                    {
                        head_has_ne = true;
                    }
                    filters.push(Filter::NotEqual(s0, s1));
                }
                BuiltinKind::SwrlNamed if b.args.len() == 1 && !g.has_equiv() => {
                    filters.push(Filter::Named(map_slot(b.args[0])?));
                }
                BuiltinKind::IsLiteral if b.args.len() == 1 => {
                    filters.push(Filter::Literal(map_slot(b.args[0])?));
                }
                BuiltinKind::NotLiteral if b.args.len() == 1 => {
                    filters.push(Filter::NotLiteral(map_slot(b.args[0])?));
                }
                _ => return None,
            }
        }

        let head = [map_slot(*hs)?, map_slot(*hp)?, map_slot(*ho)?];
        let head_const_p = match *hp {
            Slot::Const(p) => Some(p),
            _ => None,
        };
        let head_allows_self_same_as =
            !head_has_ne && !matches!((*hs, *ho), (Slot::Const(a), Slot::Const(b)) if a != b);

        let mut bindings = smallvec::SmallVec::new();
        if g.tier().records.is_some() && super::records::recordable(rule) {
            for v in 0..rule.nvars {
                bindings.push(map_slot(Slot::Var(v))?);
            }
        }
        Some(BinaryJoinSpec {
            bindings,
            outer_p,
            outer_col,
            outer_lo,
            outer_hi,
            outer_const,
            inner_p,
            inner_col,
            inner_lo,
            inner_hi,
            inner_const,
            other_must_equal,
            filters,
            head,
            head_const_p,
            head_allows_self_same_as,
        })
    }

    /// Partition the overlapping sorted runs of the outer relation into key-group-aligned
    /// slices of roughly [`JOIN_CHUNK`] entries for parallel Rayon execution, charging the
    /// slice buffer to `budget` before growth and polling `stopped` during slicing.
    pub(crate) fn slices(
        &self,
        g: &Graph,
        budget: &Arc<Budget>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Vec<JoinSlice>, Held), BudgetFailure> {
        let mut held = Held::new(budget);
        if stopped() {
            return Ok((Vec::new(), held));
        }
        let tier = g.tier();
        let Some(outer_rel) = tier.rel(self.outer_p) else {
            return Ok((Vec::new(), held));
        };
        let inner_has_base = g.reads_base(self.inner_lo, self.inner_hi);
        if !inner_has_base && tier.rel(self.inner_p).is_none() {
            return Ok((Vec::new(), held));
        }
        let off = tier.offset();
        let rows = tier.rows();
        let col = self.outer_col;
        let runs = col.order(outer_rel).runs();
        let mut out: Vec<JoinSlice> = Vec::new();
        let mut ticks = 0usize;
        for (run_idx, run) in runs.iter().enumerate() {
            if stopped() {
                return Ok((Vec::new(), held));
            }
            if !run.overlaps(self.outer_lo, self.outer_hi) || run.len() == 0 {
                continue;
            }
            let ids = run.ids();
            let mut pos = 0;
            while pos < ids.len() {
                ticks += 1;
                if ticks & 0x3F == 0 && stopped() {
                    return Ok((Vec::new(), held));
                }
                let mut end = (pos + JOIN_CHUNK).min(ids.len());
                if end < ids.len() {
                    // Use exponential galloping (`group_end`) in O(log G) instead of a
                    // linear scan across a hot join key.
                    let boundary_key = col.of_row(&rows.get((ids[end - 1] - off) as usize));
                    end = group_end(ids, end - 1, boundary_key, rows, off, col);
                }
                if out.len() == out.capacity() {
                    let old = out.capacity();
                    let next = (old * 2).max(16);
                    held.try_grow(next * size_of::<JoinSlice>())?;
                    out.reserve_exact(next - out.len());
                    held.shrink(old * size_of::<JoinSlice>());
                }
                out.push(JoinSlice {
                    run_idx,
                    start: pos,
                    end,
                });
                pos = end;
            }
        }
        Ok((out, held))
    }

    /// Execute one [`JoinSlice`] of this binary join, returning candidate output triples,
    /// their budget charge, and any error.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_slice(
        &self,
        g: &Graph,
        terms: &Terms,
        slice: JoinSlice,
        abort: &AtomicBool,
        cancel: Option<&AtomicBool>,
        deadline: Option<Instant>,
        max_out: usize,
        budget: &Arc<Budget>,
    ) -> Joined {
        let mut ctx = JoinExec::new(g, terms, self, abort, cancel, deadline, max_out, budget);
        if ctx.stopped_now() {
            return ctx.finish();
        }
        let tier = g.tier();
        let Some(outer_rel) = tier.rel(self.outer_p) else {
            return ctx.finish();
        };
        let outer_runs = self.outer_col.order(outer_rel).runs();
        let Some(outer_run) = outer_runs.get(slice.run_idx) else {
            return ctx.finish();
        };
        let outer_ids = &outer_run.ids()[slice.start..slice.end];
        if outer_ids.is_empty() {
            return ctx.finish();
        }
        let outer_filter_range = !outer_run.within(self.outer_lo, self.outer_hi);
        let inner_has_base = g.reads_base(self.inner_lo, self.inner_hi);
        let inner_rel = tier.rel(self.inner_p);

        if !inner_has_base {
            // Pure Derived × Derived: zero-allocation galloping merge-join across runs.
            if let Some(ir) = inner_rel {
                ctx.merge_with_derived(outer_ids, outer_filter_range, ir);
            }
        } else {
            // Derived × Hybrid (Base + Derived): key-grouped outer sweep with 1 probe
            // per distinct join key + monotone galloping cursors over derived inner runs.
            ctx.grouped_with_hybrid(outer_ids, outer_filter_range, inner_rel);
        }
        ctx.stopped_now();
        ctx.finish()
    }
}

/// Exponential (galloping) search for the first index `>= pos` in `ids` whose key is `>= target`.
#[inline]
fn gallop_lower_bound(
    ids: &[u32],
    mut pos: usize,
    target: u64,
    rows: &super::Rows,
    off: u32,
    col: KeyCol,
) -> usize {
    let n = ids.len();
    if pos >= n || col.of_row(&rows.get((ids[pos] - off) as usize)) >= target {
        return pos;
    }
    let mut step = 1usize;
    let mut hi = pos + 1;
    while hi < n && col.of_row(&rows.get((ids[hi] - off) as usize)) < target {
        pos = hi;
        step <<= 1;
        hi = pos.saturating_add(step);
    }
    let end = hi.min(n);
    pos + 1
        + ids[pos + 1..end]
            .partition_point(|&id| col.of_row(&rows.get((id - off) as usize)) < target)
}

/// Find the end index `e > start` of the contiguous key group equal to `key` in `ids[start..]`.
#[inline]
fn group_end(
    ids: &[u32],
    start: usize,
    key: u64,
    rows: &super::Rows,
    off: u32,
    col: KeyCol,
) -> usize {
    let n = ids.len();
    let mut e = start + 1;
    // Fast linear check for typical small groups (1..=8 rows).
    let linear_end = (start + 8).min(n);
    while e < linear_end && col.of_row(&rows.get((ids[e] - off) as usize)) == key {
        e += 1;
    }
    if e < linear_end || e == n || col.of_row(&rows.get((ids[e] - off) as usize)) != key {
        return e;
    }
    // Gallop for large key groups (e.g. 10,000 instances of a class).
    let mut step = 8usize;
    let mut lo = e;
    let mut hi = lo.saturating_add(step);
    while hi < n && col.of_row(&rows.get((ids[hi] - off) as usize)) == key {
        lo = hi;
        step <<= 1;
        hi = lo.saturating_add(step);
    }
    let end = hi.min(n);
    lo + 1
        + ids[lo + 1..end].partition_point(|&id| col.of_row(&rows.get((id - off) as usize)) == key)
}

struct JoinExec<'a> {
    g: &'a Graph,
    terms: &'a Terms,
    spec: &'a BinaryJoinSpec,
    abort: &'a AtomicBool,
    cancel: Option<&'a AtomicBool>,
    deadline: Option<Instant>,
    max_out: usize,
    ticks: u32,
    stop: bool,
    err: Option<anyhow::Error>,
    out: Vec<Triple>,
    seen: FxHashSet<Triple>,
    held: Held,
    memo: Memo,
    /// Batched head-probe buffer.
    batch: [Triple; PROBE_BATCH],
    batch_len: usize,
    instances: Vec<u64>,
    /// True when the head predicate can be `owl:sameAs` under active compression.
    same_as_head_possible: bool,
    same_as_id: u64,
}

impl<'a> JoinExec<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        g: &'a Graph,
        terms: &'a Terms,
        spec: &'a BinaryJoinSpec,
        abort: &'a AtomicBool,
        cancel: Option<&'a AtomicBool>,
        deadline: Option<Instant>,
        max_out: usize,
        budget: &'a Arc<Budget>,
    ) -> Self {
        let (same_as_id, same_as_head_possible) = match g.equiv() {
            Some(eq) => {
                let id = eq.same_as_id();
                let possible = spec.head_const_p.is_none_or(|p| p == id);
                (id, possible)
            }
            None => (0, false),
        };
        Self {
            g,
            terms,
            spec,
            abort,
            cancel,
            deadline,
            max_out,
            ticks: 0,
            stop: false,
            err: None,
            out: Vec::new(),
            seen: FxHashSet::default(),
            held: Held::new(budget),
            memo: Memo::default(),
            batch: [[0; 3]; PROBE_BATCH],
            batch_len: 0,
            instances: Vec::new(),
            same_as_head_possible,
            same_as_id,
        }
    }

    #[inline]
    fn stopped_now(&mut self) -> bool {
        if self.stop {
            return true;
        }
        if self.abort.load(Ordering::Relaxed)
            || self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            || self.deadline.is_some_and(|d| Instant::now() >= d)
        {
            self.stop = true;
            return true;
        }
        false
    }

    #[inline]
    fn aborted(&mut self) -> bool {
        if self.stop {
            return true;
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks & 0x3FF == 0
            && (self.abort.load(Ordering::Relaxed)
                || self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
                || self.deadline.is_some_and(|d| Instant::now() >= d))
        {
            self.stop = true;
            return true;
        }
        self.out.len() > self.max_out
    }

    fn fail(&mut self, e: BudgetFailure) {
        self.err.get_or_insert(e.into());
        self.stop = true;
        self.abort.store(true, Ordering::Relaxed);
    }

    #[inline]
    fn passes_filters(&self, k: u64, o0: u64, o1: u64) -> bool {
        for &f in &self.spec.filters {
            match f {
                Filter::NotEqual(s0, s1) => {
                    let x = s0.eval(k, o0, o1);
                    let y = s1.eval(k, o0, o1);
                    if same_value(self.terms, x, y) && !(x == y && self.g.equiv_plural(x)) {
                        return false;
                    }
                }
                Filter::Named(s) if self.terms.kind(s.eval(k, o0, o1)) != Kind::Iri => {
                    return false;
                }
                Filter::Literal(s) if self.terms.kind(s.eval(k, o0, o1)) != Kind::Literal => {
                    return false;
                }
                Filter::Named(_) | Filter::Literal(_) => {}
                Filter::NotLiteral(s) => {
                    if self.terms.kind(s.eval(k, o0, o1)) == Kind::Literal {
                        return false;
                    }
                }
            }
        }
        true
    }

    #[inline]
    fn queue_head(&mut self, k: u64, o0: u64, o1: u64) {
        let mut h = [
            self.spec.head[0].eval(k, o0, o1),
            self.spec.head[1].eval(k, o0, o1),
            self.spec.head[2].eval(k, o0, o1),
        ];
        if let Some(eq) = self.g.equiv() {
            if self.same_as_head_possible && h[1] == self.same_as_id {
                if eq.same_as(h[0], h[2]) {
                    if self.spec.head_allows_self_same_as {
                        let edge = [eq.rep(h[0]), h[1], eq.rep(h[0])];
                        self.emit_unchecked(edge);
                    }
                    return;
                }
                let edge = [eq.rep(h[0]), h[1], eq.rep(h[2])];
                self.emit_unchecked(edge);
                return;
            }
            h = eq.canonical(h);
        }
        // Retained joins keep the key and both non-join columns until
        // admission. Only the first occurrence needs a binding slice.
        if !self.spec.bindings.is_empty() {
            if !self.g.known(&h) {
                let before = self.out.len();
                self.emit_unchecked(h);
                if self.out.len() > before {
                    let mut b = [0; 3];
                    for (v, src) in b.iter_mut().zip(&self.spec.bindings) {
                        *v = src.eval(k, o0, o1);
                    }
                    if let Err(e) = super::records::capture(
                        &mut self.instances,
                        h,
                        &b[..self.spec.bindings.len()],
                        &mut self.held,
                    ) {
                        self.fail(e);
                    }
                }
            }
            return;
        }
        self.batch[self.batch_len] = h;
        self.batch_len += 1;
        if self.batch_len == PROBE_BATCH {
            self.flush_batch();
        }
    }

    fn flush_batch(&mut self) {
        let n = self.batch_len;
        if n == 0 {
            return;
        }
        self.batch_len = 0;
        let g = self.g;
        let mut mask = 0u32;
        let mut last: Option<(Triple, bool)> = None;
        for i in 0..n {
            let t = self.batch[i];
            let known = match last {
                Some((prev, k)) if prev == t => k,
                _ => g.known(&t),
            };
            last = Some((t, known));
            if !known {
                mask |= 1 << i;
            }
        }
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let t = self.batch[i];
            self.emit_unchecked(t);
            if self.stop {
                return;
            }
        }
    }

    #[inline]
    fn emit_unchecked(&mut self, t: Triple) {
        const TRIPLE: usize = size_of::<Triple>();
        let (cap, len) = (self.seen.capacity(), self.seen.len());
        if len == cap {
            let next = table_bytes(table_grown(cap, len, 1), TRIPLE);
            if let Err(e) = self.held.try_grow(next) {
                self.fail(e);
                return;
            }
            self.seen.reserve(1);
            self.held.shrink(table_bytes(cap, TRIPLE) + next);
            let cap = self.seen.capacity();
            if let Err(e) = self.held.grow(table_bytes(cap, TRIPLE)) {
                self.fail(e);
                return;
            }
        }
        if !self.seen.insert(t) {
            return;
        }
        let out_cap = self.out.capacity();
        if self.out.len() == out_cap {
            let next = (out_cap * 2).max(64);
            if let Err(e) = self.held.try_grow(next * TRIPLE) {
                self.fail(e);
                return;
            }
            self.out.reserve_exact(next - self.out.len());
            self.held.shrink(out_cap * TRIPLE);
            let spare = self.out.capacity() - next;
            if let Err(e) = self.held.grow(spare * TRIPLE) {
                self.fail(e);
                return;
            }
        }
        self.out.push(t);
    }

    /// Pure Derived × Derived two-pointer galloping merge-join across sorted runs.
    fn merge_with_derived(&mut self, outer_ids: &[u32], outer_filter_range: bool, inner_rel: &Rel) {
        let tier = self.g.tier();
        let off = tier.offset();
        let rows = tier.rows();
        let ocol = self.spec.outer_col;
        let icol = self.spec.inner_col;
        let olo = self.spec.outer_lo;
        let ohi = self.spec.outer_hi;
        let ilo = self.spec.inner_lo;
        let ihi = self.spec.inner_hi;
        let oconst = self.spec.outer_const;
        let iconst = self.spec.inner_const;
        let must_eq = self.spec.other_must_equal;
        let semi = self.spec.semijoin();

        for inner_run in icol.order(inner_rel).runs() {
            if self.stop {
                return;
            }
            if !inner_run.overlaps(ilo, ihi) || inner_run.len() == 0 {
                continue;
            }
            let inner_ids = inner_run.ids();
            let inner_filter_range = !inner_run.within(ilo, ihi);
            let mut i0 = 0usize;
            let mut i1 = 0usize;
            while i0 < outer_ids.len() && i1 < inner_ids.len() {
                if self.aborted() {
                    return;
                }
                let k0 = ocol.of_row(&rows.get((outer_ids[i0] - off) as usize));
                let k1 = icol.of_row(&rows.get((inner_ids[i1] - off) as usize));
                if k0 < k1 {
                    i0 = gallop_lower_bound(outer_ids, i0 + 1, k1, rows, off, ocol);
                    continue;
                }
                if k1 < k0 {
                    i1 = gallop_lower_bound(inner_ids, i1 + 1, k0, rows, off, icol);
                    continue;
                }
                let e0 = group_end(outer_ids, i0, k0, rows, off, ocol);
                let e1 = group_end(inner_ids, i1, k1, rows, off, icol);
                for &r0 in &outer_ids[i0..e0] {
                    if self.aborted() {
                        return;
                    }
                    if (outer_filter_range && (r0 < olo || r0 >= ohi)) || !tier.alive(r0) {
                        continue;
                    }
                    let o0 = ocol.other_of_row(&rows.get((r0 - off) as usize));
                    if oconst.is_some_and(|c| c != o0) {
                        continue;
                    }
                    for &r1 in &inner_ids[i1..e1] {
                        if self.aborted() {
                            return;
                        }
                        if (inner_filter_range && (r1 < ilo || r1 >= ihi)) || !tier.alive(r1) {
                            continue;
                        }
                        let o1 = icol.other_of_row(&rows.get((r1 - off) as usize));
                        if iconst.is_some_and(|c| c != o1) || (must_eq && o0 != o1) {
                            continue;
                        }
                        if !self.passes_filters(k0, o0, o1) {
                            continue;
                        }
                        self.queue_head(k0, o0, o1);
                        if self.stop {
                            return;
                        }
                        if semi {
                            break;
                        }
                    }
                }
                i0 = e0;
                i1 = e1;
            }
        }
    }

    /// Derived-sorted outer × Hybrid (Base + Derived) inner key-grouped join.
    /// Probes base and advances monotone derived inner run cursors once per distinct key.
    fn grouped_with_hybrid(
        &mut self,
        outer_ids: &[u32],
        outer_filter_range: bool,
        inner_rel: Option<&Rel>,
    ) {
        let tier = self.g.tier();
        let off = tier.offset();
        let rows = tier.rows();
        let ocol = self.spec.outer_col;
        let icol = self.spec.inner_col;
        let olo = self.spec.outer_lo;
        let ohi = self.spec.outer_hi;
        let ilo = self.spec.inner_lo;
        let ihi = self.spec.inner_hi;
        let oconst = self.spec.outer_const;
        let iconst = self.spec.inner_const;
        let must_eq = self.spec.other_must_equal;
        let semi = self.spec.semijoin();
        let inner_p = self.spec.inner_p;
        let base = self.g.base();

        // Monotone cursors over overlapping derived inner runs (at most MAX_RUNS = 8).
        let mut inner_cursors: smallvec::SmallVec<[(&[u32], usize, bool); 8]> =
            smallvec::SmallVec::new();
        if let Some(ir) = inner_rel {
            for r in icol.order(ir).runs() {
                if r.overlaps(ilo, ihi) && r.len() > 0 {
                    inner_cursors.push((r.ids(), 0, !r.within(ilo, ihi)));
                }
            }
        }

        let mut rhs: Vec<u64> = Vec::new();
        let mut rhs_held = Held::new(self.held.budget());
        let mut i0 = 0usize;

        while i0 < outer_ids.len() {
            if self.aborted() {
                return;
            }
            let k = ocol.of_row(&rows.get((outer_ids[i0] - off) as usize));
            let e0 = group_end(outer_ids, i0, k, rows, off, ocol);

            // Check whether at least one row in this outer group is live and passes outer filters.
            let mut any_live = false;
            for &r0 in &outer_ids[i0..e0] {
                if self.aborted() {
                    return;
                }
                if (!outer_filter_range || (r0 >= olo && r0 < ohi))
                    && tier.alive(r0)
                    && oconst.is_none_or(|c| c == ocol.other_of_row(&rows.get((r0 - off) as usize)))
                {
                    any_live = true;
                    break;
                }
            }
            if !any_live {
                i0 = e0;
                continue;
            }

            // Collect inner values matching key `k` ONCE for the entire outer key group.
            rhs.clear();
            let push_rhs =
                |rhs: &mut Vec<u64>, h: &mut Held, v: u64| -> Result<(), BudgetFailure> {
                    if rhs.len() == rhs.capacity() {
                        let old = rhs.capacity();
                        let next = (old * 2).max(16);
                        h.try_grow(next * size_of::<u64>())?;
                        rhs.reserve_exact(next - rhs.len());
                        h.shrink(old * size_of::<u64>());
                    }
                    rhs.push(v);
                    Ok(())
                };

            if let Some(b) = base {
                let (bs, bo) = match icol {
                    KeyCol::Subj => (Some(k), iconst),
                    KeyCol::Obj => (iconst, Some(k)),
                };
                let abort_flag = self.abort;
                let cancel_flag = self.cancel;
                let deadline_at = self.deadline;
                let mut stopped_in_base = false;
                let mut scan_ticks = 0usize;
                let mut err: Option<anyhow::Error> = None;
                let res = b.for_each_with(&mut self.memo, bs, Some(inner_p), bo, |t| {
                    scan_ticks = scan_ticks.wrapping_add(1);
                    if scan_ticks & 0x3FF == 0
                        && (abort_flag.load(Ordering::Relaxed)
                            || cancel_flag.is_some_and(|c| c.load(Ordering::Relaxed))
                            || deadline_at.is_some_and(|d| Instant::now() >= d))
                    {
                        stopped_in_base = true;
                        return false;
                    }
                    if !self.g.base_triple_visible(&t) {
                        return true;
                    }
                    debug_assert_eq!(icol.of_triple(&t), k);
                    let v = icol.other_of_triple(&t);
                    if let Err(e) = push_rhs(&mut rhs, &mut rhs_held, v) {
                        err = Some(e.into());
                        return false;
                    }
                    !semi
                });
                if stopped_in_base {
                    self.stop = true;
                    return;
                }
                if let Err(e) = res {
                    self.err.get_or_insert(e);
                    self.stop = true;
                    return;
                }
                if let Some(e) = err {
                    if let Some(bf) = BudgetFailure::from_anyhow(&e) {
                        self.fail(bf);
                    } else {
                        self.err.get_or_insert(e);
                        self.stop = true;
                    }
                    return;
                }
            }

            // Advance each monotone derived inner run cursor to `k`.
            for (ids1, pos1, filter1) in &mut inner_cursors {
                if semi && !rhs.is_empty() {
                    break;
                }
                if self.aborted() {
                    return;
                }
                if *pos1 >= ids1.len() {
                    continue;
                }
                let next = gallop_lower_bound(ids1, *pos1, k, rows, off, icol);
                *pos1 = next;
                if next < ids1.len() && icol.of_row(&rows.get((ids1[next] - off) as usize)) == k {
                    let end1 = group_end(ids1, next, k, rows, off, icol);
                    for &r1 in &ids1[next..end1] {
                        if self.aborted() {
                            return;
                        }
                        if (*filter1 && (r1 < ilo || r1 >= ihi)) || !tier.alive(r1) {
                            continue;
                        }
                        let o1 = icol.other_of_row(&rows.get((r1 - off) as usize));
                        if iconst.is_some_and(|c| c != o1) {
                            continue;
                        }
                        if let Err(e) = push_rhs(&mut rhs, &mut rhs_held, o1) {
                            self.fail(e);
                            return;
                        }
                        if semi {
                            break;
                        }
                    }
                    *pos1 = end1;
                }
            }

            if rhs.is_empty() {
                i0 = e0;
                continue;
            }

            for &r0 in &outer_ids[i0..e0] {
                if self.aborted() {
                    return;
                }
                if (outer_filter_range && (r0 < olo || r0 >= ohi)) || !tier.alive(r0) {
                    continue;
                }
                let o0 = ocol.other_of_row(&rows.get((r0 - off) as usize));
                if oconst.is_some_and(|c| c != o0) {
                    continue;
                }
                for &o1 in &rhs {
                    if self.aborted() {
                        return;
                    }
                    if must_eq && o0 != o1 {
                        continue;
                    }
                    if !self.passes_filters(k, o0, o1) {
                        continue;
                    }
                    self.queue_head(k, o0, o1);
                    if self.stop {
                        return;
                    }
                }
            }
            i0 = e0;
        }
    }

    fn finish(mut self) -> Joined {
        if !self.stop {
            self.flush_batch();
        }
        if let Some(b) = self.g.base() {
            b.add_scans(self.memo.scans);
        }
        let out = std::mem::take(&mut self.out);
        let held = self.held.split(out.capacity() * size_of::<Triple>());
        let captured = (!self.instances.is_empty()).then(|| {
            let charge = self.held.split(self.instances.capacity() * 8);
            (self.instances, charge)
        });
        (out, held, self.err.take(), captured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Atom, CBuiltin, Eval, Mode};
    use oxrdf::{NamedNode, Term};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    #[test]
    fn binary_join_matches_eval_on_derived_and_hybrid_relations() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<http://ex.org/C0> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/C1> .
                  <http://ex.org/C1> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/C2> .
                  <http://ex.org/C0> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/C2> ."
                    .to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let terms = Terms::new(snap.clone());
        let base = Arc::new(
            crate::facts::Base::new(snap, &[sparkles_core::id::Id::DEFAULT_GRAPH]).unwrap(),
        );
        let budget = Budget::unlimited();
        let mut g = Graph::with_base_in(base, &budget).unwrap();

        let iri = |s: &str| {
            terms
                .id_for(&Term::NamedNode(NamedNode::new_unchecked(s)))
                .unwrap()
        };
        let sco = iri("http://www.w3.org/2000/01/rdf-schema#subClassOf");
        let rdf_type = iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
        let c0 = iri("http://ex.org/C0");
        let c1 = iri("http://ex.org/C1");
        let c2 = iri("http://ex.org/C2");
        let c3 = iri("http://ex.org/C3");

        // Add derived `subClassOf` and 500 derived `rdf:type` facts across multiple batches.
        let ds = g.len();
        g.try_add_batch([[c2, sco, c3]]).unwrap();
        let mut types = Vec::new();
        for i in 0..500u64 {
            let cls = match i % 3 {
                0 => c0,
                1 => c1,
                _ => c2,
            };
            types.push([10_000 + i, rdf_type, cls]);
        }
        g.try_add_batch(types).unwrap();
        let de = g.len();

        // cax-sco: (?x subClassOf ?y), notEqual(?x, ?y), (?a rdf:type ?x) -> (?a rdf:type ?y)
        let mut rule = CRule {
            name: "cax-sco".into(),
            nvars: 3,
            atoms: vec![
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(sco),
                    o: Slot::Var(1),
                },
                Atom {
                    s: Slot::Var(2),
                    p: Slot::Const(rdf_type),
                    o: Slot::Var(0),
                },
            ],
            builtins: vec![CBuiltin {
                origin: 0,
                kind: BuiltinKind::NotEqual,
                args: vec![Slot::Var(0), Slot::Var(1)],
                inputs: vec![0, 1],
                outputs: vec![],
                regex: None,
            }],
            head: vec![CHead::Triple(
                Slot::Var(2),
                Slot::Const(rdf_type),
                Slot::Var(1),
            )],
        };

        // Test both hybrid (atom 0 reads base+derived, atom 1 reads derived) and
        // pure derived (both read [ds, de)).
        for project in [false, true] {
            if project {
                rule.builtins.clear();
                rule.head = vec![CHead::Triple(
                    Slot::Var(0),
                    Slot::Const(rdf_type),
                    Slot::Const(c3),
                )];
            }
            for ranges in [[(0, de), (ds, de)], [(ds, de), (ds, de)]] {
                let mut steps = vec![
                    Step::Atom {
                        atom: 1,
                        lo: ranges[1].0,
                        hi: ranges[1].1,
                    },
                    Step::Atom {
                        atom: 0,
                        lo: ranges[0].0,
                        hi: ranges[0].1,
                    },
                    Step::Builtin(0),
                ];
                if project {
                    steps.pop();
                }
                let spec = BinaryJoinSpec::detect(&g, &rule, &steps, None).expect("eligible");
                assert_eq!(spec.semijoin(), project);
                let abort = AtomicBool::new(false);
                let mut got: Vec<Triple> = Vec::new();
                let (slices, _slices_held) = spec.slices(&g, &budget, &|| false).unwrap();
                for slice in slices {
                    let (out, _held, err, _) = spec.execute_slice(
                        &g,
                        &terms,
                        slice,
                        &abort,
                        None,
                        None,
                        usize::MAX,
                        &budget,
                    );
                    assert!(err.is_none(), "{err:?}");
                    got.extend(out);
                }
                got.sort_unstable();
                got.dedup();

                let mut ev = Eval::new(
                    &g,
                    &terms,
                    &rule,
                    &steps,
                    de,
                    &abort,
                    None,
                    usize::MAX,
                    Mode::New,
                    &budget,
                );
                ev.run(0, &mut vec![0; rule.nvars], None);
                let (mut want, _held) = ev.take_out();
                want.sort_unstable();
                want.dedup();

                assert_eq!(got, want, "ranges={ranges:?}");
                assert!(!got.is_empty());
            }
        }
    }

    #[test]
    fn slices_aligns_hot_key_in_log_time_and_polls_cancellation() {
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let budget = Budget::unlimited();
        let base = Arc::new(
            crate::facts::Base::new(snap.clone(), &[sparkles_core::id::Id::DEFAULT_GRAPH]).unwrap(),
        );
        let terms = Terms::new_in(snap, &budget).unwrap();
        let p0 = terms
            .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/p0",
            )))
            .unwrap();
        let p1 = terms
            .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "http://ex.org/p1",
            )))
            .unwrap();
        let mut g = Graph::with_base_in(base, &budget).unwrap();
        let ds = g.len();
        // 5,000 rows all sharing a single hot join key `100` on `p0`, plus 1 row on `p1`.
        let mut batch: Vec<Triple> = (0..5_000u64).map(|i| [100, p0, 10_000 + i]).collect();
        batch.push([100, p1, 20_000]);
        g.try_add_batch(batch).unwrap();
        let de = g.len();

        let rule = CRule {
            name: "hot".into(),
            nvars: 3,
            atoms: vec![
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(p0),
                    o: Slot::Var(1),
                },
                Atom {
                    s: Slot::Var(0),
                    p: Slot::Const(p1),
                    o: Slot::Var(2),
                },
            ],
            builtins: vec![],
            head: vec![CHead::Triple(Slot::Var(1), Slot::Const(p1), Slot::Var(2))],
        };
        let steps = vec![
            Step::Atom {
                atom: 0,
                lo: ds,
                hi: de,
            },
            Step::Atom {
                atom: 1,
                lo: 0,
                hi: de,
            },
        ];
        let spec = BinaryJoinSpec::detect(&g, &rule, &steps, None).expect("eligible");
        // Verify hot key produces a single key-group-aligned slice.
        let (slices, _) = spec.slices(&g, &budget, &|| false).unwrap();
        assert_eq!(slices.len(), 1);
        assert_eq!(slices[0].start, 0);
        assert_eq!(slices[0].end, 5_000);

        // Verify inner slice-loop polling cancels mid-slicing (entry & run-entry polls
        // return false; inner poll at slice 64 stops before finishing all ~70 slices).
        let mut g2 = Graph::with_base_in(
            Arc::new(
                crate::facts::Base::new(store.snapshot(), &[sparkles_core::id::Id::DEFAULT_GRAPH])
                    .unwrap(),
            ),
            &budget,
        )
        .unwrap();
        let ds2 = g2.len();
        let n_rows = (JOIN_CHUNK * 70) as u64;
        let mut batch2: Vec<Triple> = (0..n_rows).map(|i| [10_000 + i, p0, 20_000]).collect();
        batch2.push([10_000, p1, 30_000]);
        g2.try_add_batch(batch2).unwrap();
        let de2 = g2.len();
        let steps2 = vec![
            Step::Atom {
                atom: 0,
                lo: ds2,
                hi: de2,
            },
            Step::Atom {
                atom: 1,
                lo: 0,
                hi: de2,
            },
        ];
        let spec2 = BinaryJoinSpec::detect(&g2, &rule, &steps2, None).expect("eligible");
        let slice_polls = std::sync::atomic::AtomicUsize::new(0);
        let (stopped_slices, _) = spec2
            .slices(&g2, &budget, &|| {
                // Poll 1 = entry, Poll 2 = run loop entry, Poll 3 = inner while loop at tick 64.
                slice_polls.fetch_add(1, Ordering::Relaxed) >= 2
            })
            .unwrap();
        assert!(stopped_slices.is_empty());
        assert_eq!(
            slice_polls.load(Ordering::Relaxed),
            3,
            "entry (1) and run-entry (2) pass; inner loop poll (3) aborts mid-slicing"
        );
    }
}
