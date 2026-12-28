//! Sorted range and band joins over homogeneous certainly-bound inline integers.
//!
//! Two inputs that share no variable and are linked by one or more inequality FILTER
//! conjuncts (`<`, `<=`, `>`, `>=`, including two-sided bands like `?x >= ?a && ?x <= ?b`
//! and exact integer offsets like `?y >= ?x && ?y <= ?x + 10` or `?y - ?x <= 10`) would
//! otherwise form a Cartesian product before filtering.
//!
//! When the planner sees disjoint inputs whose inequality variables are certainly bound
//! on both sides (and no application callbacks are active), it plans [`Kind::RangeJoin`]
//! or [`Kind::RangeLeftJoin`]. At execution time, [`RangeIndex`] sorts the build side's
//! inline [`Tag::Int`] values (`i64`) in a memory-charged SoA index `(keys, rows)` and
//! places any non-`Tag::Int`, non-`UNDEF` build rows into a `loose` fallback slice.
//!
//! For each probe row:
//! - Any unbound (`Id::UNDEF`) probe bound variable yields zero candidates, because a
//!   top-level `Cmp` conjunct raises a `TypeError` and the `AND` condition cannot hold.
//! - Each inline `Tag::Int` probe bound tightens the exact mathematical integer interval
//!   `[lo, hi]` using `i128` arithmetic (zero overflow, zero rounding), and binary search
//!   selects only the matching build rows in `keys` plus `loose`.
//! - Any non-`Tag::Int` probe bound simply does not prune in its direction, falling back
//!   soundly to exact residual evaluation with zero false negatives.
//!
//! The full join condition is always evaluated on the surviving candidates via
//! `exec::condition_mask`, preserving exact SPARQL bag semantics, boundary equality,
//! mixed-type numeric promotion, and single-row unmatched `OPTIONAL` output.

use crate::error::{Error, Result};
use crate::id::Tag;
use crate::sparql::ctx::Ctx;
use crate::sparql::exec;
use crate::sparql::expr::{ArithOp, CmpOp, Expr};
use crate::sparql::join::hash::{Candidates, Join, Mode, NO_ROW};
use crate::sparql::plan::{FILTER_SELECTIVITY, Kind, Node, merge_dist};
use crate::sparql::query_memory::QueryMemoryLease;
use crate::sparql::table::{Table, VarId};
use crate::sparql::value::Value;
use std::mem::size_of;

/// Which side of the build integer value a bound restricts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundDir {
    /// `build_val >= probe_val + offset`
    Lower,
    /// `build_val <= probe_val + offset`
    Upper,
}

/// One inclusive integer bound on `build_var` derived from a top-level inequality
/// conjunct of the join condition.
///
/// Strict inequalities (`<`, `>`) are normalized to inclusive integer bounds (`<= ... - 1`,
/// `>= ... + 1`) using `i128` offsets so extreme `i64` constants never overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeBound {
    pub(crate) probe_var: VarId,
    pub(crate) dir: BoundDir,
    pub(crate) offset: i128,
}

/// Planner specification for [`Kind::RangeJoin`] and [`Kind::RangeLeftJoin`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeSpec {
    pub(crate) build_var: VarId,
    pub(crate) bounds: Vec<RangeBound>,
}

impl RangeSpec {
    /// Whether this specification constrains `build_var` on both sides (a range band).
    pub(crate) fn is_band(&self) -> bool {
        let mut has_lower = false;
        let mut has_upper = false;
        for b in &self.bounds {
            match b.dir {
                BoundDir::Lower => has_lower = true,
                BoundDir::Upper => has_upper = true,
            }
        }
        has_lower && has_upper
    }

    /// Human-readable description of the indexed range bounds for EXPLAIN output.
    pub(crate) fn display(&self, ctx: &Ctx) -> String {
        let bname = ctx.var_name(self.build_var);
        self.bounds
            .iter()
            .map(|b| {
                let pname = ctx.var_name(b.probe_var);
                let op = match b.dir {
                    BoundDir::Lower => ">=",
                    BoundDir::Upper => "<=",
                };
                if b.offset == 0 {
                    format!("?{bname} {op} ?{pname}")
                } else if b.offset > 0 {
                    format!("?{bname} {op} ?{pname} + {}", b.offset)
                } else {
                    format!("?{bname} {op} ?{pname} - {}", -b.offset)
                }
            })
            .collect::<Vec<_>>()
            .join(" && ")
    }
}

/// Extract an exact `xsd:integer` constant (`i64`) from a constant expression.
/// Refuses non-integer numerics (decimal/float/double), division (which produces
/// `xsd:decimal` in SPARQL), overflow beyond `i64`, and non-literals.
fn const_int(e: &Expr) -> Option<i64> {
    match e {
        Expr::Const(id) if id.tag() == Tag::Int => Some(id.as_i64()),
        Expr::Lit(_, Value::Integer(n)) => Some(i64::from(*n)),
        Expr::Pos(inner) => const_int(inner),
        Expr::Neg(inner) => const_int(inner)?.checked_neg(),
        Expr::Arith(a, b, op) => {
            let x = const_int(a)?;
            let y = const_int(b)?;
            match op {
                ArithOp::Add => x.checked_add(y),
                ArithOp::Sub => x.checked_sub(y),
                ArithOp::Mul => x.checked_mul(y),
                ArithOp::Div | ArithOp::AvgDiv => None,
            }
        }
        _ => None,
    }
}

/// Maximum magnitude of accumulated constant offsets accepted during normalization.
/// Keeping offsets well within `i128` ensures `(probe_i64 as i128) + offset` can never
/// overflow.
const MAX_OFFSET_MAG: i128 = 1i128 << 100;

