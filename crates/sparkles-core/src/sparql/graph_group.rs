//! Set-oriented planning for `GRAPH ?g { ... }` groups over eligible inner algebra.
//!
//! Instead of enumerating every named graph in the dataset and planning a separate
//! `ActiveGraph::Named(gid)` branch per graph (`O(G)` planning and union overhead), this
//! module threads an active-graph variable `ag` through a single set-oriented plan across
//! all eligible named graphs:
//!
//! - When `inner` does not mention `?g`, `ag` is `?g` itself.
//! - When `inner` mentions `?g` (self-referencing graph variable, inner `GRAPH ?g`, or
//!   inner `SELECT` projecting/hiding `?g`), `ag` is a fresh internal variable so `?g`
//!   remains unbound inside `inner` (W3C SPARQL 1.1 `OpGraph` semantics), and the
//!   boundary reconciles `?g` against `ag` before projecting `ag` out.
//! - Every eligible inner expression strictly binds `ag` on every output row, so
//!   `VALUES`-only groups, empty groups, and `OPTIONAL` without a mandatory graph-binding
//!   match conservatively fall back to per-graph execution to preserve exact empty-graph
//!   semantics.
//! - For `MINUS` under `ActiveGraph::Var(ag)`, `ag` acts as a same-graph scope key only
//!   and is excluded from SPARQL's shared user-variable domain intersection check
//!   (`Kind::Minus { scope: Some(ag) }`).

use crate::error::Result;
use crate::id::{Id, Tag};
use crate::index::Perm;
use crate::store::Chunk;
use spargebra::algebra::GraphPattern;
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::ctx::Ctx;
use super::expr::Expr;
use super::plan::{
    ActiveGraph, FILTER_SELECTIVITY, Kind, Node, Planner, has_exists, join, project,
    try_visit_expr_vars,
};
use super::table::{Table, VarId};

#[cfg(test)]
thread_local! {
    /// Test-only switch to force the per-graph fallback path for differential testing.
    pub(super) static DISABLE_SET_ORIENTED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Result of an `O(1)` probe for how many eligible non-empty named graphs exist.
enum NamedGraphCount {
    Empty,
    One(Id),
    Multiple,
}

/// Structural classification of an inner pattern under `ActiveGraph::Var(ag)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Support {
    /// Must fall back to per-graph branch planning.
    Unsupported,
    /// Eligible for set-oriented planning under `ActiveGraph::Var(ag)`.
    /// `binds_graph` is `true` iff every emitted solution binds `ag` to an eligible named
    /// graph ID (never leaving `ag` unbound or producing empty-graph answers).
    Supported { binds_graph: bool },
}

/// Try to plan `GRAPH ?g { inner }` in a set-oriented pass rather than expanding one
/// branch per named graph. Returns `Ok(None)` when the pattern must fall back to
/// per-graph branch planning.
pub(super) fn try_plan_graph_group(
    planner: &mut Planner<'_>,
    inner: &GraphPattern,
    gv_name: &str,
    v: VarId,
) -> Result<Option<Node>> {
    if !eligible(planner, inner, v) {
        return Ok(None);
    }
    match probe_named_graphs(planner.ctx)? {
        NamedGraphCount::Empty => return Ok(Some(Node::empty(vec![v]))),
        NamedGraphCount::One(gid) => {
            // A single eligible named graph gets a constant graph prefix with no extra
            // graph column and matches checked singleton plans identically.
            let node = planner.plan(inner, &ActiveGraph::Named(gid), Vec::new())?;
            if node.is_empty() {
                return Ok(Some(Node::empty(vec![v])));
            }
            let mut t = Table::new(vec![v]);
            t.push_row(&[gid]);
            let bind = Node::leaf(Kind::Values(t), vec![v], 1.0, "graph".into());
            return Ok(Some(join(node, bind, planner.ctx)));
        }
        NamedGraphCount::Multiple => {}
    }

    let self_ref = mentions_var(inner, gv_name);
    let ag = if self_ref { planner.ctx.fresh_var() } else { v };
    let node = planner.plan(inner, &ActiveGraph::Var(ag), Vec::new())?;
    if no_rows(&node) {
        let mut out_vars = Vec::with_capacity(node.vars.len() + 1);
        for &var in &node.vars {
            let mapped = if var == ag { v } else { var };
            if !out_vars.contains(&mapped) {
                out_vars.push(mapped);
            }
        }
        if !out_vars.contains(&v) {
            out_vars.push(v);
        }
        return Ok(Some(Node::empty(out_vars)));
    }
    if !self_ref {
        debug_assert!(
            node.vars.contains(&v),
            "set-oriented GRAPH ?g plan must bind its graph variable"
        );
        return Ok(Some(node));
    }
    debug_assert!(
        node.vars.contains(&ag),
        "set-oriented GRAPH ?g plan must bind its hidden active-graph variable"
    );
    Ok(Some(reconcile_graph_var(planner.ctx, node, ag, v)))
}

