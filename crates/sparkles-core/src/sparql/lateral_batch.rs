//! Batched and decorrelated execution for `LATERAL` subqueries and correlated `EXISTS`.
//!
//! Standard per-key `LATERAL` ([`super::lateral::run`]) and un-decorrelated `EXISTS`
//! ([`super::plan::eval_exists`]) run a full [`Planner::plan`] and inner execution for
//! every distinct outer key tuple. When the left input produces hundreds or thousands of
//! distinct keys, planning and cold per-key scans dominate runtime.
//!
//! This module eliminates per-key re-planning for pure, substitution-equivalent inner
//! bodies by building a charged key table `K` (in bounded chunks, grouped by bound-key
//! bitmask), planning the inner body **once** via [`Planner::plan_with_input_table`]
//! (reusing the compiled [`Node`] across chunks with [`Node::replace_input_table`]), and:
//!
//! 1. **Batched top-K per group (`LATERAL`)**: streams the inner result into per-key
//!    bounded [`TopK`] heaps (size `offset + limit`), preserving SPARQL `ORDER BY`
//!    semantics, `OFFSET`, `LIMIT 0`, deterministic ties, duplicate outer rows, empty and
//!    `OPTIONAL` groups, unbound keys, hidden sub-select variables, scoped `GRAPH`
//!    contexts, and `ORDER BY` expressions over outer variables.
//! 2. **Batched key-grouped `LATERAL`**: handles pure non-sliced / non-ordered `LATERAL`
//!    bodies (such as outer-filtered scans, `OPTIONAL`, `BIND`, and simple `GRAPH ?g`) in
//!    one batched plan instead of one plan per outer key.
//! 3. **Batched semi-join `EXISTS` / `NOT EXISTS`**: evaluates correlated `EXISTS`
//!    patterns that [`super::exists`] left to per-row evaluation (e.g., inequality or
//!    filter-only correlations, `OPTIONAL`, `UNION`, `BIND`, or selective outer key sets)
//!    via a single chunked `plan_with_input_table` semi-join, falling back cleanly to
//!    per-row evaluation on tight memory budgets or high estimated fanout.
//!
//! All key tables, grouping maps, per-key top-K heaps (including `SortKey` payloads),
//! and output growth are charged against the query memory pool (`Ctx::charge` /
//! `Materialized::reserve_rows`).

use super::ctx::{Charge, Ctx};
use super::cursor::collect_plan;
use super::expr::{ExistsSpec, Expr, Row, Val, ebv, eval, eval_charged};
use super::lateral::{LateralSpec, reserve_output};
use super::plan::{ActiveGraph, Node, Planner};
use super::sortkey::{Entry, Screen, SortKey, TopK, cmp_keys};
use super::table::{Materialized, Table, VarId};
use crate::algo::memory::bytes;
use crate::error::{BudgetKind, Error, Result};
use crate::id::{Id, Tag};
use crate::sparql::charged::IdMap;
use rustc_hash::FxHashSet;
use spargebra::algebra::{Expression, GraphPattern, OrderExpression, PropertyPathExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use std::sync::Arc;

/// Default maximum distinct outer keys per batched `LATERAL` chunk.
const DEFAULT_LATERAL_CHUNK_KEYS: usize = 4096;
/// Default maximum distinct outer keys per batched `EXISTS` chunk.
const DEFAULT_EXISTS_CHUNK_KEYS: usize = 512;
/// Minimum distinct outer keys in a bound-key mask before `EXISTS` batching triggers.
/// Smaller key counts are already cheap under per-row `eval_exists` early-stop (`limit 1`).
const BATCH_EXISTS_MIN_KEYS: usize = 4;

/// Execution statistics reported by [`super::lateral::run`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LateralRunStats {
    pub groups: usize,
    pub solutions: usize,
    pub plans: usize,
    pub batched: bool,
}

#[cfg(test)]
thread_local! {
    static FINALIZE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    static FORCE_STREAM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static INNER_BATCH_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// Tests: force pure per-key execution so differential tests compare batched vs per-key.
    pub(crate) static FORCE_PER_KEY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: total `Planner::plan` / `plan_with_input_table` calls performed by `LATERAL`.
    pub(crate) static LATERAL_PLANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: count of `LATERAL` invocations that executed through the batched kernel.
    pub(crate) static LATERAL_BATCH_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: count of `EXISTS` invocations answered by the batched semi-join kernel.
    pub(crate) static EXISTS_BATCH_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: total `plan_with_input_table` calls performed by batched `EXISTS`.
    pub(crate) static EXISTS_BATCH_PLANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: optional hook invoked at `pair_steps == 4096` inside high-fanout pair expansion.
    pub(crate) static PAIR_EXPAND_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

#[inline]
fn force_per_key() -> bool {
    #[cfg(test)]
    return FORCE_PER_KEY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

#[inline]
pub(super) fn note_lateral_plan() {
    #[cfg(test)]
    LATERAL_PLANS.with(|n| n.set(n.get() + 1));
}

#[inline]
fn note_lateral_batch_run() {
    #[cfg(test)]
    LATERAL_BATCH_RUNS.with(|n| n.set(n.get() + 1));
}

#[inline]
fn note_exists_batch_run() {
    #[cfg(test)]
    EXISTS_BATCH_RUNS.with(|n| n.set(n.get() + 1));
}

#[inline]
fn note_exists_batch_plan() {
    #[cfg(test)]
    EXISTS_BATCH_PLANS.with(|n| n.set(n.get() + 1));
}

// ------------------------------------------------------------------ AST analysis ------

/// Decomposed right-hand pattern of a batch-eligible `LATERAL`.
struct LateralShape<'a> {
    /// True when the right side is `OPTIONAL { <subselect/body> }` (empty left BGP).
    inner_optional: bool,
    /// Projected variables of the sub-select, if wrapped in `GP::Project`.
    proj_vars: Option<Vec<VarId>>,
    /// Slice `(offset, limit)` if wrapped in `GP::Slice`.
    slice: Option<(usize, Option<usize>)>,
    /// `ORDER BY` expressions if wrapped in `GP::OrderBy` (non-empty).
    order_exprs: Option<&'a [OrderExpression]>,
    /// Inner body planned once via `Planner::plan_with_input_table`.
    body: &'a GraphPattern,
    /// Keys from `spec.keys` visible to `body` (plus ambient `ActiveGraph::Var` if needed).
    /// Each entry is `(var_id, index_in_spec_keys)`.
    active_keys: Vec<(VarId, usize)>,
}

fn is_empty_bgp(gp: &GraphPattern) -> bool {
    matches!(gp, GraphPattern::Bgp { patterns } if patterns.is_empty())
}

fn has_property_functions(ctx: &Ctx, patterns: &[TriplePattern]) -> bool {
    if super::arqpf::has_calls(patterns) || super::propertyext::has_calls(ctx, patterns) {
        return true;
    }
    let geo_rewrite = super::georewrite::rewrite_enabled(ctx);
    patterns.iter().any(|triple| {
        if super::patternplan::is_has_predicate(&triple.predicate) {
            return true;
        }
        let NamedNodePattern::NamedNode(predicate) = &triple.predicate else {
            return false;
        };
        let iri = predicate.as_str();
        matches!(
            iri,
            super::arqpf::RDFS_MEMBER
                | super::textpf::TEXT_QUERY
                | super::textpf::TEXT_ENTITY
                | crate::vector::VECTOR_SEARCH
                | super::hybrid::HYBRID_SEARCH
                | super::svcfn::CACHE_LS
        ) || super::georewrite::computed_predicate(iri, geo_rewrite)
    })
}

fn path_zero_length(p: &PropertyPathExpression) -> bool {
    use PropertyPathExpression as PP;
    match p {
        PP::NamedNode(_) | PP::NegatedPropertySet(_) => false,
        PP::Reverse(a) | PP::OneOrMore(a) => path_zero_length(a),
        PP::Sequence(a, b) | PP::Alternative(a, b) => path_zero_length(a) || path_zero_length(b),
        PP::ZeroOrMore(_) | PP::ZeroOrOne(_) => true,
        PP::Range { path, min, .. } => *min == 0 || path_zero_length(path),
        PP::Distinct(a) | PP::Multi(a) | PP::Shortest(a) => path_zero_length(a),
    }
}

/// Which nested `EXISTS` a batched body may keep. One inside the body reads its row, so a
/// pattern without a key variable has the same solutions whether the keys were
/// substituted or joined. The graph variable of an ambient `GRAPH ?g` is a key that a
/// pattern reads without naming it.
struct Nested<'a> {
    ctx: &'a Ctx,
    /// `None` refuses every nested `EXISTS`
    keys: Option<&'a FxHashSet<VarId>>,
}

impl Nested<'_> {
    const fn none(ctx: &Ctx) -> Nested<'_> {
        Nested { ctx, keys: None }
    }

    fn requires_substitution(&self, e: &Expression) -> bool {
        use Expression as E;
        let any = |l: &[Expression]| l.iter().any(|e| self.requires_substitution(e));
        match e {
            E::Exists(p) => self
                .keys
                .is_none_or(|keys| pattern_mentions_any_var(self.ctx, p, keys)),
            // NOW is stable within a query, but keep time-dependent expressions out
            // of reusable templates along with nested substitutions.
            E::FunctionCall(spargebra::algebra::Function::Now, _) => true,
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => false,
            E::Or(a, b)
            | E::And(a, b)
            | E::Equal(a, b)
            | E::SameTerm(a, b)
            | E::Greater(a, b)
            | E::GreaterOrEqual(a, b)
            | E::Less(a, b)
            | E::LessOrEqual(a, b)
            | E::Add(a, b)
            | E::Subtract(a, b)
            | E::Multiply(a, b)
            | E::Divide(a, b) => self.requires_substitution(a) || self.requires_substitution(b),
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => self.requires_substitution(a),
            E::In(a, l) => self.requires_substitution(a) || any(l),
            E::If(a, b, c) => [a, b, c].into_iter().any(|e| self.requires_substitution(e)),
            E::FunctionCall(_, l) | E::Coalesce(l) => any(l),
        }
    }

    /// Whether `e` has one value per row however the keys were bound.
    fn admits(&self, e: &Expression) -> bool {
        super::exists::pure(e) && !self.requires_substitution(e)
    }
}

fn expr_mentions_any_var(ctx: &Ctx, e: &Expression, target: &FxHashSet<VarId>) -> bool {
    let mut found = false;
    let _ = super::plan::try_visit_expr_vars(e, &mut |name| {
        if target.contains(&ctx.var(name)) {
            found = true;
        }
        Ok::<(), std::convert::Infallible>(())
    });
    found
}