/// Parse `var`, `+var`, `var + c`, `c + var`, or `var - c` where `c` is an exact
/// `xsd:integer` constant.
fn var_plus_const(e: &Expr) -> Option<(VarId, i128)> {
    match e {
        Expr::Var(v) => Some((*v, 0)),
        Expr::Pos(inner) => var_plus_const(inner),
        Expr::Arith(a, b, ArithOp::Add) => {
            if let Some((v, off)) = var_plus_const(a)
                && let Some(c) = const_int(b)
            {
                let sum = off.checked_add(c as i128)?;
                return (sum.abs() <= MAX_OFFSET_MAG).then_some((v, sum));
            }
            if let Some((v, off)) = var_plus_const(b)
                && let Some(c) = const_int(a)
            {
                let sum = off.checked_add(c as i128)?;
                return (sum.abs() <= MAX_OFFSET_MAG).then_some((v, sum));
            }
            None
        }
        Expr::Arith(a, b, ArithOp::Sub) => {
            let (v, off) = var_plus_const(a)?;
            let c = const_int(b)?;
            let diff = off.checked_sub(c as i128)?;
            (diff.abs() <= MAX_OFFSET_MAG).then_some((v, diff))
        }
        _ => None,
    }
}

/// Parse `(v_left - v_right) + c` where `v_left` and `v_right` are variables and `c` is
/// an optional exact integer constant.
fn var_minus_var_plus_const(e: &Expr) -> Option<(VarId, VarId, i128)> {
    match e {
        Expr::Pos(inner) => var_minus_var_plus_const(inner),
        Expr::Arith(a, b, ArithOp::Sub) => {
            if let (Some((va, off_a)), Some((vb, off_b))) = (var_plus_const(a), var_plus_const(b)) {
                let off = off_a.checked_sub(off_b)?;
                return (off.abs() <= MAX_OFFSET_MAG).then_some((va, vb, off));
            }
            if let Some((va, vb, off)) = var_minus_var_plus_const(a)
                && let Some(c) = const_int(b)
            {
                let diff = off.checked_sub(c as i128)?;
                return (diff.abs() <= MAX_OFFSET_MAG).then_some((va, vb, diff));
            }
            None
        }
        Expr::Arith(a, b, ArithOp::Add) => {
            if let Some((va, vb, off)) = var_minus_var_plus_const(a)
                && let Some(c) = const_int(b)
            {
                let sum = off.checked_add(c as i128)?;
                return (sum.abs() <= MAX_OFFSET_MAG).then_some((va, vb, sum));
            }
            if let Some((va, vb, off)) = var_minus_var_plus_const(b)
                && let Some(c) = const_int(a)
            {
                let sum = off.checked_add(c as i128)?;
                return (sum.abs() <= MAX_OFFSET_MAG).then_some((va, vb, sum));
            }
            None
        }
        _ => None,
    }
}

/// Flip a comparison operator when swapping its operands.
fn flip_cmp(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
    }
}

/// Normalize a single `Expr::Cmp(lhs, rhs, op)` into `(v1, v2, op, k)` representing the
/// exact integer inequality `v1 - v2 <op> k`.
fn normalize_diff_cmp(lhs: &Expr, rhs: &Expr, op: CmpOp) -> Option<(VarId, VarId, CmpOp, i128)> {
    // Form 1: (v1 + c1) op (v2 + c2)  <=>  v1 - v2 op (c2 - c1)
    if let (Some((v1, c1)), Some((v2, c2))) = (var_plus_const(lhs), var_plus_const(rhs)) {
        let k = c2.checked_sub(c1)?;
        return (k.abs() <= MAX_OFFSET_MAG).then_some((v1, v2, op, k));
    }
    // Form 2: (v1 - v2 + c1) op c2  <=>  v1 - v2 op (c2 - c1)
    if let Some((v1, v2, c1)) = var_minus_var_plus_const(lhs)
        && let Some(c2) = const_int(rhs)
    {
        let k = (c2 as i128).checked_sub(c1)?;
        return (k.abs() <= MAX_OFFSET_MAG).then_some((v1, v2, op, k));
    }
    // Form 3: c1 op (v1 - v2 + c2)  <=>  v1 - v2 (flip op) (c1 - c2)
    if let Some(c1) = const_int(lhs)
        && let Some((v1, v2, c2)) = var_minus_var_plus_const(rhs)
    {
        let k = (c1 as i128).checked_sub(c2)?;
        return (k.abs() <= MAX_OFFSET_MAG).then_some((v1, v2, flip_cmp(op), k));
    }
    None
}

/// Extract `(build_var, RangeBound)` from a single comparison conjunct when one variable
/// is certainly bound on `probe` and the other is certainly bound on `build`.
fn extract_cmp_bound(
    lhs: &Expr,
    rhs: &Expr,
    op: CmpOp,
    probe: &Node,
    build: &Node,
) -> Option<(VarId, RangeBound)> {
    let (v1, v2, op, k) = normalize_diff_cmp(lhs, rhs, op)?;
    if v1 == v2 {
        return None;
    }
    let (build_var, probe_var, dir, offset) =
        if build.certain.contains(&v1) && probe.certain.contains(&v2) {
            // v1 (build) - v2 (probe) <op> k  <=>  build <op> probe + k
            let (dir, offset) = match op {
                CmpOp::Ge => (BoundDir::Lower, k),
                CmpOp::Gt => (BoundDir::Lower, k.checked_add(1)?),
                CmpOp::Le => (BoundDir::Upper, k),
                CmpOp::Lt => (BoundDir::Upper, k.checked_sub(1)?),
            };
            (v1, v2, dir, offset)
        } else if probe.certain.contains(&v1) && build.certain.contains(&v2) {
            // v1 (probe) - v2 (build) <op> k  <=>  build (flip op) probe - k
            let neg_k = k.checked_neg()?;
            let (dir, offset) = match op {
                CmpOp::Ge => (BoundDir::Upper, neg_k),
                CmpOp::Gt => (BoundDir::Upper, neg_k.checked_sub(1)?),
                CmpOp::Le => (BoundDir::Lower, neg_k),
                CmpOp::Lt => (BoundDir::Lower, neg_k.checked_add(1)?),
            };
            (v2, v1, dir, offset)
        } else {
            return None;
        };
    Some((
        build_var,
        RangeBound {
            probe_var,
            dir,
            offset,
        },
    ))
}

