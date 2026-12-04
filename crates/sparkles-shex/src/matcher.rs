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
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use sparkles_core::id::Id;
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
    matches_with(shape, neigh, read, budget, acts)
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

pub(crate) fn matches_with<A: Acts>(
    shape: &ShapeIr,
    neigh: &Neigh,
    read: &dyn Fn(Id, TcId) -> Tri,
    budget: &mut Budget,
    acts: &mut A,
) -> anyhow::Result<Tri> {
    if neigh.closed_violation.is_some() {
        return Ok(Tri::False);
    }
    let arc_acts = shape.tcs.iter().any(|tc| !tc.sem_acts.is_empty())
        || shape.te.iter().any(|t| match t {
            Te::Tc(_) => false,
            Te::EachOf { acts, .. } | Te::OneOf { acts, .. } => !acts.is_empty(),
        });
    let verdict = if shape.class == ShapeClass::Flat && !arc_acts && is_flat(shape) {
        flat(shape, neigh, read)
    } else {
        general(shape, neigh, read, budget, acts, arc_acts)?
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
fn is_flat(shape: &ShapeIr) -> bool {
    let tcs_ok = |kids: &[TeId]| {
        kids.iter()
            .all(|k| matches!(shape.te[k.index()], Te::Tc(_)))
    };
    let root_ok = match shape.root {
        None => true,
        Some(r) => match &shape.te[r.index()] {
            Te::Tc(_) => true,
            Te::EachOf {
                kids,
                min: 1,
                max: Some(1),
                ..
            } => tcs_ok(kids),
            _ => false,
        },
    };
    root_ok && shape.preds.iter().all(|(_, _, tcs)| tcs.len() == 1)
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
fn flat(shape: &ShapeIr, neigh: &Neigh, read: &dyn Fn(Id, TcId) -> Tri) -> Tri {
    let mut unknown = false;
    for (e, (pred, _, tcs)) in shape.preds.iter().enumerate() {
        let tc = tcs[0];
        let t = &shape.tcs[tc.index()];
        let max = t.max.map_or(INF, u64::from);
        let extra = shape.extra.iter().any(|x| x == pred);
        // arcs that must be assigned to tc, and EXTRA arcs that may be
        let (mut sure, mut maybe) = (0u64, 0u64);
        for &v in neigh.values.get(e).map_or(&[][..], |v| v) {
            match cand(shape, read, v, tc) {
                Tri::True => sure += 1,
                Tri::Unknown => {
                    unknown = true;
                    if extra { maybe += 1 } else { sure += 1 }
                }
                Tri::False if extra => {}
                Tri::False => return Tri::False,
            }
            if sure > max {
                return Tri::False;
            }
        }
        if sure + maybe < u64::from(t.min) {
            return Tri::False;
        }
    }
    if unknown { Tri::Unknown } else { Tri::True }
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
    let mut classes: Vec<Class> = Vec::new();
    let mut unknown = false;
    for (e, (pred, _, tcs)) in shape.preds.iter().enumerate() {
        let extra = shape.extra.iter().any(|x| x == pred);
        for &v in neigh.values.get(e).map_or(&[][..], |v| v) {
            let mut opts: SmallVec<[u32; 4]> = SmallVec::new();
            let mut sure = false;
            for &tc in tcs {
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
                match classes.iter_mut().find(|c| c.opts == opts) {
                    Some(c) => c.arcs.push((e as u32, v)),
                    None => classes.push(Class {
                        opts,
                        arcs: vec![(e as u32, v)],
                    }),
                }
            }
        }
    }
    let Some(root) = shape.root else {
        // no expression: no `preds`, so no arcs
        return Ok(if unknown { Tri::Unknown } else { Tri::True });
    };
    // caps (the drop choice is unbounded) and the minimum counts every match needs
    let mut cap: Vec<u64> = shape.max_occ.iter().map(|m| m.unwrap_or(INF)).collect();
    cap.resize(ntc, INF);
    cap.push(INF);
    let mut need = vec![0u64; ntc];
    min_need(shape, root, 1, &mut need);
    if (0..ntc).any(|t| fixed[t] > cap[t]) {
        return Ok(Tri::False);
    }
    // avail[ci * ntc + t]: the arcs of classes ci.. that may go to t
    let mut avail = vec![0u64; (classes.len() + 1) * ntc];
    for ci in (0..classes.len()).rev() {
        let (head, tail) = avail.split_at_mut((ci + 1) * ntc);
        head[ci * ntc..].copy_from_slice(&tail[..ntc]);
        for &o in &classes[ci].opts {
            if o != drop {
                head[ci * ntc + o as usize] += classes[ci].arcs.len() as u64;
            }
        }
    }
    if (0..ntc).any(|t| fixed[t] + avail[t] < need[t]) {
        return Ok(Tri::False);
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
        classes: &classes,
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

/// The least number of arcs of each constraint in any match: the product of the
/// minimum cardinalities from the constraint up to the root, 0 below a OneOf with
/// several branches.
fn min_need(shape: &ShapeIr, te: TeId, factor: u64, need: &mut [u64]) {
    match &shape.te[te.index()] {
        Te::Tc(tc) => {
            need[tc.index()] = factor.saturating_mul(u64::from(shape.tcs[tc.index()].min))
        }
        Te::EachOf { kids, min, .. } => {
            for &k in kids {
                min_need(shape, k, factor.saturating_mul(u64::from(*min)), need);
            }
        }
        Te::OneOf { kids, min, .. } => {
            let f = if kids.len() == 1 {
                factor.saturating_mul(u64::from(*min))
            } else {
                0
            };
            for &k in kids {
                min_need(shape, k, f, need);
            }
        }
    }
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