fn mentions_key_checked(ctx: &Ctx, gp: &GraphPattern, target: &FxHashSet<VarId>) -> Result<bool> {
    let mut found = false;
    let mut visited = 0usize;
    super::plan::try_visit_pattern_vars(gp, &mut |name| {
        if visited.is_multiple_of(256) {
            ctx.check()?;
        }
        visited += 1;
        found |= ctx.find_var(name).is_some_and(|id| target.contains(&id));
        Ok::<_, Error>(())
    })?;
    Ok(found)
}

fn pattern_mentions_any_var(ctx: &Ctx, gp: &GraphPattern, target: &FxHashSet<VarId>) -> bool {
    // Shape checks may conservatively decline on cancellation. Execution
    // checks the same context before it consumes a group.
    mentions_key_checked(ctx, gp, target).unwrap_or(true)
}

fn pattern_mentions_name(gp: &GraphPattern, needle: &str) -> bool {
    super::plan::try_visit_pattern_vars(gp, &mut |name| {
        if name == needle { Err(()) } else { Ok(()) }
    })
    .is_err()
}

/// Checks whether `inner` of `GRAPH ?gv { inner }` qualifies for Sparkles's single-plan
/// `simple_graph_group` (no per-graph branch explosion, exact named-graph domain).
fn simple_graph_inner(ctx: &Ctx, inner: &GraphPattern, gv_name: &str) -> bool {
    fn plain(ctx: &Ctx, gp: &GraphPattern) -> bool {
        match gp {
            GraphPattern::Bgp { patterns } => {
                !has_property_functions(ctx, patterns)
                    && !patterns.iter().any(|t| {
                        matches!(t.subject, TermPattern::Triple(_))
                            || matches!(t.object, TermPattern::Triple(_))
                    })
            }
            GraphPattern::Join { left, right } => plain(ctx, left) && plain(ctx, right),
            GraphPattern::Filter { inner, expr } => {
                plain(ctx, inner) && Nested::none(ctx).admits(expr)
            }
            _ => false,
        }
    }
    plain(ctx, inner) && !pattern_mentions_name(inner, gv_name)
}

/// Result of checking whether `body` is safe to plan once with `Planner::plan_with_input_table`.
struct BodyCheck {
    admitted: bool,
    /// True when every solution of `body` executes at least one mandatory triple scan
    /// directly under the ambient `ActiveGraph::Var`, guaranteeing exact named-graph
    /// domain filtering and binding of the ambient graph variable.
    binds_ambient_graph_var: bool,
}

fn check_body(
    ctx: &Ctx,
    nested: &Nested<'_>,
    gp: &GraphPattern,
    cur_graph_is_var: bool,
    active_key_set: &FxHashSet<VarId>,
    outer_const_set: &FxHashSet<VarId>,
) -> BodyCheck {
    use GraphPattern as GP;
    const REJECT: BodyCheck = BodyCheck {
        admitted: false,
        binds_ambient_graph_var: false,
    };
    match gp {
        GP::Bgp { patterns } => {
            if has_property_functions(ctx, patterns) {
                return REJECT;
            }
            for t in patterns {
                if matches!(t.subject, TermPattern::Triple(_))
                    || matches!(t.object, TermPattern::Triple(_))
                {
                    return REJECT;
                }
            }
            BodyCheck {
                admitted: true,
                binds_ambient_graph_var: cur_graph_is_var && !patterns.is_empty(),
            }
        }
        GP::Path {
            subject,
            path,
            object,
        } => {
            if cur_graph_is_var
                || path_zero_length(path)
                || matches!(subject, TermPattern::Triple(_))
                || matches!(object, TermPattern::Triple(_))
            {
                return REJECT;
            }
            BodyCheck {
                admitted: true,
                binds_ambient_graph_var: false,
            }
        }
        GP::Join { left, right } => {
            let l = check_body(
                ctx,
                nested,
                left,
                cur_graph_is_var,
                active_key_set,
                outer_const_set,
            );
            if !l.admitted {
                return REJECT;
            }
            let r = check_body(
                ctx,
                nested,
                right,
                cur_graph_is_var,
                active_key_set,
                outer_const_set,
            );
            if !r.admitted {
                return REJECT;
            }
            BodyCheck {
                admitted: true,
                binds_ambient_graph_var: l.binds_ambient_graph_var || r.binds_ambient_graph_var,
            }
        }
        GP::Filter { expr, inner } => {
            if !nested.admits(expr) {
                return REJECT;
            }
            check_body(
                ctx,
                nested,
                inner,
                cur_graph_is_var,
                active_key_set,
                outer_const_set,
            )
        }
        GP::Extend {
            inner,
            variable,
            expression,
        } => {
            if !nested.admits(expression) {
                return REJECT;
            }
            let v = ctx.var(variable.as_str());
            if active_key_set.contains(&v) || outer_const_set.contains(&v) {
                return REJECT;
            }
            check_body(
                ctx,
                nested,
                inner,
                cur_graph_is_var,
                active_key_set,
                outer_const_set,
            )
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if cur_graph_is_var {
                return REJECT;
            }
            if let Some(e) = expression
                && !nested.admits(e)
            {
                return REJECT;
            }
            let l = check_body(ctx, nested, left, false, active_key_set, outer_const_set);
            if !l.admitted {
                return REJECT;
            }
            let r = check_body(ctx, nested, right, false, active_key_set, outer_const_set);
            if !r.admitted {
                return REJECT;
            }
            // An OPTIONAL that names no key joins the row of its left side only, and
            // the planner leaves `K` out of it. `EXISTS` bodies keep the narrower rule.
            let right_touches_key = pattern_mentions_any_var(ctx, right, active_key_set)
                || expression
                    .as_ref()
                    .is_some_and(|e| expr_mentions_any_var(ctx, e, active_key_set));
            if !right_touches_key && nested.keys.is_none() {
                return REJECT;
            }
            BodyCheck {
                admitted: true,
                binds_ambient_graph_var: false,
            }
        }
        GP::Union { left, right } => {
            if cur_graph_is_var {
                return REJECT;
            }
            let l = check_body(ctx, nested, left, false, active_key_set, outer_const_set);
            if !l.admitted {
                return REJECT;
            }
            let r = check_body(ctx, nested, right, false, active_key_set, outer_const_set);
            if !r.admitted {
                return REJECT;
            }
            if !pattern_mentions_any_var(ctx, left, active_key_set)
                || !pattern_mentions_any_var(ctx, right, active_key_set)
            {
                return REJECT;
            }
            BodyCheck {
                admitted: true,
                binds_ambient_graph_var: false,
            }
        }
        GP::Graph { name, inner } => match name {
            NamedNodePattern::NamedNode(_) => {
                let inner_chk =
                    check_body(ctx, nested, inner, false, active_key_set, outer_const_set);
                BodyCheck {
                    admitted: inner_chk.admitted,
                    binds_ambient_graph_var: false,
                }
            }
            NamedNodePattern::Variable(gv) => {
                if !simple_graph_inner(ctx, inner, gv.as_str()) {
                    return REJECT;
                }
                BodyCheck {
                    admitted: true,
                    binds_ambient_graph_var: false,
                }
            }
        },
        // The keys are distinct and every one of them is a grouping variable, so joining
        // them inside the group neither merges two keys nor repeats a solution. An
        // aggregate that depends on the order of its input is left to the per-key path.
        GP::Group {
            inner,
            variables,
            aggregates,
        } => {
            use spargebra::algebra::{AggregateExpression as A, AggregateFunction as F};
            let grouped: FxHashSet<VarId> = variables.iter().map(|v| ctx.var(v.as_str())).collect();
            let plain = |(v, a): &(spargebra::term::Variable, A)| {
                let v = ctx.var(v.as_str());
                !active_key_set.contains(&v)
                    && !outer_const_set.contains(&v)
                    && match a {
                        A::CountSolutions { .. } => true,
                        A::FunctionCall {
                            name: F::Min | F::Max | F::Count,
                            expr,
                            ..
                        } => nested.admits(expr),
                        _ => false,
                    }
            };
            if cur_graph_is_var
                || nested.keys.is_none()
                || !active_key_set.iter().all(|k| grouped.contains(k))
                || !aggregates.iter().all(plain)
            {
                return REJECT;
            }
            check_body(ctx, nested, inner, false, active_key_set, outer_const_set)
        }
        _ => REJECT,
    }
}

/// Analyze a `LateralSpec` to determine if it can run through the batched kernel.
fn analyze_lateral<'a>(ctx: &Ctx, spec: &'a LateralSpec) -> Option<LateralShape<'a>> {
    use GraphPattern as GP;

    if force_per_key()
        || spec.service.is_some()
        || spec.unscoped
        || spec.optional.is_some()
        || spec.keys.is_empty()
        || spec.keys.len() > 64
        || ctx.calls_extensions
        || ctx
            .extensions
            .as_ref()
            .is_some_and(|r| r.references(&spec.pattern))
    {
        return None;
    }
    // Avoid subtle outer-constant override if a key shadows an enclosing constant.
    if spec.outer.iter().any(|(ov, _)| spec.keys.contains(ov)) {
        return None;
    }

    // 1. Peel optional wrapper: `LATERAL { OPTIONAL { ... } }`.
    let (inner_optional, mut cur) = match &spec.pattern {
        GP::LeftJoin {
            left,
            right,
            expression: None,
        } if is_empty_bgp(left) => (true, right.as_ref()),
        other => (false, other),
    };

    // 2. Optional outer Project (before Slice).
    let mut proj_vars: Option<Vec<VarId>> = None;
    if let GP::Project { inner, variables } = cur {
        proj_vars = Some(variables.iter().map(|v| ctx.var(v.as_str())).collect());
        cur = inner.as_ref();
    }

    // 3. Optional Slice (`LIMIT` / `OFFSET`).
    let mut slice: Option<(usize, Option<usize>)> = None;
    if let GP::Slice {
        inner,
        start,
        length,
    } = cur
    {
        slice = Some((*start, *length));
        cur = inner.as_ref();
    }

    // Reject DISTINCT / REDUCED directly under Slice to avoid dedup-vs-order subtleties.
    if matches!(cur, GP::Distinct { .. } | GP::Reduced { .. }) {
        return None;
    }

    // 4. Optional inner Project (directly under Slice; standard SPARQL sub-SELECT shape
    //    is `Slice(Project(OrderBy(body)))`).
    if proj_vars.is_none()
        && let GP::Project { inner, variables } = cur
    {
        proj_vars = Some(variables.iter().map(|v| ctx.var(v.as_str())).collect());
        cur = inner.as_ref();
    }

    // 5. Optional OrderBy.
    let mut order_exprs: Option<&'a [OrderExpression]> = None;
    if let GP::OrderBy { inner, expression } = cur {
        for oe in expression {
            let e = match oe {
                OrderExpression::Asc(e) | OrderExpression::Desc(e) => e,
            };
            if !Nested::none(ctx).admits(e) {
                return None;
            }
        }
        if !expression.is_empty() {
            order_exprs = Some(expression.as_slice());
        }
        cur = inner.as_ref();
    }

    let body = cur;

    // Determine which keys of `spec.keys` are active inside `body`.
    let graph_key = match spec.graph {
        ActiveGraph::Var(gv) if spec.keys.contains(&gv) => Some(gv),
        _ => None,
    };

    let mut active_keys: Vec<(VarId, usize)> = Vec::with_capacity(spec.keys.len());
    for (idx, &v) in spec.keys.iter().enumerate() {
        let visible_in_proj = proj_vars.as_ref().is_none_or(|pv| pv.contains(&v));
        if visible_in_proj || graph_key == Some(v) {
            active_keys.push((v, idx));
        }
    }
    if active_keys.is_empty() {
        return None;
    }

    // If `spec.graph` is `ActiveGraph::Var(gv)` and `Project` hides `gv`, ensure `body`
    // does not also mention `gv` as a user variable (which would be a fresh hidden var).
    if let (Some(gv), Some(pv)) = (graph_key, &proj_vars)
        && !pv.contains(&gv)
    {
        let gv_name = ctx.var_name(gv);
        if pattern_mentions_name(body, &gv_name) {
            return None;
        }
        if let Some(exprs) = order_exprs {
            let mut single = FxHashSet::default();
            single.insert(gv);
            if exprs.iter().any(|oe| {
                let e = match oe {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => e,
                };
                expr_mentions_any_var(ctx, e, &single)
            }) {
                return None;
            }
        }
    }

    let active_key_set: FxHashSet<VarId> = active_keys.iter().map(|&(v, _)| v).collect();
    let outer_const_set: FxHashSet<VarId> = spec.outer.iter().map(|&(v, _)| v).collect();

    let ambient_is_var = matches!(spec.graph, ActiveGraph::Var(_));
    let nested = Nested {
        ctx,
        keys: (!ambient_is_var).then_some(&active_key_set),
    };
    let chk = check_body(
        ctx,
        &nested,
        body,
        ambient_is_var,
        &active_key_set,
        &outer_const_set,
    );
    if !chk.admitted {
        return None;
    }
    if graph_key.is_some() && !chk.binds_ambient_graph_var {
        return None;
    }

    Some(LateralShape {
        inner_optional,
        proj_vars,
        slice,
        order_exprs,
        body,
        active_keys,
    })
}