/// Whether evaluating `node` can be observed from outside the query (e.g. extension
/// callbacks, `se:cacheRm()`, `RAND()`, `SERVICE`, or observable subexpressions), so
/// skipping it when the probe side is empty would change observable behavior.
pub(crate) fn node_observable(ctx: &Ctx, node: &Node) -> bool {
    if ctx.calls_extensions {
        return true;
    }
    let own = match &node.kind {
        Kind::Service { .. }
        | Kind::BoundService(_)
        | Kind::ViewRead(_)
        | Kind::AlgoCall(_)
        | Kind::PathSearch(_)
        | Kind::HistoryChanges(_)
        | Kind::RegisteredProperty(_)
        | Kind::PropertyFn(_) => true,
        Kind::Lateral(l) => {
            l.service.is_some()
                || crate::sparql::cursor::pattern_observable(&l.pattern)
                || l.optional
                    .as_ref()
                    .and_then(Option::as_ref)
                    .is_some_and(|e| {
                        let pat = spargebra::algebra::GraphPattern::Filter {
                            expr: e.clone(),
                            inner: Box::new(spargebra::algebra::GraphPattern::Bgp {
                                patterns: Vec::new(),
                            }),
                        };
                        crate::sparql::cursor::pattern_observable(&pat)
                    })
        }
        _ => crate::sparql::cursor::own_exprs(&node.kind)
            .into_iter()
            .any(|e| crate::sparql::exprcache::observable(ctx, e).is_some()),
    };
    own || node.children.iter().any(|c| node_observable(ctx, c))
}

/// Count eligible bounds targeting `target_build_var` in `e` with zero heap allocations,
/// updating `(has_lower, has_upper, count)`.
fn count_expr_bounds_for_var(
    e: &Expr,
    probe: &Node,
    build: &Node,
    target_build_var: VarId,
    has_lower: &mut bool,
    has_upper: &mut bool,
    count: &mut usize,
) {
    match e {
        Expr::And(a, b) => {
            count_expr_bounds_for_var(
                a,
                probe,
                build,
                target_build_var,
                has_lower,
                has_upper,
                count,
            );
            count_expr_bounds_for_var(
                b,
                probe,
                build,
                target_build_var,
                has_lower,
                has_upper,
                count,
            );
        }
        Expr::Cmp(lhs, rhs, op) => {
            if let Some((build_var, bound)) = extract_cmp_bound(lhs, rhs, *op, probe, build)
                && build_var == target_build_var
            {
                match bound.dir {
                    BoundDir::Lower => *has_lower = true,
                    BoundDir::Upper => *has_upper = true,
                }
                *count += 1;
            }
        }
        _ => {}
    }
}

/// Collect eligible bounds targeting `target_build_var` from `e` into `out` (pre-allocated
/// to at least the count reported by [`count_expr_bounds_for_var`]).
fn collect_expr_bounds_for_var(
    e: &Expr,
    probe: &Node,
    build: &Node,
    target_build_var: VarId,
    out: &mut Vec<RangeBound>,
) {
    match e {
        Expr::And(a, b) => {
            collect_expr_bounds_for_var(a, probe, build, target_build_var, out);
            collect_expr_bounds_for_var(b, probe, build, target_build_var, out);
        }
        Expr::Cmp(lhs, rhs, op) => {
            if let Some((build_var, bound)) = extract_cmp_bound(lhs, rhs, *op, probe, build)
                && build_var == target_build_var
                && !out.contains(&bound)
            {
                out.push(bound);
            }
        }
        _ => {}
    }
}

/// Zero-allocation summary of the best range target for one `(probe, build)` orientation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RangePlanChoice {
    pub(crate) swap: bool,
    pub(crate) build_var: VarId,
    pub(crate) is_band: bool,
    pub(crate) max_bounds: usize,
}

fn best_target_in_exprs<'a>(
    exprs: impl Iterator<Item = &'a Expr> + Clone,
    probe: &Node,
    build: &Node,
    swap: bool,
) -> Option<RangePlanChoice> {
    let mut best: Option<RangePlanChoice> = None;
    for &bv in &build.certain {
        let (mut has_lower, mut has_upper, mut count) = (false, false, 0usize);
        for e in exprs.clone() {
            count_expr_bounds_for_var(
                e,
                probe,
                build,
                bv,
                &mut has_lower,
                &mut has_upper,
                &mut count,
            );
        }
        if count == 0 {
            continue;
        }
        let cand = RangePlanChoice {
            swap,
            build_var: bv,
            is_band: has_lower && has_upper,
            max_bounds: count,
        };
        let better =
            best.is_none_or(|cur| (cand.is_band, cand.max_bounds) > (cur.is_band, cur.max_bounds));
        if better {
            best = Some(cand);
        }
    }
    best
}

/// Select the best `(build_var, max_bounds)` for a fixed `(probe, build)` orientation from
/// one expression with zero heap allocations (used by `OPTIONAL` left joins so checked
/// planning can admit `RangeBound` storage before allocating it).
pub(crate) fn plan_expr_range(expr: &Expr, probe: &Node, build: &Node) -> Option<RangePlanChoice> {
    best_target_in_exprs(std::iter::once(expr), probe, build, false)
}

/// Materialize a [`RangeSpec`] for a previously chosen [`RangePlanChoice`] from one
/// expression using a single exact-capacity `Vec<RangeBound>` allocation.
pub(crate) fn build_expr_range_spec(
    expr: &Expr,
    probe: &Node,
    build: &Node,
    choice: RangePlanChoice,
) -> RangeSpec {
    let mut bounds = Vec::with_capacity(choice.max_bounds);
    collect_expr_bounds_for_var(expr, probe, build, choice.build_var, &mut bounds);
    RangeSpec {
        build_var: choice.build_var,
        bounds,
    }
}