/// Whether a plan is empty by its shape. A pattern whose terms the store does not have is
/// planned as an empty node, which has no graph column, and a BIND or a sub-select above
/// it does not add one.
fn no_rows(n: &Node) -> bool {
    n.is_empty()
        || (matches!(
            n.kind,
            Kind::Filter(_)
                | Kind::Extend(..)
                | Kind::Assign(..)
                | Kind::Unfold { .. }
                | Kind::Project(_)
                | Kind::Distinct
        ) && n.children.first().is_some_and(no_rows))
}

/// Check top-level eligibility for set-oriented `GRAPH ?g { inner }` execution.
fn eligible(planner: &Planner<'_>, inner: &GraphPattern, v: VarId) -> bool {
    #[cfg(test)]
    if DISABLE_SET_ORIENTED.with(std::cell::Cell::get) {
        return false;
    }
    // Checked source preparation uses `prepare_graph_branches` for full `Preparation`
    // admission accounting. Application extension callbacks preserve exact per-graph
    // evaluation order. Incremental views keep recorded pattern occurrences.
    if planner.ctx.source_preparation.is_some()
        || planner.ctx.calls_extensions
        || planner.view_patterns.is_some()
    {
        return false;
    }
    // If an injected input table already binds `?g`, avoid leaking that binding into
    // `inner` where `?g` must start unbound under SPARQL `OpGraph` semantics.
    if planner
        .input_table
        .as_ref()
        .is_some_and(|t| t.vars.contains(&v))
    {
        return false;
    }
    // If `FROM NAMED` explicitly includes the physical default graph alias, fall back to
    // per-graph execution so `ActiveGraph::Var` scans never pull physical default-graph
    // quads into `GRAPH ?g`.
    if planner
        .ctx
        .dataset
        .named
        .as_ref()
        .is_some_and(|named| named.contains(&Id::DEFAULT_GRAPH))
    {
        return false;
    }
    // Reject volatile / non-deterministic / side-effecting calls (`UUID()`, `STRUUID()`,
    // `RAND()`, `BNODE()`, custom functions) so graph-independent operands like
    // `{ BIND(UUID() AS ?u) }` still execute once per named graph instead of once globally.
    if super::cursor::pattern_observable(inner) {
        return false;
    }
    matches!(
        analyze_inner(planner, inner),
        Support::Supported { binds_graph: true }
    )
}