// ------------------------------------------------------------ Key lookup helpers ------

enum KeyMap {
    One(IdMap<Id, usize>),
    Many(IdMap<Box<[Id]>, usize>),
}

impl KeyMap {
    fn build(
        ctx: &Ctx,
        key_vars: &[VarId],
        n: usize,
        key: impl Fn(usize, usize) -> Id,
        charge: &Charge<'_>,
    ) -> Result<(Self, Arc<Table>)> {
        let width = key_vars.len();
        let cells = n
            .checked_mul(width)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let mut layout = super::checked_layout::Layout::unchecked(false);
        layout.slots::<Table>(1)?;
        layout.add(2 * size_of::<usize>())?;
        layout.slots::<Vec<Id>>(width)?;
        layout.slots::<VarId>(width + 1)?;
        layout.slots::<Id>(cells)?;
        if width == 1 {
            layout.map::<Id, usize>(n)?;
        } else {
            layout.map::<Box<[Id]>, usize>(n)?;
            layout.slots::<Id>(cells)?;
        }
        charge.add(layout.bytes())?;
        let mut table = Table::new(key_vars.to_vec());
        for col in &mut table.cols {
            col.try_reserve_exact(n)
                .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        }
        // Read group keys directly. No allocation of an intermediate Vec<Vec<Id>>
        // and no second copy when the map owns a composite key.
        let map = if width == 1 {
            let mut m = IdMap::with_capacity_and_hasher(n, Default::default());
            for i in 0..n {
                if i.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let id = key(i, 0);
                table.cols[0].push(id);
                m.insert(id, i);
            }
            KeyMap::One(m)
        } else {
            let mut m = IdMap::with_capacity_and_hasher(n, Default::default());
            for i in 0..n {
                if i.is_multiple_of(64) {
                    ctx.check()?;
                }
                let mut ids = Vec::with_capacity(width);
                for (c, column) in table.cols.iter_mut().enumerate() {
                    let id = key(i, c);
                    column.push(id);
                    ids.push(id);
                }
                m.insert(ids.into_boxed_slice(), i);
            }
            KeyMap::Many(m)
        };
        table.len = n;

        // Sorting a single-column input table allows the planner to exploit merge/index
        // join orders while `KeyMap` still maps each key back to its exact `local_idx`.
        if width == 1 && n > 1 {
            table.cols[0].sort_unstable();
            table.sorted = key_vars.to_vec();
        }
        Ok((map, Arc::new(table)))
    }

    #[inline]
    fn get_row(
        &self,
        r: &Table,
        key_cols: &[usize],
        row: usize,
        scratch: &mut Vec<Id>,
    ) -> Option<usize> {
        match self {
            KeyMap::One(m) => m.get(&r.cols[key_cols[0]][row]).copied(),
            KeyMap::Many(m) => {
                scratch.clear();
                for &c in key_cols {
                    scratch.push(r.cols[c][row]);
                }
                m.get(scratch.as_slice()).copied()
            }
        }
    }
}

/// Keep the borrowed whole-plan kernel for inputs expected to fit in one
/// batch. A selective filter may hide a large join just below it.
fn stream_inner(ctx: &Ctx, node: &Node) -> Option<Arc<Ctx>> {
    fn large(node: &Node, rows: f64) -> bool {
        if node.est > rows {
            return true;
        }
        // A selective equijoin can read a large index without returning a
        // large batch. Keep looking below filters and Cartesian products.
        let lookup = matches!(&node.kind, super::plan::Kind::Join { keys, .. } if !keys.is_empty());
        node.children.iter().any(|c| {
            !(lookup && c.est <= 2.0 * rows && matches!(c.kind, super::plan::Kind::Scan(_)))
                && large(c, rows)
        })
    }
    #[cfg(test)]
    if FORCE_STREAM.get() {
        return ctx.shared();
    }
    let rows = super::CursorOptions::default().batch_rows as f64;
    large(node, rows).then(|| ctx.shared()).flatten()
}

/// Read one key chunk, retaining only the existence bit for each key. A
/// negative answer needs exhaustion, but all positive answers end the pull.
fn probe_exists(
    ctx: &Ctx,
    node: &Node,
    map: &KeyMap,
    vars: &[VarId],
    found: &mut [bool],
) -> Result<()> {
    let mut layout = super::checked_layout::Layout::unchecked(false);
    layout.slots::<usize>(vars.len())?;
    layout.slots::<Id>(vars.len())?;
    let _scratch = ctx.charge(layout.bytes())?;
    let mut key = Vec::with_capacity(vars.len());
    let mut missing = found.len();
    let mut probe = |rows: &Table| {
        check_batch(ctx)?;
        if rows.is_empty() {
            return Ok(false);
        }
        let cols = key_columns(rows, vars)?;
        for i in 0..rows.len() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            if let Some(group) = map.get_row(rows, &cols, i, &mut key)
                && !found[group]
            {
                found[group] = true;
                missing -= 1;
                if missing == 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    if let Some(shared) = stream_inner(ctx, node) {
        super::cursor::drain_until(&shared, node, &mut probe)
    } else {
        let (input, _) = collect_plan(ctx, node)?;
        let _held = if input.has_credit() {
            None
        } else {
            Some(ctx.charge(input.table.mem_bytes())?)
        };
        probe(&input.table)?;
        Ok(())
    }
}

fn key_columns(rows: &Table, vars: &[VarId]) -> Result<Vec<usize>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut cols = Vec::with_capacity(vars.len());
    for &v in vars {
        cols.push(
            rows.col_of(v)
                .ok_or_else(|| Error::invalid("missing batched correlation key"))?,
        );
    }
    Ok(cols)
}

// ------------------------------------------------------- Order-by key evaluation ------

enum OrderSource<'a> {
    Var(Option<&'a [Id]>),
    Expr(&'a Expr),
}

#[inline]
fn id_sort_key(ctx: &Ctx, id: Id) -> Result<(SortKey, Option<Charge<'_>>)> {
    // Numeric inline keys have no dictionary buffer to admit. Keep an owned
    // decode paid until the heap takes over its payload or rejects the row.
    if matches!(
        id.tag(),
        Tag::Int | Tag::Bool | Tag::Double | Tag::Decimal | Tag::Undef | Tag::Special
    ) {
        return Ok((SortKey::new(ctx.value(id)), None));
    }
    let decode = ctx.charge(0)?;
    let val = ctx.value_checked_into(id, &decode)?;
    let keep = (decode.bytes() > 0).then_some(decode);
    Ok((SortKey::new(val), keep))
}

fn eval_sort_key<'a>(
    ctx: &'a Ctx,
    source: &OrderSource<'_>,
    t: &Table,
    row_idx: usize,
    var_map: &[Option<usize>],
) -> Result<(SortKey, Option<Charge<'a>>)> {
    match source {
        OrderSource::Var(Some(col)) => id_sort_key(ctx, col[row_idx]),
        OrderSource::Var(None) => Ok((SortKey::NULL, None)),
        OrderSource::Expr(e) => match eval_charged(
            e,
            &Row {
                table: t,
                i: row_idx,
                map: var_map,
                dec: None,
                exists: None,
            },
            ctx,
        ) {
            Ok(charged) => match charged.val {
                Val::Id(id) => id_sort_key(ctx, id),
                Val::V(v) | Val::Dec(_, v) => Ok((SortKey::new(Some(v)), charged.charge)),
            },
            Err(_) => {
                if ctx.has_memory_failure() {
                    ctx.check()?;
                }
                Ok((SortKey::NULL, None))
            }
        },
    }
}

#[inline]
fn topk_entry_bytes(keys: &[SortKey]) -> u64 {
    // Cover Vec growth (including a live old buffer) and the positions
    // copied from the in-place heap while its entries are still live.
    let fixed = (4 * size_of::<Entry<usize>>() as u64)
        .saturating_add((keys.len() as u64).saturating_mul(std::mem::size_of::<SortKey>() as u64));
    let payload: u64 = keys.iter().map(SortKey::payload_bytes).sum();
    fixed.saturating_add(payload)
}

/// Estimated live heap bytes for `Vec<Vec<usize>>` row-index buckets.
#[inline]
fn per_group_index_bytes(per_group: &[Vec<usize>]) -> u64 {
    let outer = (per_group.len() as u64).saturating_mul(std::mem::size_of::<Vec<usize>>() as u64);
    let inner: u64 = per_group
        .iter()
        .map(|v| (v.capacity() as u64).saturating_mul(std::mem::size_of::<usize>() as u64))
        .sum();
    outer.saturating_add(inner).saturating_add(128)
}

/// A heap payload names a row in the original table for a whole input. For a
/// cursor it names an owned slot. The next winner takes the last evicted slot,
/// so even a descending sequence of replacements needs only one spare row.
fn save_row(
    ctx: &Ctx,
    kept: &mut Materialized<'_>,
    slot: usize,
    batch: &Table,
    row: usize,
) -> Result<()> {
    if slot == kept.table.len {
        if kept.table.cols[0].len() == kept.table.cols[0].capacity() {
            kept.reserve_rows(ctx, slot + 1)?;
        }
        for (to, from) in kept.table.cols.iter_mut().zip(&batch.cols) {
            to.push(from[row]);
        }
        kept.table.len += 1;
    } else {
        for (to, from) in kept.table.cols.iter_mut().zip(&batch.cols) {
            to[slot] = from[row];
        }
    }
    Ok(())
}

struct Grouped<'a> {
    input: Materialized<'a>,
    per_group: Vec<Vec<usize>>,
    _held: Charge<'a>,
}