/// Select the best orientation and `(build_var, max_bounds)` for an inner join of disjoint
/// components `a` and `b` across all bound `filters`, with zero heap allocations.
pub(crate) fn plan_inner_range(
    filters: &[Expr],
    a: &Node,
    b: &Node,
    bound: impl Fn(&Expr) -> bool,
) -> Option<RangePlanChoice> {
    let ab = best_target_in_exprs(filters.iter().filter(|f| bound(f)), a, b, false);
    let ba = best_target_in_exprs(filters.iter().filter(|f| bound(f)), b, a, true);
    match (ab, ba) {
        (None, None) => None,
        (Some(c), None) | (None, Some(c)) => Some(c),
        (Some(c_ab), Some(c_ba)) => {
            if c_ab.is_band != c_ba.is_band {
                Some(if c_ab.is_band { c_ab } else { c_ba })
            } else if a.est >= b.est {
                Some(c_ab)
            } else {
                Some(c_ba)
            }
        }
    }
}

/// Materialize a [`RangeSpec`] for a previously chosen inner-join [`RangePlanChoice`]
/// from the combined `expr` using a single exact-capacity `Vec<RangeBound>` allocation.
pub(crate) fn build_inner_range_spec(
    expr: &Expr,
    probe: &Node,
    build: &Node,
    choice: RangePlanChoice,
) -> RangeSpec {
    build_expr_range_spec(expr, probe, build, choice)
}

/// Extract the best [`RangeSpec`] for a fixed `(probe, build)` orientation from one
/// expression (convenience wrapper used in tests).
#[cfg(test)]
pub(crate) fn range_spec_for_expr(expr: &Expr, probe: &Node, build: &Node) -> Option<RangeSpec> {
    let choice = plan_expr_range(expr, probe, build)?;
    Some(build_expr_range_spec(expr, probe, build, choice))
}

/// Choose the best orientation and [`RangeSpec`] for an inner join (convenience wrapper
/// used in tests).
#[cfg(test)]
pub(crate) fn select_inner_range(
    filters: &[Expr],
    a: &Node,
    b: &Node,
    bound: impl Fn(&Expr) -> bool,
) -> Option<(bool, RangeSpec)> {
    let choice = plan_inner_range(filters, a, b, &bound)?;
    let (probe, build) = if choice.swap { (b, a) } else { (a, b) };
    let mut bounds = Vec::with_capacity(choice.max_bounds);
    for f in filters.iter().filter(|f| bound(f)) {
        collect_expr_bounds_for_var(f, probe, build, choice.build_var, &mut bounds);
    }
    Some((
        choice.swap,
        RangeSpec {
            build_var: choice.build_var,
            bounds,
        },
    ))
}

/// Plan an `OPTIONAL` left join indexed on `spec.build_var` (`r` is built, `l` is probed).
pub(crate) fn range_left_join(l: Node, r: Node, expr: Expr, spec: RangeSpec, ctx: &Ctx) -> Node {
    let sel = if spec.is_band() { 0.05 } else { 0.25 };
    let est = (l.est * r.est * sel).max(l.est);
    let mut vars = l.vars.clone();
    vars.extend(r.vars.iter().filter(|v| !l.vars.contains(v)));
    let desc = format!("on {} filter {}", spec.display(ctx), expr.display(ctx));
    let dist = merge_dist(&l, &r, est, None);
    let log_r = r.est.max(2.0).log2();
    let base = r.est * log_r + l.est * log_r;
    Node {
        kind: Kind::RangeLeftJoin { expr, spec },
        vars,
        certain: l.certain.clone(),
        sorted: Vec::new(),
        est,
        cost: l.cost + r.cost + base + est,
        dist,
        desc,
        children: vec![l, r],
    }
}

/// Plan an inner range join indexed on `spec.build_var` (`build` is built, `probe` is probed).
pub(crate) fn range_inner_join(
    probe: Node,
    build: Node,
    expr: Expr,
    spec: RangeSpec,
    ctx: &Ctx,
) -> Node {
    let sel = if spec.is_band() { 0.05 } else { 0.25 };
    let joined = (probe.est * build.est * sel).max(1.0);
    let conjuncts = expr.conjunct_count().max(spec.bounds.len()).max(1);
    let extra = conjuncts.saturating_sub(spec.bounds.len());
    let est = (joined * FILTER_SELECTIVITY.powi(extra as i32)).max(1.0);
    let mut vars = probe.vars.clone();
    vars.extend(build.vars.iter().filter(|v| !probe.vars.contains(v)));
    let mut certain = probe.certain.clone();
    certain.extend(build.certain.iter().filter(|v| !probe.certain.contains(v)));
    let desc = format!("on {} filter {}", spec.display(ctx), expr.display(ctx));
    let dist = merge_dist(&probe, &build, est, None);
    let log_b = build.est.max(2.0).log2();
    let base = build.est * log_b + probe.est * log_b;
    Node {
        kind: Kind::RangeJoin { expr, spec },
        vars,
        certain,
        sorted: Vec::new(),
        est,
        cost: probe.cost + build.cost + base + joined + est,
        dist,
        desc,
        children: vec![probe, build],
    }
}

/// Resolved bound referencing a concrete column index on the probe table.
#[derive(Clone, Copy, Debug)]
struct ResolvedBound {
    probe_col: usize,
    dir: BoundDir,
    offset: i128,
}

/// Backing storage of a built [`RangeIndex`].
enum RangeData {
    /// Build table has zero non-`UNDEF` rows on `build_var`.
    Empty,
    /// Build table has zero `Tag::Int` rows on `build_var`; fall back to scanning all
    /// build rows without allocating any index memory.
    FallbackAll(usize),
    /// SoA sorted inline integer keys, parallel build row indices, resolved probe bounds,
    /// and non-integer fallback build row indices. All heap allocations live under `_lease`.
    Sorted {
        bounds: Vec<ResolvedBound>,
        keys: Vec<i64>,
        rows: Vec<u32>,
        loose: Vec<u32>,
    },
}