/// Probe whether the active dataset has 0, 1, or 2+ visible non-empty named graphs in
/// `O(log B)` index seeks without enumerating all `G` graphs.
fn probe_named_graphs(ctx: &Ctx) -> Result<NamedGraphCount> {
    let mut first: Option<Id> = None;
    if let Some(named) = &ctx.dataset.named {
        if named.is_empty() {
            return Ok(NamedGraphCount::Empty);
        }
        for &id in named {
            ctx.check()?;
            if id == Id::DEFAULT_GRAPH || id.tag() == Tag::Local || first == Some(id) {
                continue;
            }
            let mut any = false;
            ctx.snap.scan_checked(
                Perm::Gspo,
                &[id.0],
                || ctx.check(),
                |chunk| {
                    any = match chunk {
                        Chunk::Block(_, start, end) => start < end,
                        Chunk::Row(_) => true,
                    };
                    Ok(!any)
                },
            )?;
            if any {
                if first.is_some() {
                    return Ok(NamedGraphCount::Multiple);
                }
                first = Some(id);
            }
        }
        return Ok(match first {
            Some(id) => NamedGraphCount::One(id),
            None => NamedGraphCount::Empty,
        });
    }

    let mut from = 0u64;
    loop {
        ctx.check()?;
        let mut found: Option<u64> = None;
        ctx.snap.scan_between_cols_checked(
            Perm::Gspo,
            [from, 0, 0, 0],
            [u64::MAX; 4],
            crate::index::ALL_COLS,
            || ctx.check(),
            |chunk| {
                found = match chunk {
                    Chunk::Block(block, start, end) if start < end => Some(block.cols[0][start]),
                    Chunk::Row(key) => Some(key[0]),
                    _ => None,
                };
                Ok(found.is_none())
            },
        )?;
        let Some(g) = found else {
            break;
        };
        let gid = Id(g);
        if gid != Id::DEFAULT_GRAPH {
            if first.is_some() {
                return Ok(NamedGraphCount::Multiple);
            }
            first = Some(gid);
        }
        let Some(next) = g.checked_add(1) else {
            break;
        };
        from = next;
    }
    Ok(match first {
        Some(id) => NamedGraphCount::One(id),
        None => NamedGraphCount::Empty,
    })
}

/// Analyze whether `gp` can execute set-oriented under `ActiveGraph::Var(ag)` and whether
/// every output row is guaranteed to bind `ag`.
fn analyze_inner(planner: &Planner<'_>, gp: &GraphPattern) -> Support {
    use GraphPattern as GP;
    match gp {
        GP::Bgp { patterns } => {
            if patterns.is_empty() {
                Support::Supported { binds_graph: false }
            } else if is_plain_bgp(planner.ctx, patterns) {
                Support::Supported { binds_graph: true }
            } else {
                Support::Unsupported
            }
        }
        // Conservatively exclude property paths from set-oriented graph groups so path
        // evaluation does not bypass per-graph admission and cancellation polling.
        GP::Path { .. } => Support::Unsupported,
        GP::Values { .. } => Support::Supported { binds_graph: false },
        GP::Join { left, right } => {
            if super::enhancer::is_loop(right) || super::spatialsearch::is_spatial_search_gp(right)
            {
                return Support::Unsupported;
            }
            match (analyze_inner(planner, left), analyze_inner(planner, right)) {
                (Support::Supported { binds_graph: a }, Support::Supported { binds_graph: b }) => {
                    Support::Supported {
                        binds_graph: a || b,
                    }
                }
                _ => Support::Unsupported,
            }
        }
        GP::Union { left, right } => {
            match (analyze_inner(planner, left), analyze_inner(planner, right)) {
                (
                    Support::Supported { binds_graph: true },
                    Support::Supported { binds_graph: true },
                ) => Support::Supported { binds_graph: true },
                _ => Support::Unsupported,
            }
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if super::enhancer::is_loop(right)
                || super::arqpf::reads_left(planner, left, right)
                || super::propertyext::reads_left(planner, left, right)
                || expression.as_ref().is_some_and(has_exists)
            {
                return Support::Unsupported;
            }
            match (analyze_inner(planner, left), analyze_inner(planner, right)) {
                (
                    Support::Supported { binds_graph: true },
                    Support::Supported { binds_graph: true },
                ) => Support::Supported { binds_graph: true },
                _ => Support::Unsupported,
            }
        }
        GP::Minus { left, right } => {
            match (analyze_inner(planner, left), analyze_inner(planner, right)) {
                (
                    Support::Supported { binds_graph: true },
                    Support::Supported { binds_graph: true },
                ) => Support::Supported { binds_graph: true },
                _ => Support::Unsupported,
            }
        }
        GP::Filter { expr, inner } => {
            if has_exists(expr) {
                Support::Unsupported
            } else {
                analyze_inner(planner, inner)
            }
        }
        GP::Extend {
            inner, expression, ..
        }
        | GP::Assign {
            inner, expression, ..
        }
        | GP::Unfold {
            inner, expression, ..
        } => {
            if has_exists(expression) {
                Support::Unsupported
            } else {
                analyze_inner(planner, inner)
            }
        }
        GP::Project { inner, .. } | GP::Distinct { inner } | GP::Reduced { inner } => {
            analyze_inner(planner, inner)
        }
        // An inner GRAPH overrides the active graph completely; it never binds the outer
        // active-graph variable, so it can participate only when joined with a sibling
        // that does bind the outer active graph.
        GP::Graph { .. } => Support::Supported { binds_graph: false },
        // Per-graph aggregates, slicing, ordering, lateral correlation, remote services,
        // and internal semi/anti-joins conservatively stay on per-graph execution.
        GP::Group { .. }
        | GP::OrderBy { .. }
        | GP::Slice { .. }
        | GP::Lateral { .. }
        | GP::Service { .. }
        | GP::SemiJoin { .. }
        | GP::AntiJoin { .. } => Support::Unsupported,
    }
}