struct Chunk<'a> {
    map: &'a KeyMap,
    vars: &'a [VarId],
    groups: usize,
}

impl Chunk<'_> {
    fn group<'a>(
        &self,
        ctx: &'a Ctx,
        node: &Node,
        order: Option<&[(Expr, bool)]>,
        slice: Option<(usize, Option<usize>)>,
        chunk_charge: &Charge<'_>,
    ) -> Result<Grouped<'a>> {
        let mut layout = super::checked_layout::Layout::unchecked(false);
        layout.slots::<usize>(self.vars.len())?;
        layout.slots::<Id>(self.vars.len())?;
        let _scratch = ctx.charge(layout.bytes())?;
        let stream = slice
            .and_then(|(_, limit)| limit)
            .and_then(|_| stream_inner(ctx, node));
        let mut input = if stream.is_some() {
            Materialized::empty_fast(ctx, &node.vars, &[])?
        } else {
            let (input, _) = collect_plan(ctx, node)?;
            if !input.has_credit() {
                chunk_charge.add(input.table.mem_bytes())?;
            }
            input
        };
        let (per_group, held) = if let (Some(keys), Some((offset, Some(limit)))) = (order, slice) {
            self.topk(
                ctx,
                node,
                stream.as_ref(),
                &mut input,
                keys,
                offset..offset.saturating_add(limit),
            )?
        } else {
            let mut remaining = slice;
            if let (Some(shared), Some((offset, Some(limit)))) = (stream, slice) {
                // Without an order the first window is final. Discard OFFSET
                // rows immediately, and stop once every key has filled its limit.
                let _counts = ctx.charge(crate::algo::memory::bytes::<usize>(self.groups)?)?;
                let mut seen = vec![0usize; self.groups];
                let mut missing = self.groups;
                let mut key = Vec::with_capacity(self.vars.len());
                let cap = offset.saturating_add(limit);
                super::cursor::drain_until(&shared, node, &mut |batch| {
                    check_batch(ctx)?;
                    let cols = key_columns(batch, self.vars)?;
                    for row in 0..batch.len() {
                        if row.is_multiple_of(1024) {
                            ctx.check()?;
                        }
                        let Some(g) = self.map.get_row(batch, &cols, row, &mut key) else {
                            continue;
                        };
                        if seen[g] == cap {
                            continue;
                        }
                        seen[g] += 1;
                        if seen[g] > offset {
                            let slot = input.table.len();
                            save_row(ctx, &mut input, slot, batch, row)?;
                        }
                        if seen[g] == cap {
                            missing -= 1;
                            if missing == 0 {
                                return Ok(true);
                            }
                        }
                    }
                    Ok(false)
                })?;
                remaining = None;
            }
            let cols = key_columns(&input.table, self.vars)?;
            group_inner_rows(
                ctx,
                &input.table,
                self.groups,
                self.map,
                &cols,
                order,
                remaining,
            )?
        };
        Ok(Grouped {
            input,
            per_group,
            _held: held,
        })
    }

    fn topk<'a>(
        &self,
        ctx: &'a Ctx,
        node: &Node,
        stream: Option<&Arc<Ctx>>,
        input: &mut Materialized<'_>,
        order_keys: &[(Expr, bool)],
        window: std::ops::Range<usize>,
    ) -> Result<(Vec<Vec<usize>>, Charge<'a>)> {
        let mut layout = super::checked_layout::Layout::unchecked(false);
        layout.slots::<TopK<usize>>(self.groups)?;
        layout.slots::<Vec<usize>>(self.groups)?;
        layout.slots::<bool>(
            self.groups
                .checked_mul(order_keys.len())
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
        )?;
        layout.slots::<OrderSource<'_>>(order_keys.len())?;
        layout.slots::<Charge<'_>>(order_keys.len())?;
        layout.slots::<SortKey>(order_keys.len())?;
        let heap_charge = ctx.charge(layout.bytes())?;
        let mut heap_bytes = layout.bytes();
        let mut heaps: Vec<TopK<usize>> = (0..self.groups)
            .map(|_| TopK::new(window.end, order_keys.iter().map(|(_, asc)| *asc).collect()))
            .collect();
        let mut scratch_key = Vec::with_capacity(self.vars.len());
        let mut spare: Option<usize> = None;
        let mut rank = |r: &Table, mut kept: Option<&mut Materialized<'_>>| -> Result<bool> {
            check_batch(ctx)?;
            if r.is_empty() {
                return Ok(false);
            }
            let key_cols = key_columns(r, self.vars)?;
            let sources: Vec<OrderSource<'_>> = order_keys
                .iter()
                .map(|(e, _)| match e {
                    Expr::Var(v) => OrderSource::Var(r.col_of(*v).map(|c| r.cols[c].as_slice())),
                    other => OrderSource::Expr(other),
                })
                .collect();
            let map = sources
                .iter()
                .any(|s| matches!(s, OrderSource::Expr(_)))
                .then(|| r.charged_var_map(ctx))
                .transpose()?;
            let var_map = map.as_ref().map_or(&[][..], |(_, m)| m.as_slice());
            let mut extra_credits = Vec::with_capacity(sources.len());

            for row_idx in 0..r.len() {
                if row_idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                let Some(local_g) = self.map.get_row(r, &key_cols, row_idx, &mut scratch_key)
                else {
                    continue;
                };
                // Most rows after a small integer window has filled lose
                // on the first key. Compare inline IDs before decoding.
                if let OrderSource::Var(Some(column)) = &sources[0]
                    && column[row_idx].tag() == Tag::Int
                    && heaps[local_g].rejects_integer(column[row_idx].as_i64())
                {
                    heaps[local_g].skip();
                    continue;
                }
                let (first, mut first_credit) =
                    eval_sort_key(ctx, &sources[0], r, row_idx, var_map)?;
                if heaps[local_g].screen(&first) == Screen::Reject {
                    heaps[local_g].skip();
                    drop(first);
                    drop(first_credit);
                    continue;
                }
                let mut row_keys = Vec::with_capacity(sources.len());
                row_keys.push(first);
                if let Some(c) = first_credit.take() {
                    extra_credits.push(c);
                }
                for src in sources.iter().skip(1) {
                    let (sk, credit) = eval_sort_key(ctx, src, r, row_idx, var_map)?;
                    row_keys.push(sk);
                    if let Some(c) = credit {
                        extra_credits.push(c);
                    }
                }
                let added = topk_entry_bytes(&row_keys);
                let next_bytes = heap_bytes.saturating_add(added);
                if next_bytes > heap_charge.bytes() {
                    let slack = (next_bytes / 4).min(64 << 10);
                    heap_charge.resize(next_bytes.saturating_add(slack))?;
                }
                heap_bytes = next_bytes;
                extra_credits.clear();

                let slot = kept
                    .as_ref()
                    .map_or(row_idx, |t| spare.take().unwrap_or(t.table.len));
                if let Some(evicted) = heaps[local_g].offer(row_keys, slot) {
                    let freed = topk_entry_bytes(&evicted.keys);
                    if kept.is_some() {
                        spare = Some(evicted.payload);
                    }
                    drop(evicted);
                    heap_bytes = heap_bytes.saturating_sub(freed);
                    if heap_charge.bytes() > heap_bytes.saturating_add(64 << 10) {
                        heap_charge.resize(heap_bytes)?;
                    }
                }
                if let Some(t) = kept.as_deref_mut()
                    && spare != Some(slot)
                {
                    save_row(ctx, t, slot, r, row_idx)?;
                }
            }
            Ok(false)
        };
        if let Some(shared) = stream {
            super::cursor::drain_until(shared, node, &mut |batch| rank(batch, Some(input)))?;
        } else {
            rank(&input.table, None)?;
        }
        ctx.check()?;
        drop(scratch_key);
        let mut per_group = Vec::with_capacity(self.groups);
        for heap in heaps {
            ctx.check()?;
            let sorted = heap.into_sorted_in_place(|| check_finalize(ctx))?;
            let mut kept = Vec::with_capacity(sorted.len().saturating_sub(window.start));
            for (i, entry) in sorted.into_iter().enumerate() {
                if i.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if i >= window.start {
                    kept.push(entry.payload);
                }
            }
            per_group.push(kept);
        }
        heap_charge.resize(per_group_index_bytes(&per_group))?;
        Ok((per_group, heap_charge))
    }
}

fn check_finalize(ctx: &Ctx) -> Result<()> {
    #[cfg(test)]
    FINALIZE_HOOK.with_borrow_mut(|hook| {
        if let Some(f) = hook {
            f();
        }
    });
    ctx.check()
}

fn check_batch(ctx: &Ctx) -> Result<()> {
    #[cfg(test)]
    INNER_BATCH_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f();
        }
    });
    ctx.check()
}