/// Sorted integer range/band index over the build table of a [`Kind::RangeJoin`] or
/// [`Kind::RangeLeftJoin`].
///
/// All heap allocations (including resolved bounds and the temporary sort array peak) are
/// pre-admitted via [`Ctx::memory_lease`] against the query memory pool before allocation,
/// and resized down to the steady-state retained footprint once construction finishes.
pub(crate) struct RangeIndex {
    data: RangeData,
    _lease: Option<QueryMemoryLease>,
}

impl RangeIndex {
    /// Build a sorted integer range index over `build` for `spec`.
    ///
    /// Returns `Ok(None)` if any referenced variable column is missing from `probe_vars`
    /// or `build`, signaling the caller to fall back to the generic join path.
    pub(crate) fn new(
        ctx: &Ctx,
        build: &Table,
        probe_vars: &[VarId],
        spec: &RangeSpec,
    ) -> Result<Option<Self>> {
        let Some(build_col) = build.col_of(spec.build_var) else {
            return Ok(None);
        };
        if spec.bounds.is_empty()
            || !spec
                .bounds
                .iter()
                .all(|b| probe_vars.contains(&b.probe_var))
        {
            return Ok(None);
        }
        u32::try_from(build.len)
            .ok()
            .filter(|&n| n < NO_ROW)
            .ok_or_else(|| Error::invalid("a range join build input has too many rows"))?;

        let values = &build.cols[build_col];
        let mut int_count = 0usize;
        let mut loose_count = 0usize;
        for (i, &id) in values.iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            if id.is_undef() {
                continue;
            }
            if id.tag() == Tag::Int {
                int_count += 1;
            } else {
                loose_count += 1;
            }
        }

        if int_count == 0 {
            let data = if loose_count == 0 {
                RangeData::Empty
            } else {
                RangeData::FallbackAll(values.len())
            };
            return Ok(Some(Self { data, _lease: None }));
        }

        let bounds_bytes = checked_mul_bytes(ctx, spec.bounds.len(), size_of::<ResolvedBound>())?;
        let pairs_bytes = checked_mul_bytes(ctx, int_count, size_of::<(i64, u32)>())?;
        let keys_bytes = checked_mul_bytes(ctx, int_count, size_of::<i64>())?;
        let rows_bytes = checked_mul_bytes(ctx, int_count, size_of::<u32>())?;
        let loose_bytes = checked_mul_bytes(ctx, loose_count, size_of::<u32>())?;
        let peak_bytes = pairs_bytes
            .saturating_add(keys_bytes)
            .saturating_add(rows_bytes)
            .saturating_add(loose_bytes)
            .saturating_add(bounds_bytes)
            .saturating_add(1024);
        let mut lease = ctx.memory_lease(peak_bytes)?;

        let mut bounds: Vec<ResolvedBound> = Vec::with_capacity(spec.bounds.len());
        for b in &spec.bounds {
            let probe_col = probe_vars
                .iter()
                .position(|v| *v == b.probe_var)
                .expect("validated probe column");
            bounds.push(ResolvedBound {
                probe_col,
                dir: b.dir,
                offset: b.offset,
            });
        }
        let mut pairs: Vec<(i64, u32)> = Vec::with_capacity(int_count);
        let mut loose: Vec<u32> = Vec::with_capacity(loose_count);
        for (row, &id) in values.iter().enumerate() {
            if row.is_multiple_of(1024) {
                ctx.check()?;
            }
            if id.is_undef() {
                continue;
            }
            if id.tag() == Tag::Int {
                pairs.push((id.as_i64(), row as u32));
            } else {
                loose.push(row as u32);
            }
        }

        checked_sort_pairs(ctx, &mut pairs)?;