/// Whether `patterns` consists solely of ordinary RDF triple patterns with no property
/// functions, search extensions, or GeoSPARQL rewrites.
fn is_plain_bgp(ctx: &Ctx, patterns: &[TriplePattern]) -> bool {
    if super::arqpf::has_calls(patterns) || super::propertyext::has_calls(ctx, patterns) {
        return false;
    }
    let rewrite = super::georewrite::rewrite_enabled(ctx);
    for pattern in patterns {
        if super::patternplan::is_has_predicate(&pattern.predicate) {
            return false;
        }
        let NamedNodePattern::NamedNode(predicate) = &pattern.predicate else {
            continue;
        };
        let iri = predicate.as_str();
        if matches!(
            iri,
            super::arqpf::RDFS_MEMBER
                | super::textpf::TEXT_QUERY
                | super::textpf::TEXT_ENTITY
                | crate::vector::VECTOR_SEARCH
                | super::hybrid::HYBRID_SEARCH
                | super::svcfn::CACHE_LS
        ) || super::georewrite::computed_predicate(iri, rewrite)
        {
            return false;
        }
    }
    true
}

/// Complete AST scan checking whether `target` appears anywhere in `gp`, including inside
/// sub-select bodies (`GP::Project`), nested `GRAPH` names, expressions, and RDF 1.2
/// triple-term patterns.
fn mentions_var(gp: &GraphPattern, target: &str) -> bool {
    use GraphPattern as GP;
    let expr_mentions = |e: &spargebra::algebra::Expression| {
        try_visit_expr_vars(e, &mut |name| if name == target { Err(()) } else { Ok(()) }).is_err()
    };
    match gp {
        GP::Bgp { patterns } => patterns
            .iter()
            .any(|tp| triple_pattern_mentions_var(tp, target)),
        GP::Path {
            subject, object, ..
        } => {
            term_pattern_mentions_var(subject, target) || term_pattern_mentions_var(object, target)
        }
        GP::Join { left, right }
        | GP::Lateral { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => mentions_var(left, target) || mentions_var(right, target),
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            mentions_var(left, target)
                || mentions_var(right, target)
                || expression.as_ref().is_some_and(expr_mentions)
        }
        GP::Filter { expr, inner } => expr_mentions(expr) || mentions_var(inner, target),
        GP::Graph { name, inner } => {
            named_pattern_mentions_var(name, target) || mentions_var(inner, target)
        }
        GP::Extend {
            inner,
            variable,
            expression,
        }
        | GP::Assign {
            inner,
            variable,
            expression,
        } => {
            variable.as_str() == target || expr_mentions(expression) || mentions_var(inner, target)
        }
        GP::Unfold {
            inner,
            expression,
            variable,
            second,
        } => {
            variable.as_str() == target
                || second.as_ref().is_some_and(|s| s.as_str() == target)
                || expr_mentions(expression)
                || mentions_var(inner, target)
        }
        GP::Values { variables, .. } => variables.iter().any(|v| v.as_str() == target),
        GP::Project { inner, variables } => {
            variables.iter().any(|v| v.as_str() == target) || mentions_var(inner, target)
        }
        GP::Distinct { inner } | GP::Reduced { inner } | GP::Slice { inner, .. } => {
            mentions_var(inner, target)
        }
        GP::OrderBy { inner, expression } => {
            mentions_var(inner, target)
                || expression.iter().any(|oe| match oe {
                    spargebra::algebra::OrderExpression::Asc(e)
                    | spargebra::algebra::OrderExpression::Desc(e) => expr_mentions(e),
                })
        }
        GP::Group {
            inner,
            variables,
            aggregates,
        } => {
            variables.iter().any(|v| v.as_str() == target)
                || aggregates.iter().any(|(v, _)| v.as_str() == target)
                || mentions_var(inner, target)
        }
        GP::Service { name, inner, .. } => {
            named_pattern_mentions_var(name, target) || mentions_var(inner, target)
        }
    }
}