/// Group rows of `r` by local group, optionally sorting each group by `order_keys` and
/// applying `(offset, limit)`. Returns the per-group kept row indices along with a live
/// `Charge` that the caller holds until output expansion finishes.
#[allow(clippy::too_many_arguments)]
fn group_inner_rows<'a>(
    ctx: &'a Ctx,
    r: &Table,
    num_local: usize,
    key_map: &KeyMap,
    key_cols: &[usize],
    order_keys: Option<&[(Expr, bool)]>,
    slice: Option<(usize, Option<usize>)>,
) -> Result<(Vec<Vec<usize>>, Charge<'a>)> {
    let base_bytes = (num_local as u64)
        .saturating_mul(std::mem::size_of::<Vec<usize>>() as u64)
        .saturating_add(128);
    let list_charge = ctx.charge(base_bytes)?;
    let mut list_bytes = base_bytes;
    let mut per_group: Vec<Vec<usize>> = vec![Vec::new(); num_local];
    let mut scratch_key = Vec::with_capacity(key_cols.len());

    // Unordered Slice cap: stop collecting once a group reaches `offset + limit`.
    let unordered_cap = match (order_keys, slice) {
        (None, Some((offset, Some(limit)))) => Some(offset.saturating_add(limit)),
        _ => None,
    };

    for row_idx in 0..r.len() {
        if row_idx.is_multiple_of(4096) {
            ctx.check()?;
        }
        let Some(local_g) = key_map.get_row(r, key_cols, row_idx, &mut scratch_key) else {
            continue;
        };
        let bucket = &mut per_group[local_g];
        if unordered_cap.is_some_and(|cap| bucket.len() >= cap) {
            continue;
        }
        if bucket.len() == bucket.capacity() {
            let old = bucket.capacity();
            let next = old.saturating_mul(2).max(4);
            let peak = list_bytes.saturating_add(crate::algo::memory::bytes::<usize>(next)?);
            if peak > list_charge.bytes() {
                list_charge.resize(peak.saturating_add((peak / 4).min(64 << 10)))?;
            }
            bucket
                .try_reserve_exact(next - old)
                .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
            list_bytes = peak - crate::algo::memory::bytes::<usize>(old)?;
        }
        bucket.push(row_idx);
    }

    let (offset, limit) = slice.unwrap_or((0, None));

    // Unbounded ORDER BY (with optional OFFSET, no LIMIT): sort each group's rows.
    if let Some(keys) = order_keys {
        let _layout =
            ctx.charge(
                bytes::<bool>(keys.len())?.saturating_add(bytes::<OrderSource<'_>>(keys.len())?),
            )?;
        let asc: Vec<bool> = keys.iter().map(|(_, a)| *a).collect();
        let sources: Vec<OrderSource<'_>> = keys
            .iter()
            .map(|(e, _)| match e {
                Expr::Var(v) => OrderSource::Var(r.col_of(*v).map(|c| r.cols[c].as_slice())),
                other => OrderSource::Expr(other),
            })
            .collect();
        let map = sources
            .iter()
            .any(|s| matches!(s, OrderSource::Expr(_)))
            .then(|| r.charged_var_map(ctx))
            .transpose()?;
        let var_map = map.as_ref().map_or(&[][..], |(_, m)| m.as_slice());
        for bucket in &mut per_group {
            ctx.check()?;
            if bucket.len() > 1 {
                let cells = bucket
                    .len()
                    .checked_mul(keys.len())
                    .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                let sort_charge =
                    ctx.charge(bytes::<Entry<usize>>(bucket.len())?.saturating_add(bytes::<
                        SortKey,
                    >(
                        cells
                    )?))?;
                let mut entries = Vec::with_capacity(bucket.len());
                for (seq, &row) in bucket.iter().enumerate() {
                    if seq.is_multiple_of(256) {
                        ctx.check()?;
                    }
                    let mut row_keys = Vec::with_capacity(sources.len());
                    for src in &sources {
                        let (sk, credit) = eval_sort_key(ctx, src, r, row, var_map)?;
                        sort_charge.add(sk.payload_bytes())?;
                        row_keys.push(sk);
                        drop(credit);
                    }
                    entries.push(Entry {
                        keys: row_keys,
                        seq: seq as u64,
                        payload: row,
                    });
                }
                let mut steps = 0usize;
                sparkles_budget::sort_checked_by(
                    &mut entries,
                    || {
                        steps += 1;
                        if steps.is_multiple_of(1024) {
                            check_finalize(ctx)?;
                        }
                        Ok::<_, Error>(())
                    },
                    |a, b| Ok(cmp_keys(&a.keys, &b.keys, &asc).then(a.seq.cmp(&b.seq))),
                )?;
                for (i, entry) in entries.into_iter().enumerate() {
                    if i.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    bucket[i] = entry.payload;
                }
            }
            apply_slice_in_place(ctx, bucket, offset, limit)?;
        }
    } else if offset > 0 || limit.is_some() {
        for bucket in &mut per_group {
            apply_slice_in_place(ctx, bucket, offset, limit)?;
        }
    }
    let live_bytes = per_group_index_bytes(&per_group);
    list_charge.resize(live_bytes)?;
    Ok((per_group, list_charge))
}

fn apply_slice_in_place(
    ctx: &Ctx,
    bucket: &mut Vec<usize>,
    offset: usize,
    limit: Option<usize>,
) -> Result<()> {
    let start = offset.min(bucket.len());
    let end = limit.map_or(bucket.len(), |l| start.saturating_add(l).min(bucket.len()));
    if start > 0 {
        for from in (start..end).step_by(1024) {
            ctx.check()?;
            bucket.copy_within(from..(from + 1024).min(end), from - start);
        }
    }
    bucket.truncate(end - start);
    Ok(())
}

// -------------------------------------------------------- Batched LATERAL kernel ------

/// A single cursor operator owns at most one detached plan, keyed by the
/// visible binding mask. Its immutable spec fixes the pattern, graph and scope.
/// The guard removes the previous input even on early return or execution error.
pub(super) struct Template {
    mask: u64,
    node: Node,
    _held: super::ctx::OwnedCharge,
}

impl Template {
    fn retain(ctx: &Ctx, mask: u64, node: Node) -> Result<Option<Box<Self>>> {
        let Some(shared) = ctx.shared() else {
            return Ok(None);
        };
        let mut layout = super::checked_layout::Layout::unchecked(true);
        layout.slots::<Self>(1)?;
        layout.node(&node)?;
        // SharedValues does not own its input. Include the detached empty table.
        layout.slots::<Table>(1)?;
        layout.slots::<Vec<Id>>(mask.count_ones() as usize)?;
        layout.slots::<VarId>(mask.count_ones() as usize)?;
        layout.add(2 * size_of::<usize>())?;
        let bytes = layout.bytes();
        if bytes > (ctx.memory_room() / 8).min(1 << 20) {
            return Ok(None);
        }
        Ok(
            super::ctx::OwnedCharge::try_new_optional(&shared, bytes).map(|held| {
                Box::new(Self {
                    mask,
                    node,
                    _held: held,
                })
            }),
        )
    }
}

/// Give a large outer input to resumable operators even when the caller
/// needs the complete result. Only the final output has to be collected.
/// A key set that can serve even some rows keeps its whole-input cost model.
pub(super) fn stream_outer(ctx: &Ctx, node: &Node) -> Result<bool> {
    use super::plan::Kind;
    let [outer] = node.children.as_slice() else {
        return Ok(false);
    };
    if outer.est <= DEFAULT_LATERAL_CHUNK_KEYS as f64 || ctx.calls_extensions || force_per_key() {
        return Ok(false);
    }
    let expr = match &node.kind {
        Kind::Lateral(spec) => {
            let Some(shape) = analyze_lateral(ctx, spec) else {
                return Ok(false);
            };
            // A small scan feeding a direct lookup benefits from grouping
            // repeated keys once. Bound the exception by both the size of
            // the scan and the room left for the join and its output.
            if matches!(outer.kind, Kind::Scan(_))
                && matches!(shape.body, GraphPattern::Bgp { patterns } if patterns.len() == 1)
                && outer.est <= (2 * DEFAULT_LATERAL_CHUNK_KEYS) as f64
                && super::ctx::table_bytes(outer.est.ceil() as usize, outer.vars.len())
                    <= ctx.memory_room() / 8
            {
                return Ok(false);
            }
            return Ok(true);
        }
        Kind::Filter(exprs) if exprs.len() == 1 => &exprs[0],
        Kind::Extend(_, expr) => expr,
        _ => return Ok(false),
    };
    let Some((spec, _)) = exists_of(expr) else {
        return Ok(false);
    };
    if !ctx.opt.decorrelate_exists
        || super::exists::in_per_row()
        || spec.calls_service()
        || super::exprcache::observable(ctx, expr).is_some()
        || !matches!(spec.pattern(), GraphPattern::Filter { .. })
    {
        return Ok(false);
    }
    super::exists::always_risky(ctx, spec, &outer.certain)
}

pub(super) struct Group {
    pub(super) key: Box<[Id]>,
    pub(super) rows: Vec<usize>,
}

struct Bucket {
    mask: u64,
    special: bool,
    groups: Vec<usize>,
}

impl Bucket {
    fn batchable(&self, minimum: usize) -> bool {
        !self.special && self.mask != 0 && self.groups.len() >= minimum
    }
}

pub(super) struct Groups<'a> {
    pub(super) entries: Vec<Group>,
    buckets: Vec<Bucket>,
    _storage: Charge<'a>,
}

/// The allocation being replaced stays in the account through try_reserve_exact.
/// Singleton row lists are common, so start with just one slot.
fn push_paid<T>(ctx: &Ctx, held: &Charge<'_>, list: &mut Vec<T>, value: T) -> Result<()> {
    if list.len() == list.capacity() {
        let old = list.capacity();
        let next = old
            .checked_mul(2)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?
            .max(1);
        held.add(bytes::<T>(next)?)?;
        list.try_reserve_exact(next - old)
            .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        held.resize(held.bytes() - bytes::<T>(old)?)?;
    }
    list.push(value);
    Ok(())
}

/// Per-key substitution needs only first-seen order, with no mask index.
/// Its correlation key can exceed the 64-bit mask used by the batch kernels.
pub(super) fn substitution_groups<'a>(
    ctx: &'a Ctx,
    t: &Table,
    vars: &[VarId],
) -> Result<Groups<'a>> {
    group_outer(ctx, t, vars, Some(&[]))
}

fn mask_bytes(mask: u64) -> Result<u64> {
    let width = mask.count_ones() as usize;
    let mut layout = super::checked_layout::Layout::unchecked(false);
    layout.slots::<usize>(width)?;
    layout.slots::<VarId>(width)?;
    // The detached empty input table has its own copy of the variables.
    layout.slots::<Table>(1)?;
    layout.add(2 * size_of::<usize>())?;
    layout.slots::<VarId>(width)?;
    layout.slots::<Vec<Id>>(width)?;
    Ok(layout.bytes())
}

type GroupIndex<'a> = super::charged::Charged<hashbrown::HashTable<usize>, Charge<'a>>;

/// Both indexes contain the dense range of positions in their respective
/// first-seen vectors. Rebuild from that range in bounded pieces instead
/// of letting hashbrown rehash the whole table in a single reserve call.
fn insert_index<'a>(
    ctx: &'a Ctx,
    index: &mut GroupIndex<'a>,
    hash: u64,
    rehash: impl Fn(&usize) -> u64,
    _name: &'static str,
) -> Result<()> {
    use super::charged::REBUILD_CHUNK;
    let position = index.len();
    if position == index.capacity() {
        ctx.check()?;
        let room = position
            .checked_add(1)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let mut replacement = GroupIndex::empty(ctx.charge(0)?)?;
        replacement.reserve(room, |_| unreachable!("empty index"))?;
        for start in (0..position).step_by(REBUILD_CHUNK) {
            #[cfg(test)]
            crate::algo::memory::probe::at(crate::algo::memory::probe::Point::Work(_name, start));
            ctx.check()?;
            for i in start..(start + REBUILD_CHUNK).min(position) {
                replacement.insert_reserved(rehash(&i), i, &rehash);
            }
        }
        ctx.check()?;
        *index = replacement;
    }
    index.insert_reserved(hash, position, rehash);
    Ok(())
}