        let mut keys: Vec<i64> = Vec::with_capacity(int_count);
        let mut rows: Vec<u32> = Vec::with_capacity(int_count);
        for (i, &(k, r)) in pairs.iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            keys.push(k);
            rows.push(r);
        }
        let actual_bounds_bytes =
            (bounds.capacity() as u64).saturating_mul(size_of::<ResolvedBound>() as u64);
        debug_assert!(
            (pairs.capacity() as u64 * size_of::<(i64, u32)>() as u64
                + keys.capacity() as u64 * size_of::<i64>() as u64
                + rows.capacity() as u64 * size_of::<u32>() as u64
                + loose.capacity() as u64 * size_of::<u32>() as u64
                + actual_bounds_bytes)
                <= peak_bytes
        );
        drop(pairs);

        let retained_bytes = (keys.capacity() as u64)
            .saturating_mul(size_of::<i64>() as u64)
            .saturating_add((rows.capacity() as u64).saturating_mul(size_of::<u32>() as u64))
            .saturating_add((loose.capacity() as u64).saturating_mul(size_of::<u32>() as u64))
            .saturating_add(actual_bounds_bytes)
            .saturating_add(1024);
        lease.resize(ctx.mem_limit, retained_bytes)?;

        Ok(Some(Self {
            data: RangeData::Sorted {
                bounds,
                keys,
                rows,
                loose,
            },
            _lease: Some(lease),
        }))
    }

    /// The build rows that probe row `row` may satisfy under the range bounds.
    ///
    /// Guarantees zero false negatives: every build row that could satisfy all range
    /// conjuncts under SPARQL semantics is included in the returned candidate set.
    #[inline]
    pub(super) fn candidates<'a>(&'a self, probe: &Table, row: usize) -> Candidates<'a> {
        match &self.data {
            RangeData::Empty => Candidates::Keyed(&[], &[]),
            RangeData::FallbackAll(n) => Candidates::All(*n),
            RangeData::Sorted {
                bounds,
                keys,
                rows,
                loose,
            } => {
                let mut lo: Option<i128> = None;
                let mut hi: Option<i128> = None;
                for bound in bounds {
                    let id = probe.cols[bound.probe_col][row];
                    if id.is_undef() {
                        return Candidates::Keyed(&[], &[]);
                    }
                    if id.tag() == Tag::Int
                        && let Some(target) = (id.as_i64() as i128).checked_add(bound.offset)
                    {
                        match bound.dir {
                            BoundDir::Lower => {
                                lo = Some(lo.map_or(target, |cur| cur.max(target)));
                            }
                            BoundDir::Upper => {
                                hi = Some(hi.map_or(target, |cur| cur.min(target)));
                            }
                        }
                    }
                }
                if keys.is_empty() {
                    return Candidates::Keyed(&[], loose);
                }
                let min_key = *keys.first().expect("non-empty keys") as i128;
                let max_key = *keys.last().expect("non-empty keys") as i128;
                if let (Some(l), Some(h)) = (lo, hi)
                    && l > h
                {
                    return Candidates::Keyed(&[], loose);
                }
                if lo.is_some_and(|l| l > max_key) || hi.is_some_and(|h| h < min_key) {
                    return Candidates::Keyed(&[], loose);
                }
                let start = match lo {
                    Some(l) if l > min_key => {
                        let l = l as i64;
                        keys.partition_point(|&k| k < l)
                    }
                    _ => 0,
                };
                let end = match hi {
                    Some(h) if h < max_key => {
                        let h = h as i64;
                        start + keys[start..].partition_point(|&k| k <= h)
                    }
                    _ => keys.len(),
                };
                let matched = if start < end { &rows[start..end] } else { &[] };
                Candidates::Keyed(matched, loose)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn int_len(&self) -> usize {
        match &self.data {
            RangeData::Sorted { keys, .. } => keys.len(),
            _ => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn loose_len(&self) -> usize {
        match &self.data {
            RangeData::Sorted { loose, .. } => loose.len(),
            _ => 0,
        }
    }
}

fn checked_mul_bytes(ctx: &Ctx, count: usize, elem_bytes: usize) -> Result<u64> {
    (count as u64)
        .checked_mul(elem_bytes as u64)
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))
}

/// Eager execution of [`Kind::RangeJoin`] (`optional == false`) and
/// [`Kind::RangeLeftJoin`] (`optional == true`).
pub(crate) fn run_eager(
    ctx: &Ctx,
    l: &Table,
    r: &Table,
    expr: &Expr,
    spec: &RangeSpec,
    optional: bool,
    note: &mut Option<String>,
) -> Result<Table> {
    let lay = exec::layout(l, r);
    let generic = |note: &mut Option<String>| {
        if optional {
            exec::left_join(ctx, l, r, Some(expr), note)
        } else {
            let mut t = exec::cross(ctx, l, r)?;
            let keep = exec::condition_mask(ctx, &t, expr, None)?;
            t.filter_rows(&keep);
            Ok(t)
        }
    };
    if !lay.shared.is_empty() {
        return generic(note);
    }
    u32::try_from(l.len)
        .ok()
        .filter(|&n| n < NO_ROW)
        .ok_or_else(|| Error::invalid("a range join probe input has too many rows"))?;
    let Some(index) = RangeIndex::new(ctx, r, &l.vars, spec)? else {
        return generic(note);
    };
    let join = Join {
        mode: if optional {
            Mode::Optional
        } else {
            Mode::Inner
        },
        probe: l,
        build: r,
        shared: &[],
        index: None,
        members: None,
        probe_key_cols: None,
        equality: None,
        minus_skip: None,
        range: Some(&index),
    };
    let (li, rj, candidates, _pairs_charge) = exec::hash_condition(ctx, &join, &lay, expr)?;
    drop(index);
    let _out_charge = ctx.charge(exec::materialize_bytes(li.len(), lay.vars.len()))?;
    *note = Some(format!(
        "[range on ?{}: {} candidate pairs]",
        ctx.var_name(spec.build_var),
        candidates
    ));
    Ok(exec::materialize(l, r, &lay, &li, &rj))
}

// ---------------------------------------------------------------------------
// In-place cancellation-checked introsort for `(i64, u32)` build pairs
// ---------------------------------------------------------------------------

const SORT_CHECK_INTERVAL: usize = 2048;

#[inline]
fn sort_tick(check: &mut impl FnMut() -> Result<()>, cmp_count: &mut usize) -> Result<()> {
    *cmp_count += 1;
    if cmp_count.is_multiple_of(SORT_CHECK_INTERVAL) {
        check()?;
    }
    Ok(())
}

/// In-place, zero-heap-allocation, cancellation-checked introsort sorting `(key, row)`
/// ascending. Guarantees `O(n log n)` worst-case time via heapsort depth fallback and
/// deterministic ordering on duplicate keys via the `row` tiebreaker.
fn checked_sort_pairs(ctx: &Ctx, slice: &mut [(i64, u32)]) -> Result<()> {
    checked_sort_pairs_with(slice, &mut || ctx.check())
}

fn checked_sort_pairs_with(
    slice: &mut [(i64, u32)],
    check: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    check()?;
    let n = slice.len();
    if n <= 1 {
        return Ok(());
    }
    let max_depth = 2 * (usize::BITS - n.leading_zeros());
    let mut cmp_count = 0usize;
    introsort(check, slice, max_depth, &mut cmp_count)?;
    check()
}

fn introsort(
    check: &mut impl FnMut() -> Result<()>,
    mut slice: &mut [(i64, u32)],
    mut depth_limit: u32,
    cmp_count: &mut usize,
) -> Result<()> {
    while slice.len() > 16 {
        sort_tick(check, cmp_count)?;
        if depth_limit == 0 {
            return heapsort(check, slice, cmp_count);
        }
        depth_limit -= 1;

        let pivot = median_of_three(slice);
        let mut i = 0usize;
        let mut j = slice.len() - 1;
        loop {
            sort_tick(check, cmp_count)?;
            while slice[i] < pivot {
                sort_tick(check, cmp_count)?;
                i += 1;
            }
            while slice[j] > pivot {
                sort_tick(check, cmp_count)?;
                j -= 1;
            }
            if i >= j {
                break;
            }
            slice.swap(i, j);
            i += 1;
            j -= 1;
        }
        let split = j + 1;
        if split == 0 || split >= slice.len() {
            return heapsort(check, slice, cmp_count);
        }
        let (left, right) = slice.split_at_mut(split);
        if left.len() <= right.len() {
            introsort(check, left, depth_limit, cmp_count)?;
            slice = right;
        } else {
            introsort(check, right, depth_limit, cmp_count)?;
            slice = left;
        }
    }
    insertion_sort(check, slice, cmp_count)
}

#[inline]
fn median_of_three(slice: &mut [(i64, u32)]) -> (i64, u32) {
    let last = slice.len() - 1;
    let mid = slice.len() / 2;
    if slice[mid] < slice[0] {
        slice.swap(0, mid);
    }
    if slice[last] < slice[0] {
        slice.swap(0, last);
    }
    if slice[last] < slice[mid] {
        slice.swap(mid, last);
    }
    slice[mid]
}

fn insertion_sort(
    check: &mut impl FnMut() -> Result<()>,
    slice: &mut [(i64, u32)],
    cmp_count: &mut usize,
) -> Result<()> {
    for i in 1..slice.len() {
        sort_tick(check, cmp_count)?;
        let mut j = i;
        while j > 0 && slice[j] < slice[j - 1] {
            sort_tick(check, cmp_count)?;
            slice.swap(j, j - 1);
            j -= 1;
        }
    }
    Ok(())
}

fn heapsort(
    check: &mut impl FnMut() -> Result<()>,
    slice: &mut [(i64, u32)],
    cmp_count: &mut usize,
) -> Result<()> {
    fn sift(
        check: &mut impl FnMut() -> Result<()>,
        slice: &mut [(i64, u32)],
        mut root: usize,
        end: usize,
        cmp_count: &mut usize,
    ) -> Result<()> {
        while root < end / 2 {
            sort_tick(check, cmp_count)?;
            let mut child = root * 2 + 1;
            if child + 1 < end && slice[child] < slice[child + 1] {
                child += 1;
            }
            if slice[root] >= slice[child] {
                break;
            }
            slice.swap(root, child);
            root = child;
        }
        Ok(())
    }
    let n = slice.len();
    for root in (0..n / 2).rev() {
        sift(check, slice, root, n, cmp_count)?;
    }
    for end in (1..n).rev() {
        slice.swap(0, end);
        sift(check, slice, 0, end, cmp_count)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::Id;
    use crate::store::{Store, StoreOptions};

    fn dummy_node(vars: Vec<VarId>, certain: Vec<VarId>, est: f64) -> Node {
        Node {
            kind: Kind::Empty,
            vars,
            certain,
            sorted: Vec::new(),
            est,
            cost: est,
            dist: Default::default(),
            desc: String::new(),
            children: Vec::new(),
        }
    }

    fn int_const(n: i64) -> Expr {
        Expr::Const(Id::from_i64(n).unwrap())
    }

    #[test]
    fn normalizes_direct_and_offset_inequalities() {
        let probe = dummy_node(vec![0, 1], vec![0, 1], 100.0);
        let build = dummy_node(vec![2], vec![2], 50.0);

        // ?b >= ?a && ?b <= ?a + 10
        let band = Expr::And(
            Box::new(Expr::Cmp(
                Box::new(Expr::Var(2)),
                Box::new(Expr::Var(0)),
                CmpOp::Ge,
            )),
            Box::new(Expr::Cmp(
                Box::new(Expr::Var(2)),
                Box::new(Expr::Arith(
                    Box::new(Expr::Var(0)),
                    Box::new(int_const(10)),
                    ArithOp::Add,
                )),
                CmpOp::Le,
            )),
        );
        let spec = range_spec_for_expr(&band, &probe, &build).unwrap();
        assert_eq!(spec.build_var, 2);
        assert!(spec.is_band());
        assert_eq!(
            spec.bounds,
            vec![
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Lower,
                    offset: 0,
                },
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Upper,
                    offset: 10,
                },
            ]
        );

        // ?b - ?a > 3 && ?b - ?a < 9  =>  ?b >= ?a + 4 && ?b <= ?a + 8
        let diff_band = Expr::And(
            Box::new(Expr::Cmp(
                Box::new(Expr::Arith(
                    Box::new(Expr::Var(2)),
                    Box::new(Expr::Var(0)),
                    ArithOp::Sub,
                )),
                Box::new(int_const(3)),
                CmpOp::Gt,
            )),
            Box::new(Expr::Cmp(
                Box::new(Expr::Arith(
                    Box::new(Expr::Var(2)),
                    Box::new(Expr::Var(0)),
                    ArithOp::Sub,
                )),
                Box::new(int_const(9)),
                CmpOp::Lt,
            )),
        );
        let spec2 = range_spec_for_expr(&diff_band, &probe, &build).unwrap();
        assert_eq!(
            spec2.bounds,
            vec![
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Lower,
                    offset: 4,
                },
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Upper,
                    offset: 8,
                },
            ]
        );

        // Uncertain variable on either side is rejected.
        let uncertain_probe = dummy_node(vec![0, 1], vec![1], 100.0);
        assert!(range_spec_for_expr(&band, &uncertain_probe, &build).is_none());
        let uncertain_build = dummy_node(vec![2], vec![], 50.0);
        assert!(range_spec_for_expr(&band, &probe, &uncertain_build).is_none());
    }

    #[test]
    fn inner_range_prefers_two_sided_band_orientation() {
        // Side A has point ?x (var 0); side B has interval [?lo (1), ?hi (2)].
        let a = dummy_node(vec![0], vec![0], 10_000.0);
        let b = dummy_node(vec![1, 2], vec![1, 2], 100.0);
        let filters = vec![
            Expr::Cmp(Box::new(Expr::Var(0)), Box::new(Expr::Var(1)), CmpOp::Ge),
            Expr::Cmp(Box::new(Expr::Var(0)), Box::new(Expr::Var(2)), CmpOp::Le),
        ];
        // Even though A is larger, indexing A gives a two-sided band on ?x!
        let (swap, spec) = select_inner_range(&filters, &a, &b, |_| true).unwrap();
        assert!(swap, "should probe with B (?lo, ?hi) and build A (?x)");
        assert_eq!(spec.build_var, 0);
        assert!(spec.is_band());
    }

    #[test]
    fn range_index_handles_duplicates_boundaries_loose_and_undef() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let mut build = Table::new(vec![1]);
        // Rows: 0->5, 1->10, 2->5, 3->double(7.5), 4->UNDEF, 5->5, 6->20
        build.push_row(&[Id::from_i64(5).unwrap()]);
        build.push_row(&[Id::from_i64(10).unwrap()]);
        build.push_row(&[Id::from_i64(5).unwrap()]);
        build.push_row(&[Id::from_f64(7.5).unwrap()]);
        build.push_row(&[Id::UNDEF]);
        build.push_row(&[Id::from_i64(5).unwrap()]);
        build.push_row(&[Id::from_i64(20).unwrap()]);

        let spec = RangeSpec {
            build_var: 1,
            bounds: vec![
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Lower,
                    offset: 0,
                },
                RangeBound {
                    probe_var: 0,
                    dir: BoundDir::Upper,
                    offset: 5,
                },
            ],
        };
        let index = RangeIndex::new(&ctx, &build, &[0], &spec)
            .unwrap()
            .expect("valid index");
        assert_eq!(index.int_len(), 5);
        assert_eq!(index.loose_len(), 1);

        let mut probe = Table::new(vec![0]);
        probe.push_row(&[Id::from_i64(5).unwrap()]); // [5, 10]: int rows 0,2,5,1 + loose 3
        probe.push_row(&[Id::from_i64(6).unwrap()]); // [6, 11]: int rows 1 + loose 3
        probe.push_row(&[Id::from_i64(100).unwrap()]); // [100, 105]: no int rows + loose 3
        probe.push_row(&[Id::UNDEF]); // unbound -> 0 candidates
        probe.push_row(&[Id::from_f64(5.5).unwrap()]); // non-int -> all int rows + loose 3

        let collect = |row: usize| -> Vec<u32> {
            let c = index.candidates(&probe, row);
            (0..c.len()).map(|k| c.get(k)).collect()
        };
        assert_eq!(collect(0), vec![0, 2, 5, 1, 3]);
        assert_eq!(collect(1), vec![1, 3]);
        assert_eq!(collect(2), vec![3]);
        assert_eq!(collect(3), Vec::<u32>::new());
        assert_eq!(collect(4), vec![0, 2, 5, 1, 6, 3]);
    }

    #[test]
    fn checked_sort_sorts_skewed_and_reverse_inputs() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());

        // Reverse order
        let mut rev: Vec<(i64, u32)> = (0..5000).rev().map(|i| (i as i64, i as u32)).collect();
        checked_sort_pairs(&ctx, &mut rev).unwrap();
        assert!(rev.windows(2).all(|w| w[0] < w[1]));

        // All equal keys (skewed build)
        let mut skewed: Vec<(i64, u32)> = (0..5000).rev().map(|i| (42i64, i as u32)).collect();
        checked_sort_pairs(&ctx, &mut skewed).unwrap();
        assert!(skewed.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn range_index_refuses_tight_memory_budget() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 4096;
        let mut build = Table::new(vec![1]);
        for i in 0..2000 {
            build.push_row(&[Id::from_i64(i).unwrap()]);
        }
        let spec = RangeSpec {
            build_var: 1,
            bounds: vec![RangeBound {
                probe_var: 0,
                dir: BoundDir::Lower,
                offset: 0,
            }],
        };
        let err = RangeIndex::new(&ctx, &build, &[0], &spec)
            .err()
            .expect("tight memory limit must refuse index build");
        assert!(crate::sparql::ctx::is_memory_refusal(&err), "{err:?}");
    }

    #[test]
    fn empty_and_non_integer_builds_hold_no_lease_or_bounds() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let spec = RangeSpec {
            build_var: 1,
            bounds: vec![RangeBound {
                probe_var: 0,
                dir: BoundDir::Lower,
                offset: 0,
            }],
        };

        let empty_build = Table::new(vec![1]);
        let empty_idx = RangeIndex::new(&ctx, &empty_build, &[0], &spec)
            .unwrap()
            .expect("empty index");
        assert!(empty_idx._lease.is_none());
        assert!(matches!(empty_idx.data, RangeData::Empty));

        let mut non_int_build = Table::new(vec![1]);
        non_int_build.push_row(&[Id::from_f64(1.5).unwrap()]);
        non_int_build.push_row(&[Id::from_f64(2.5).unwrap()]);
        let fallback_idx = RangeIndex::new(&ctx, &non_int_build, &[0], &spec)
            .unwrap()
            .expect("fallback index");
        assert!(fallback_idx._lease.is_none());
        assert!(matches!(fallback_idx.data, RangeData::FallbackAll(2)));
    }

    #[test]
    fn checked_sort_honors_cancellation_mid_partition() {
        // Flip cancellation on the 3rd poll (after entry check and initial partition ticks)
        // while sorting a 16,384-element alternating array to prove partition loop iterations
        // actively poll cancellation mid-sort.
        let mut polls = 0usize;
        let mut pairs: Vec<(i64, u32)> = (0..16_384).map(|i| (i % 2, i as u32)).collect();
        let err = checked_sort_pairs_with(&mut pairs, &mut || {
            polls += 1;
            if polls >= 3 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        })
        .expect_err("mid-sort cancellation must abort cleanly");
        assert!(matches!(err, Error::Cancelled), "{err}");
        assert_eq!(polls, 3);
    }
}