fn named_pattern_mentions_var(name: &NamedNodePattern, target: &str) -> bool {
    matches!(name, NamedNodePattern::Variable(v) if v.as_str() == target)
}

fn term_pattern_mentions_var(term: &TermPattern, target: &str) -> bool {
    match term {
        TermPattern::Variable(v) => v.as_str() == target,
        TermPattern::Triple(tp) => triple_pattern_mentions_var(tp, target),
        TermPattern::NamedNode(_) | TermPattern::BlankNode(_) | TermPattern::Literal(_) => false,
    }
}

fn triple_pattern_mentions_var(tp: &TriplePattern, target: &str) -> bool {
    term_pattern_mentions_var(&tp.subject, target)
        || named_pattern_mentions_var(&tp.predicate, target)
        || term_pattern_mentions_var(&tp.object, target)
}

/// Join the hidden active-graph column `ag` with user graph variable `v` at the `GRAPH ?g`
/// boundary (exact W3C SPARQL 1.1 `Join(eval(D(G_i), inner), {?g -> g_i})` semantics) and
/// project out `ag`.
fn reconcile_graph_var(ctx: &Ctx, node: Node, ag: VarId, v: VarId) -> Node {
    let mut out_vars: Vec<VarId> = node.vars.iter().copied().filter(|&x| x != ag).collect();
    if !out_vars.contains(&v) {
        out_vars.push(v);
    }

    let bound = if !node.vars.contains(&v) {
        // `v` was never bound by `inner` (e.g. only read in `FILTER(!BOUND(?g))` or
        // hidden by an inner `SELECT`): copy `ag` into `v`.
        let desc = format!("?{} := ?{}", ctx.var_name(v), ctx.var_name(ag));
        let mut ext = Node::unary(Kind::Extend(v, Expr::Var(ag)), node, desc);
        ext.vars.push(v);
        ext.certain.push(v);
        ext.dist.insert(v, ext.est.max(1.0));
        ext
    } else if node.certain.contains(&v) {
        // `v` is bound in every row of `inner`: retain only rows where `sameTerm(?g, ag)`.
        let expr = Expr::SameTerm(Box::new(Expr::Var(v)), Box::new(Expr::Var(ag)));
        let desc = expr.display(ctx);
        let mut flt = Node::unary(Kind::Filter(vec![expr]), node, desc);
        flt.est = (flt.est * FILTER_SELECTIVITY).max(1.0);
        flt
    } else {
        // `v` may be unbound on some rows (e.g. OPTIONAL, UNION, or BIND error): bind
        // unbound rows to `ag` and drop rows whose bound value disagrees with `ag`.
        let desc = format!("?{} := ?{}", ctx.var_name(v), ctx.var_name(ag));
        let mut assigned = Node::unary(Kind::Assign(v, Expr::Var(ag)), node, desc);
        assigned.est = (assigned.est * FILTER_SELECTIVITY.max(0.5)).max(1.0);
        assigned.certain.push(v);
        let keep_sorted = assigned
            .sorted
            .iter()
            .take_while(|&&x| x != v)
            .copied()
            .collect();
        assigned.sorted = keep_sorted;
        assigned
    };

    project(bound, out_vars, ctx)
}