/// Store each key once. Both hash indexes point into first-seen order vectors
/// and release their own backing as soon as grouping finishes.
fn group_outer<'a>(
    ctx: &'a Ctx,
    t: &Table,
    vars: &[VarId],
    active: Option<&[(VarId, usize)]>,
) -> Result<Groups<'a>> {
    use super::charged::IdBuildHasher;
    use std::hash::BuildHasher;

    let _cols =
        ctx.charge(bytes::<Option<usize>>(vars.len())?.saturating_add(bytes::<Id>(vars.len())?))?;
    let cols: Vec<_> = vars.iter().map(|&v| t.col_of(v)).collect();
    let storage = ctx.charge(0)?;
    // Every new group owns exactly one key and one initial row slot.
    // Admit those small allocations together, falling back to the exact
    // request when there is no room for speculative headroom.
    let singleton = bytes::<Id>(vars.len())?.saturating_add(bytes::<usize>(1)?);
    let mut prepaid = 0usize;
    let mut entries: Vec<Group> = Vec::new();
    let mut buckets: Vec<Bucket> = Vec::new();
    let mut by_key = GroupIndex::empty(ctx.charge(0)?)?;
    let mut by_mask = GroupIndex::empty(ctx.charge(0)?)?;
    let hash = IdBuildHasher::default();
    let mut scratch = vec![Id::UNDEF; vars.len()];
    let key = scratch.as_mut_slice();
    for row in 0..t.len() {
        if row.is_multiple_of(1024) {
            ctx.check()?;
        }
        for (value, col) in key.iter_mut().zip(&cols) {
            *value = col.map_or(Id::UNDEF, |c| t.cols[c][row]);
        }
        let h = hash.hash_one(&*key);
        if let Some(&gid) = by_key.find(h, |&g| entries[g].key.as_ref() == key) {
            push_paid(ctx, &storage, &mut entries[gid].rows, row)?;
            continue;
        }
        let mut mask = 0u64;
        let mut special = false;
        for bit in 0..active.map_or(key.len(), <[_]>::len) {
            let id = key[active.map_or(bit, |keys| keys[bit].1)];
            if !id.is_undef() {
                mask |= 1 << bit;
                special |= id.tag() == Tag::Special;
            }
        }
        let gid = entries.len();
        if prepaid == 0 {
            let n = (t.len() - row).min((gid + 1).min(256));
            let extra = singleton.saturating_mul(n as u64);
            if n > 1
                && extra <= ctx.memory_room() / 64
                && storage.try_resize_optional(storage.bytes().saturating_add(extra))
            {
                prepaid = n - 1;
            } else {
                storage.add(singleton)?;
            }
        } else {
            prepaid -= 1;
        }
        let rows = vec![row];
        push_paid(
            ctx,
            &storage,
            &mut entries,
            Group {
                key: Box::from(&*key),
                rows,
            },
        )?;
        let rehash = |&g: &usize| hash.hash_one(&entries[g].key);
        insert_index(ctx, &mut by_key, h, rehash, "lateral-keys")?;

        if matches!(active, Some([])) {
            continue;
        }
        let tag = (mask, special);
        let h = hash.hash_one(tag);
        let index = match by_mask.find(h, |&i| (buckets[i].mask, buckets[i].special) == tag) {
            Some(&i) => i,
            None => {
                let i = buckets.len();
                push_paid(
                    ctx,
                    &storage,
                    &mut buckets,
                    Bucket {
                        mask,
                        special,
                        groups: Vec::new(),
                    },
                )?;
                let rehash = |&i: &usize| hash.hash_one((buckets[i].mask, buckets[i].special));
                insert_index(ctx, &mut by_mask, h, rehash, "lateral-masks")?;
                i
            }
        };
        push_paid(ctx, &storage, &mut buckets[index].groups, gid)?;
    }
    storage.resize(storage.bytes() - singleton * prepaid as u64)?;
    Ok(Groups {
        entries,
        buckets,
        _storage: storage,
    })
}

/// Attempt batched execution for a `LateralSpec`.
///
/// Returns `Ok(Some((table, stats)))` when handled by the batched kernel, or `Ok(None)`
/// to fall back cleanly to [`super::lateral::run`]'s per-key path.
pub(super) fn run_lateral<'a>(
    ctx: &'a Ctx,
    spec: &LateralSpec,
    l: &Table,
    vars: &[VarId],
    mut cache: Option<&mut Option<Box<Template>>>,
) -> Result<Option<(Materialized<'a>, LateralRunStats)>> {
    if l.is_empty() {
        return Ok(Some((
            Materialized::empty_fast(ctx, vars, &[])?,
            LateralRunStats {
                groups: 0,
                solutions: 0,
                plans: 0,
                batched: false,
            },
        )));
    }
    let Some(shape) = analyze_lateral(ctx, spec) else {
        return Ok(None);
    };

    let grouped_outer = group_outer(ctx, l, &spec.keys, Some(&shape.active_keys))?;
    let groups = &grouped_outer.entries;
    let total_groups = groups.len();

    // Exact LIMIT 0 fast path: no inner rows are produced for any group.
    if matches!(shape.slice, Some((_, Some(0)))) {
        note_lateral_batch_run();
        let mut out = Materialized::empty_fast(ctx, vars, &[])?;
        if shape.inner_optional {
            reserve_output(ctx, &mut out, l.len())?;
            for (dst, &var) in out.table.cols.iter_mut().zip(vars) {
                let src = l.col_of(var);
                for start in (0..l.len()).step_by(1024) {
                    ctx.check()?;
                    let end = (start + 1024).min(l.len());
                    if let Some(c) = src {
                        dst.extend_from_slice(&l.cols[c][start..end]);
                    } else {
                        dst.resize(end, Id::UNDEF);
                    }
                }
            }
            out.table.len = l.len();
        }

        return Ok(Some((
            out,
            LateralRunStats {
                groups: total_groups,
                solutions: 0,
                plans: 0,
                batched: true,
            },
        )));
    }

    // A cursor may deliver just one key per pull. Its next pull can reuse
    // this template, whereas a singleton eager input has no later consumer.
    let minimum = if cache.is_some() { 1 } else { 2 };
    if total_groups < minimum {
        return Ok(None);
    }

    if !grouped_outer.buckets.iter().any(|b| b.batchable(minimum)) {
        return Ok(None);
    }

    note_lateral_batch_run();
    let mut out = Materialized::empty_fast(ctx, vars, &[])?;
    let mut total_solutions = 0usize;
    let mut total_plans = 0usize;

    for b in &grouped_outer.buckets {
        ctx.check()?;
        let mask = b.mask;
        let bucket = &b.groups;
        if !b.batchable(minimum) {
            for &gid in bucket {
                let entry = &groups[gid];
                total_solutions += super::lateral::run_group(
                    ctx,
                    spec,
                    l,
                    &entry.key,
                    &entry.rows,
                    vars,
                    &mut out,
                )?;
                total_plans += 1;
            }
            continue;
        }

        // Extract the bound keys for this mask.
        let _mask = ctx.charge(mask_bytes(mask)?)?;
        let width = mask.count_ones() as usize;
        let mut mask_vars = Vec::with_capacity(width);
        let mut mask_spec_indices = Vec::with_capacity(width);
        for (bit, &(var_id, spec_idx)) in shape.active_keys.iter().enumerate() {
            if (mask >> bit) & 1 == 1 {
                mask_vars.push(var_id);
                mask_spec_indices.push(spec_idx);
            }
        }

        // If `spec.graph` is `ActiveGraph::Var(gv)` and `gv` is unbound in this mask,
        // `g_body` stays `ActiveGraph::Var(gv)` (same as per-key). If `gv` is bound in
        // `mask_vars`, `g_body` ALSO stays `ActiveGraph::Var(gv)` and joins with `K`.
        let _template_leases = LeaseGuard(ctx, ctx.plan_lease_count());
        let mut planner = Planner::new(ctx);
        planner.subst.extend(spec.outer.iter().copied());
        planner.scoped.extend(spec.outer_scoped.iter().copied());
        let g_body = match &spec.graph {
            ActiveGraph::Var(v) => match planner.subst.get(v) {
                Some(id) => ActiveGraph::Named(*id),
                None => spec.graph.clone(),
            },
            g => g.clone(),
        };
        if let Some(pv) = &shape.proj_vars {
            for v in &planner.scoped {
                if !pv.contains(v) {
                    planner.subst.remove(v);
                }
            }
        }

        // Compile `ORDER BY` expressions once for this mask.
        let _order = ctx.charge(bytes::<(Expr, bool)>(
            shape.order_exprs.map_or(0, |e| e.len()),
        )?)?;
        let compiled_order: Option<Vec<(Expr, bool)>> = match shape.order_exprs {
            Some(exprs) => {
                let mut compiled = Vec::with_capacity(exprs.len());
                for oe in exprs {
                    let (e, asc) = match oe {
                        OrderExpression::Asc(e) => (e, true),
                        OrderExpression::Desc(e) => (e, false),
                    };
                    compiled.push((planner.compile(e, &g_body)?, asc));
                }
                Some(compiled)
            }
            None => None,
        };

        // Size chunks cleanly to stay bounded under tight memory pools while still
        // executing typical workloads (e.g. 500 keys) in a single chunk and single plan.
        let chunk_size = choose_lateral_chunk_size(ctx, bucket.len(), mask_vars.len(), shape.slice);
        let empty_key_table = Arc::new(Table::empty(mask_vars.clone()));
        let mut cached = cache
            .as_deref_mut()
            .and_then(Option::take)
            .filter(|t| t.mask == mask);
        let mut compiled_node: Option<Node> = None;

        for chunk_gids in bucket.chunks(chunk_size) {
            ctx.check()?;
            let mut row_budget_fallback = false;
            'chunk: {
                let chunk_charge = ctx.charge(0)?;
                let (key_map, key_table) = KeyMap::build(
                    ctx,
                    &mask_vars,
                    chunk_gids.len(),
                    |i, c| groups[chunk_gids[i]].key[mask_spec_indices[c]],
                    &chunk_charge,
                )?;

                let node = match cached
                    .as_mut()
                    .map(|t| &mut t.node)
                    .or(compiled_node.as_mut())
                {
                    Some(existing) => {
                        existing.replace_input_table(Arc::clone(&key_table));
                        existing
                    }
                    None => {
                        note_lateral_plan();
                        total_plans += 1;
                        let planned = planner.plan_with_input_table(
                            shape.body,
                            &g_body,
                            Arc::clone(&key_table),
                        )?;
                        compiled_node.insert(planned)
                    }
                };
                // Always detach `key_table` from `compiled_node` before `chunk_charge`
                // drops (including on early `?` return) so the `Arc<Table>` allocation is
                // freed before its `QueryPool` charge expires.
                let reset_input = InputTableResetGuard(node, Arc::clone(&empty_key_table));

                let lease_mark = ctx.plan_lease_count();
                let _lease_guard = LeaseGuard(ctx, lease_mark);
                let chunk = Chunk {
                    map: &key_map,
                    vars: &mask_vars,
                    groups: chunk_gids.len(),
                };
                let grouped = match chunk.group(
                    ctx,
                    reset_input.0,
                    compiled_order.as_deref(),
                    shape.slice,
                    &chunk_charge,
                ) {
                    Ok(grouped) => grouped,
                    Err(Error::BudgetExceeded(b))
                        if b.kind == BudgetKind::Rows && shape.slice.is_some() =>
                    {
                        // Intermediate multi-key chunk exceeded `max_rows` before per-key
                        // slicing/top-K; release chunk state and fall back per key so
                        // queries whose per-key intermediates fit `max_rows` still succeed.
                        row_budget_fallback = true;
                        break 'chunk;
                    }
                    Err(err) => return Err(err),
                };
                let r = grouped.input.as_table();
                let per_group = &grouped.per_group;

                // Determine visible right columns (respecting sub-select projection).
                let visible_right = |v: VarId| -> Option<usize> {
                    if let Some(pv) = &shape.proj_vars
                        && !pv.contains(&v)
                    {
                        return None;
                    }
                    r.col_of(v)
                };
                chunk_charge.add(bytes::<(Option<usize>, Option<usize>)>(vars.len())?)?;
                chunk_charge.add(bytes::<(usize, usize)>(vars.len())?)?;
                let out_sources: Vec<(Option<usize>, Option<usize>)> = vars
                    .iter()
                    .map(|&v| (l.col_of(v), visible_right(v)))
                    .collect();
                let mut shared_checks = Vec::with_capacity(vars.len());
                shared_checks.extend(out_sources.iter().filter_map(|&(lc, rc)| Some((lc?, rc?))));

                // KeyMap already proved equality for every bound key. If
                // those are the only shared columns, a singleton lookup
                // matches the entire duplicate group without per-row tests.
                let only_keys = shared_checks
                    .iter()
                    .all(|&(lc, _)| mask_vars.contains(&l.vars[lc]));
                let mut pair_steps = 0usize;
                for (local_g, &gid) in chunk_gids.iter().enumerate() {
                    if local_g.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    let left_rows = &groups[gid].rows;
                    let right_rows = &per_group[local_g];
                    total_solutions += right_rows.len();

                    if right_rows.is_empty() && !shape.inner_optional {
                        continue;
                    }
                    if only_keys
                        && left_rows.len() > 1
                        && let [rr] = right_rows.as_slice()
                    {
                        reserve_output(ctx, &mut out, left_rows.len())?;
                        for (dst, &(lc, rc)) in out.table.cols.iter_mut().zip(&out_sources) {
                            for rows in left_rows.chunks(1024) {
                                ctx.check()?;
                                if let Some(c) = lc {
                                    let src = &l.cols[c];
                                    dst.extend(rows.iter().map(|&row| src[row]));
                                } else {
                                    let value = rc.map_or(Id::UNDEF, |c| r.cols[c][*rr]);
                                    dst.resize(dst.len() + rows.len(), value);
                                }
                            }
                        }
                        out.table.len += left_rows.len();
                        continue;
                    }
                    for (i, &lr) in left_rows.iter().enumerate() {
                        if i.is_multiple_of(4096) {
                            ctx.check()?;
                        }
                        let mut matched_any = false;
                        for &rr in right_rows {
                            if pair_steps.is_multiple_of(4096) {
                                #[cfg(test)]
                                if pair_steps > 0 {
                                    PAIR_EXPAND_HOOK.with(|h| {
                                        if let Some(f) = h.borrow_mut().as_mut() {
                                            f();
                                        }
                                    });
                                }
                                ctx.check()?;
                            }
                            pair_steps = pair_steps.wrapping_add(1);
                            let compatible = shared_checks.iter().all(|&(lc, rc)| {
                                let lv = l.cols[lc][lr];
                                let rv = r.cols[rc][rr];
                                lv.is_undef() || rv.is_undef() || lv == rv
                            });
                            if !compatible {
                                continue;
                            }
                            reserve_output(ctx, &mut out, 1)?;
                            matched_any = true;
                            for (c, &(lc, rc)) in out_sources.iter().enumerate() {
                                let val = match (lc, rc) {
                                    (Some(lc), Some(rc)) => {
                                        let lv = l.cols[lc][lr];
                                        if !lv.is_undef() { lv } else { r.cols[rc][rr] }
                                    }
                                    (Some(lc), None) => l.cols[lc][lr],
                                    (None, Some(rc)) => r.cols[rc][rr],
                                    (None, None) => Id::UNDEF,
                                };
                                out.table.cols[c].push(val);
                            }
                            out.table.len += 1;
                        }
                        if !matched_any && shape.inner_optional {
                            reserve_output(ctx, &mut out, 1)?;
                            for (c, &(lc, _)) in out_sources.iter().enumerate() {
                                out.table.cols[c].push(lc.map_or(Id::UNDEF, |lc| l.cols[lc][lr]));
                            }
                            out.table.len += 1;
                        }
                    }
                }

                // Drop allocations strictly before their charges.
                drop(shared_checks);
                drop(out_sources);
                drop(grouped);
                drop(_lease_guard);
                drop(reset_input);
                drop(key_map);
                drop(key_table);
                drop(chunk_charge);
            }

            if row_budget_fallback {
                for &gid in chunk_gids {
                    let entry = &groups[gid];
                    total_solutions += super::lateral::run_group(
                        ctx,
                        spec,
                        l,
                        &entry.key,
                        &entry.rows,
                        vars,
                        &mut out,
                    )?;
                    total_plans += 1;
                }
            }
        }
        if let Some(slot) = cache.as_deref_mut() {
            *slot = match compiled_node {
                Some(node) => Template::retain(ctx, mask, node)?,
                None => cached,
            };
        }
    }

    Ok(Some((
        out,
        LateralRunStats {
            groups: total_groups,
            solutions: total_solutions,
            plans: total_plans,
            batched: true,
        },
    )))
}

fn choose_lateral_chunk_size(
    ctx: &Ctx,
    total_keys: usize,
    key_width: usize,
    slice: Option<(usize, Option<usize>)>,
) -> usize {
    let max_chunk = DEFAULT_LATERAL_CHUNK_KEYS.min(total_keys).max(1);
    let room = ctx.memory_room();
    let per_key_est = (key_width as u64)
        .saturating_mul(24)
        .saturating_add(160)
        .saturating_add(match slice {
            Some((offset, Some(limit))) => {
                (offset.saturating_add(limit).min(64) as u64).saturating_mul(96)
            }
            _ => 256,
        });
    let min_chunk = 64u64.min(max_chunk as u64);
    let budget_cap = (room / 4 / per_key_est.max(1)).clamp(min_chunk, max_chunk as u64) as usize;
    max_chunk.min(budget_cap).max(1)
}

// --------------------------------------------------------- Batched EXISTS kernel ------

fn exists_of(e: &Expr) -> Option<(&ExistsSpec, bool)> {
    match e {
        Expr::Exists(s) => Some((s, false)),
        Expr::Not(a) => match &**a {
            Expr::Exists(s) => Some((s, true)),
            _ => None,
        },
        _ => None,
    }
}

/// Apply remaining top-level `EXISTS` / `NOT EXISTS` filter conjuncts via batched
/// semi-join execution when eligible (after [`super::exists::apply`] has run).
///
/// Never hoists an `EXISTS` ahead of any observable conjunct (such as `se:cacheRm()`,
/// `RAND()`, or registered extensions), preserving left-to-right side effects.
pub(super) fn apply_exists(ctx: &Ctx, t: &mut Table, exprs: &[Expr]) -> Result<Option<Vec<Expr>>> {
    if force_per_key()
        || !ctx.opt.decorrelate_exists
        || t.is_empty()
        || super::exists::in_per_row()
        || !exprs.iter().any(|e| exists_of(e).is_some())
        || exprs
            .iter()
            .any(|e| super::exprcache::observable(ctx, e).is_some())
    {
        return Ok(None);
    }
    let mut rest = Vec::with_capacity(exprs.len());
    let mut applied = false;
    for e in exprs {
        if !t.is_empty()
            && let Some(keep) = exists_mask(ctx, t, e)?
        {
            let sorted = t.sorted.clone();
            t.filter_rows(&keep);
            t.sorted = sorted;
            applied = true;
        } else {
            rest.push(e.clone());
        }
    }
    Ok(applied.then_some(rest))
}

/// Evaluate a single fallback row for `BIND(EXISTS ...)` / `BIND(NOT EXISTS ...)`,
/// preserving `Id::UNDEF` on expression errors while propagating resource/memory refusals.
fn eval_column_fallback_row(
    ctx: &Ctx,
    t: &Table,
    e: &Expr,
    row_idx: usize,
    var_map: &[Option<usize>],
) -> Result<Id> {
    let row = Row {
        table: t,
        i: row_idx,
        map: var_map,
        dec: None,
        exists: None,
    };
    match eval(e, &row, ctx) {
        Ok(v) => Ok(v.into_id(ctx)),
        Err(_) => {
            if ctx.has_memory_failure() {
                ctx.check()?;
            }
            Ok(Id::UNDEF)
        }
    }
}

/// Compute boolean `Id` column for `BIND(EXISTS { ... } AS ?v)` via batched semi-join,
/// preserving `Id::UNDEF` when any per-row fallback hits an expression error.
pub(super) fn exists_column(ctx: &Ctx, t: &Table, e: &Expr) -> Result<Option<Vec<Id>>> {
    let Some(batch) = eval_exists_batch(ctx, t, e)? else {
        return Ok(None);
    };
    let ExistsBatchResult {
        _charge,
        answers,
        fallback_rows,
    } = batch;
    let out_charge = match ctx.charge(
        (t.len() as u64)
            .saturating_mul(std::mem::size_of::<Id>() as u64)
            .saturating_add(64),
    ) {
        Ok(c) => c,
        Err(Error::BudgetExceeded(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut out: Vec<Id> = answers
        .into_iter()
        .map(|a| a.map_or(Id::UNDEF, Id::from_bool))
        .collect();
    if !fallback_rows.is_empty() {
        let var_map = t.var_map(ctx.nvars());
        for (idx, &row_idx) in fallback_rows.iter().enumerate() {
            if idx.is_multiple_of(4096) {
                ctx.check()?;
            }
            out[row_idx] = eval_column_fallback_row(ctx, t, e, row_idx, &var_map)?;
        }
        ctx.check()?;
    }
    drop(fallback_rows);
    drop(_charge);
    drop(out_charge);
    Ok(Some(out))
}

/// Compute boolean mask for a single `EXISTS` / `NOT EXISTS` expression via batched
/// semi-join execution. Returns `Ok(None)` to fall back cleanly to per-row evaluation.
pub(super) fn exists_mask(ctx: &Ctx, t: &Table, e: &Expr) -> Result<Option<Vec<bool>>> {
    let Some(batch) = eval_exists_batch(ctx, t, e)? else {
        return Ok(None);
    };
    let ExistsBatchResult {
        _charge,
        answers,
        fallback_rows,
    } = batch;
    let out_charge = match ctx.charge((t.len() as u64).saturating_add(64)) {
        Ok(c) => c,
        Err(Error::BudgetExceeded(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut out: Vec<bool> = answers.into_iter().map(|a| a.unwrap_or(false)).collect();
    if !fallback_rows.is_empty() {
        let var_map = t.var_map(ctx.nvars());
        for (idx, &row_idx) in fallback_rows.iter().enumerate() {
            if idx.is_multiple_of(4096) {
                ctx.check()?;
            }
            let row = Row {
                table: t,
                i: row_idx,
                map: &var_map,
                dec: None,
                exists: None,
            };
            out[row_idx] = ebv(e, &row, ctx).unwrap_or(false);
        }
        ctx.check()?;
    }
    drop(fallback_rows);
    drop(_charge);
    drop(out_charge);
    Ok(Some(out))
}

struct ExistsBatchResult<'a> {
    /// `Some(pass)` for batched rows; `None` for rows listed in `fallback_rows`.
    answers: Vec<Option<bool>>,
    fallback_rows: Vec<usize>,
    _charge: Charge<'a>,
}

fn eval_exists_batch<'a>(
    ctx: &'a Ctx,
    t: &Table,
    e: &Expr,
) -> Result<Option<ExistsBatchResult<'a>>> {
    if force_per_key()
        || !ctx.opt.decorrelate_exists
        || t.is_empty()
        || super::exists::in_per_row()
        || ctx.calls_extensions
        || super::exprcache::observable(ctx, e).is_some()
    {
        return Ok(None);
    }
    let Some((spec, negated)) = exists_of(e) else {
        return Ok(None);
    };
    if spec.calls_service()
        || ctx
            .extensions
            .as_ref()
            .is_some_and(|r| !r.is_empty() && r.references(spec.pattern()))
    {
        return Ok(None);
    }

    // Collect correlated key variables from `t` (columns not already fixed in `spec.bound`).
    let capacity = spec.vars.len().saturating_add(1).min(65);
    let Some(_keys) = ctx.try_charge_optional(bytes::<VarId>(capacity)?) else {
        return Ok(None);
    };
    let mut batch_keys = Vec::with_capacity(capacity);
    for &v in &spec.vars {
        let in_table = t.col_of(v).is_some();
        let in_bound = spec.bound.iter().any(|(bv, _)| *bv == v);
        if in_table && in_bound {
            // Column value can override `spec.bound` per row; defer to per-row semantics.
            return Ok(None);
        }
        if in_table {
            batch_keys.push(v);
            if batch_keys.len() > 64 {
                return Ok(None);
            }
        }
    }
    if let ActiveGraph::Var(gv) = spec.graph
        && t.col_of(gv).is_some()
        && !spec.bound.iter().any(|(bv, _)| *bv == gv)
        && !batch_keys.contains(&gv)
    {
        batch_keys.push(gv);
    }
    if batch_keys.is_empty() || batch_keys.len() > 64 {
        return Ok(None);
    }

    let mut layout = super::checked_layout::Layout::unchecked(false);
    layout.map::<VarId, ()>(batch_keys.len())?;
    layout.map::<VarId, ()>(spec.bound.len())?;
    let Some(_sets) = ctx.try_charge_optional(layout.bytes()) else {
        return Ok(None);
    };
    let key_set: FxHashSet<VarId> = batch_keys.iter().copied().collect();
    let bound_set: FxHashSet<VarId> = spec.bound.iter().map(|&(v, _)| v).collect();
    let ambient_is_var = matches!(spec.graph, ActiveGraph::Var(_));
    let graph_key = match spec.graph {
        ActiveGraph::Var(gv) if key_set.contains(&gv) => Some(gv),
        _ => None,
    };

    let chk = check_body(
        ctx,
        &Nested::none(ctx),
        spec.pattern(),
        ambient_is_var,
        &key_set,
        &bound_set,
    );
    if !chk.admitted || (graph_key.is_some() && !chk.binds_ambient_graph_var) {
        return Ok(None);
    }

    let grouped_outer = match group_outer(ctx, t, &batch_keys, None) {
        Ok(g) => g,
        Err(Error::BudgetExceeded(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let groups = &grouped_outer.entries;
    if !grouped_outer
        .buckets
        .iter()
        .any(|b| b.batchable(BATCH_EXISTS_MIN_KEYS))
    {
        return Ok(None);
    }

    let answer_charge = match ctx.charge(
        (t.len() as u64)
            .saturating_mul(
                std::mem::size_of::<Option<bool>>() as u64 + std::mem::size_of::<usize>() as u64,
            )
            .saturating_add(128),
    ) {
        Ok(c) => c,
        Err(Error::BudgetExceeded(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut answers = vec![None; t.len()];
    let mut fallback_rows: Vec<usize> = Vec::with_capacity(t.len());
    let mut batched_any = false;

    for b in &grouped_outer.buckets {
        ctx.check()?;
        let mask = b.mask;
        let bucket = &b.groups;
        if !b.batchable(BATCH_EXISTS_MIN_KEYS) {
            for &gid in bucket {
                for rows in groups[gid].rows.chunks(1024) {
                    ctx.check()?;
                    fallback_rows.extend_from_slice(rows);
                }
            }
            continue;
        }

        let Some(_mask) = ctx.try_charge_optional(mask_bytes(mask)?) else {
            return Ok(None);
        };
        let width = mask.count_ones() as usize;
        let mut mask_vars = Vec::with_capacity(width);
        let mut mask_indices = Vec::with_capacity(width);
        for (bit, &v) in batch_keys.iter().enumerate() {
            if (mask >> bit) & 1 == 1 {
                mask_vars.push(v);
                mask_indices.push(bit);
            }
        }

        let _template_leases = LeaseGuard(ctx, ctx.plan_lease_count());
        let mut planner = Planner::for_exists(ctx, spec);
        for &(bv, bid) in &spec.bound {
            planner.subst.insert(bv, bid);
            if !spec.is_initial(bv) {
                planner.scoped.insert(bv);
            }
        }
        let g_body = match &spec.graph {
            ActiveGraph::Var(v) => match planner.subst.get(v) {
                Some(id) => ActiveGraph::Named(*id),
                None => spec.graph.clone(),
            },
            g => g.clone(),
        };

        let chunk_size = DEFAULT_EXISTS_CHUNK_KEYS.min(bucket.len()).max(1);
        let empty_key_table = Arc::new(Table::empty(mask_vars.clone()));
        let mut compiled_node: Option<Node> = None;

        for chunk_gids in bucket.chunks(chunk_size) {
            ctx.check()?;
            let chunk_charge = match ctx.charge(0) {
                Ok(c) => c,
                Err(Error::BudgetExceeded(_)) => return Ok(None),
                Err(err) => return Err(err),
            };
            let (key_map, key_table) = match KeyMap::build(
                ctx,
                &mask_vars,
                chunk_gids.len(),
                |i, c| groups[chunk_gids[i]].key[mask_indices[c]],
                &chunk_charge,
            ) {
                Ok(v) => v,
                Err(Error::BudgetExceeded(_)) => return Ok(None),
                Err(err) => return Err(err),
            };

            let node = match &mut compiled_node {
                Some(existing) => {
                    existing.replace_input_table(Arc::clone(&key_table));
                    existing
                }
                None => {
                    let planned = match super::depth::guard_exists(|| {
                        planner.plan_with_input_table(
                            spec.pattern(),
                            &g_body,
                            Arc::clone(&key_table),
                        )
                    }) {
                        Ok(n) => n,
                        Err(Error::BudgetExceeded(_)) => return Ok(None),
                        Err(
                            err @ (Error::Timeout
                            | Error::Cancelled
                            | Error::Io(_)
                            | Error::Corrupt(_)),
                        ) => return Err(err),
                        Err(_) => return Ok(None),
                    };
                    // Prefer a single selective lookup per key at extreme fanout.
                    // A filter-only key cannot bind a scan in the inner pattern.
                    // Those keys can share the scan and stop at the last witness.
                    if planned.est > 250_000.0
                        && planned.est > (chunk_gids.len() as f64) * 512.0
                        && !(matches!(spec.pattern(), GraphPattern::Filter { inner, .. }
                            if !ambient_is_var && !mentions_key_checked(ctx, inner, &key_set)?)
                            && ctx.shared().is_some())
                    {
                        return Ok(None);
                    }
                    note_exists_batch_plan();
                    compiled_node.insert(planned)
                }
            };
            let reset_input = InputTableResetGuard(node, Arc::clone(&empty_key_table));

            let lease_mark = ctx.plan_lease_count();
            let _lease_guard = LeaseGuard(ctx, lease_mark);
            let Some(_bits) = ctx.try_charge_optional(chunk_gids.len() as u64) else {
                return Ok(None);
            };
            let mut found_local = vec![false; chunk_gids.len()];
            let executed = super::depth::guard_exists(|| {
                probe_exists(ctx, reset_input.0, &key_map, &mask_vars, &mut found_local)
            });
            match executed {
                Ok(()) => {}
                Err(
                    err @ (Error::Timeout | Error::Cancelled | Error::Io(_) | Error::Corrupt(_)),
                ) => return Err(err),
                Err(_) => return Ok(None),
            }
            for (local_g, &gid) in chunk_gids.iter().enumerate() {
                let pass = found_local[local_g] != negated;
                for (i, &row_idx) in groups[gid].rows.iter().enumerate() {
                    if i.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    answers[row_idx] = Some(pass);
                }
            }
            batched_any = true;
            drop(_lease_guard);
            drop(reset_input);
            drop(key_map);
            drop(key_table);
            drop(chunk_charge);
        }
    }

    if !batched_any {
        return Ok(None);
    }
    note_exists_batch_run();

    Ok(Some(ExistsBatchResult {
        _charge: answer_charge,
        answers,
        fallback_rows,
    }))
}

/// Detaches the chunk key `Arc<Table>` from a reused `Node` on drop so the table is
/// released before its `QueryPool` charge expires (even on early error return).
struct InputTableResetGuard<'a>(&'a mut Node, Arc<Table>);

impl Drop for InputTableResetGuard<'_> {
    fn drop(&mut self) {
        self.0.replace_input_table(Arc::clone(&self.1));
    }
}

struct LeaseGuard<'a>(&'a Ctx, usize);

impl Drop for LeaseGuard<'_> {
    fn drop(&mut self) {
        self.0.truncate_plan_leases(self.1);
    }
}

#[cfg(test)]
#[path = "lateral_batch_tests.rs"]
mod tests;
