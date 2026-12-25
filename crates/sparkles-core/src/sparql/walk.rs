//! Structural SPARQL algebra traversal used before evaluation.

use crate::access::{Preparation, PreparationBuffer};
use crate::error::{Error, Result};
use spargebra::algebra::{AggregateExpression, Expression, GraphPattern, OrderExpression};

/// Visit every graph pattern, including patterns inside scalar and aggregate
/// expressions. Returning an error ends the traversal.
pub fn visit_graph_patterns<E>(
    root: &GraphPattern,
    mut visit: impl FnMut(&GraphPattern) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    walk(
        Algebra::Pattern(root),
        None,
        true,
        |item| {
            if let Algebra::Pattern(pattern) = item {
                visit(pattern)?;
            }
            Ok(Visit::Continue)
        },
        |_| unreachable!("ordinary walk"),
    )
}

/// Visit the source occurrences that can supply the immutable syntax of EXISTS.
pub(super) fn visit_exists<'a>(
    root: &'a GraphPattern,
    preparation: &Preparation,
    mut exists: impl FnMut(&'a GraphPattern) -> Result<()>,
) -> Result<()> {
    visit_algebra(Algebra::Pattern(root), preparation, |item| {
        if let Algebra::Expr(Expression::Exists(pattern)) = item {
            exists(pattern)?;
        }
        Ok(())
    })
}

#[derive(Clone, Copy)]
pub(super) enum Algebra<'a> {
    Pattern(&'a GraphPattern),
    Expr(&'a Expression),
    Aggregate(&'a AggregateExpression),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visit {
    Continue,
    SkipChildren,
}

pub(super) fn visit_algebra<'a>(
    root: Algebra<'a>,
    preparation: &Preparation,
    mut visit: impl FnMut(Algebra<'a>) -> Result<()>,
) -> Result<()> {
    walk(
        root,
        Some(preparation),
        true,
        |item| {
            preparation.check()?;
            visit(item)?;
            Ok(Visit::Continue)
        },
        |e| e,
    )
}

pub(super) fn visit_algebra_ordinary<'a, E>(
    root: Algebra<'a>,
    mut visit: impl FnMut(Algebra<'a>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    walk(
        root,
        None,
        true,
        |item| {
            visit(item)?;
            Ok(Visit::Continue)
        },
        |_| unreachable!("ordinary walk"),
    )
}

/// Allocation-free stack-recursive traversal for ordinary algebra classification
/// predicates (`calls_algorithm`, `calls_service`, extension/stability checks).
pub(super) fn visit_algebra_inline<'a, E>(
    root: Algebra<'a>,
    mut visit: impl FnMut(Algebra<'a>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    visit_algebra_in_order(root, |item| {
        visit(item)?;
        Ok(Visit::Continue)
    })
}

/// [`visit_algebra_inline`] with per-node child-skipping control. A node comes before its
/// children and its children in query order, unlike [`visit_algebra_controlled`], whose
/// stack takes the last child first.
pub(super) fn visit_algebra_in_order<'a, E>(
    root: Algebra<'a>,
    mut visit: impl FnMut(Algebra<'a>) -> std::result::Result<Visit, E>,
) -> std::result::Result<(), E> {
    fn recur<'a, E>(
        item: Algebra<'a>,
        visit: &mut impl FnMut(Algebra<'a>) -> std::result::Result<Visit, E>,
    ) -> std::result::Result<(), E> {
        if visit(item)? == Visit::SkipChildren {
            return Ok(());
        }
        for_each_child(item, true, |child| recur(child, visit))
    }
    recur(root, &mut visit)
}

/// A node that a rewrite may change in place.
pub(super) enum AlgebraMut<'a> {
    Pattern(&'a mut GraphPattern),
    Expr(&'a mut Expression),
}

/// Rewrite an algebra in place. `visit` sees every pattern and every expression that
/// [`visit_algebra_inline`] sees, a node before its children, and may replace the node
/// before its children are visited.
pub(super) fn rewrite_algebra(
    root: AlgebraMut<'_>,
    visit: &mut impl FnMut(&mut AlgebraMut<'_>) -> Visit,
) {
    let mut root = root;
    if visit(&mut root) == Visit::Continue {
        for_each_child_mut(root, &mut |child| rewrite_algebra(child, visit));
    }
}

/// Iterative explicit-stack traversal with per-node child-skipping control. Expands
/// aggregate child expressions directly (skipping `COUNT(*)`) so callers that only inspect
/// patterns and scalar expressions pay no extra control poll per aggregate.
pub(super) fn visit_algebra_controlled<'a, E>(
    root: Algebra<'a>,
    visit: impl FnMut(Algebra<'a>) -> std::result::Result<Visit, E>,
) -> std::result::Result<(), E> {
    walk(root, None, false, visit, |_| unreachable!("ordinary walk"))
}

fn for_each_aggregate_expr<'a, E>(
    aggregate: &'a AggregateExpression,
    mut emit: impl FnMut(Algebra<'a>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    match aggregate {
        AggregateExpression::CountSolutions { .. } => Ok(()),
        AggregateExpression::FunctionCall { expr, .. } => emit(Algebra::Expr(expr)),
        AggregateExpression::Call { args, .. } => {
            args.iter().try_for_each(|expr| emit(Algebra::Expr(expr)))
        }
        AggregateExpression::Fold {
            expr, value, order, ..
        } => {
            emit(Algebra::Expr(expr))?;
            if let Some(value) = value {
                emit(Algebra::Expr(value))?;
            }
            for order in order {
                let expr = match order {
                    OrderExpression::Asc(expr) | OrderExpression::Desc(expr) => expr,
                };
                emit(Algebra::Expr(expr))?;
            }
            Ok(())
        }
    }
}

fn for_each_child<'a, E>(
    item: Algebra<'a>,
    visit_aggregates: bool,
    mut emit: impl FnMut(Algebra<'a>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    use Expression as Expr;
    use GraphPattern as GP;
    match item {
        Algebra::Pattern(gp) => match gp {
            GP::Extend {
                inner, expression, ..
            }
            | GP::Assign {
                inner, expression, ..
            }
            | GP::Unfold {
                inner, expression, ..
            } => {
                emit(Algebra::Pattern(inner))?;
                emit(Algebra::Expr(expression))
            }
            GP::Join { left, right }
            | GP::Lateral { left, right }
            | GP::Union { left, right }
            | GP::Minus { left, right }
            | GP::SemiJoin { left, right }
            | GP::AntiJoin { left, right } => {
                emit(Algebra::Pattern(left))?;
                emit(Algebra::Pattern(right))
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                emit(Algebra::Pattern(left))?;
                emit(Algebra::Pattern(right))?;
                if let Some(expr) = expression {
                    emit(Algebra::Expr(expr))?;
                }
                Ok(())
            }
            GP::Filter { inner, expr } => {
                emit(Algebra::Pattern(inner))?;
                emit(Algebra::Expr(expr))
            }
            GP::OrderBy { inner, expression } => {
                emit(Algebra::Pattern(inner))?;
                for order in expression {
                    let expr = match order {
                        OrderExpression::Asc(expr) | OrderExpression::Desc(expr) => expr,
                    };
                    emit(Algebra::Expr(expr))?;
                }
                Ok(())
            }
            GP::Group {
                inner, aggregates, ..
            } => {
                emit(Algebra::Pattern(inner))?;
                for (_, aggregate) in aggregates {
                    if visit_aggregates {
                        emit(Algebra::Aggregate(aggregate))?;
                    } else {
                        for_each_aggregate_expr(aggregate, &mut emit)?;
                    }
                }
                Ok(())
            }
            GP::Graph { inner, .. }
            | GP::Service { inner, .. }
            | GP::Project { inner, .. }
            | GP::Distinct { inner }
            | GP::Reduced { inner }
            | GP::Slice { inner, .. } => emit(Algebra::Pattern(inner)),
            GP::Bgp { .. } | GP::Path { .. } | GP::Values { .. } => Ok(()),
        },
        Algebra::Expr(expr) => match expr {
            Expr::NamedNode(_) | Expr::Literal(_) | Expr::Variable(_) | Expr::Bound(_) => Ok(()),
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Equal(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Greater(a, b)
            | Expr::GreaterOrEqual(a, b)
            | Expr::Less(a, b)
            | Expr::LessOrEqual(a, b)
            | Expr::Add(a, b)
            | Expr::Subtract(a, b)
            | Expr::Multiply(a, b)
            | Expr::Divide(a, b) => {
                emit(Algebra::Expr(a))?;
                emit(Algebra::Expr(b))
            }
            Expr::UnaryPlus(a) | Expr::UnaryMinus(a) | Expr::Not(a) => emit(Algebra::Expr(a)),
            Expr::In(a, list) => {
                emit(Algebra::Expr(a))?;
                for expr in list {
                    emit(Algebra::Expr(expr))?;
                }
                Ok(())
            }
            Expr::If(a, b, c) => {
                emit(Algebra::Expr(a))?;
                emit(Algebra::Expr(b))?;
                emit(Algebra::Expr(c))
            }
            Expr::Coalesce(list) | Expr::FunctionCall(_, list) => {
                for expr in list {
                    emit(Algebra::Expr(expr))?;
                }
                Ok(())
            }
            Expr::Exists(pattern) => emit(Algebra::Pattern(pattern)),
        },
        Algebra::Aggregate(aggregate) => for_each_aggregate_expr(aggregate, emit),
    }
}

/// The children of [`for_each_child`], mutable. Aggregates are expanded to their
/// expressions. Neither match has a wildcard arm, so a new operator fails to compile until
/// both place its children.
fn for_each_child_mut(item: AlgebraMut<'_>, emit: &mut impl FnMut(AlgebraMut<'_>)) {
    use Expression as Expr;
    use GraphPattern as GP;
    fn order_key(order: &mut OrderExpression) -> &mut Expression {
        match order {
            OrderExpression::Asc(expr) | OrderExpression::Desc(expr) => expr,
        }
    }
    match item {
        AlgebraMut::Pattern(gp) => match gp {
            GP::Extend {
                inner, expression, ..
            }
            | GP::Assign {
                inner, expression, ..
            }
            | GP::Unfold {
                inner, expression, ..
            } => {
                emit(AlgebraMut::Pattern(inner));
                emit(AlgebraMut::Expr(expression));
            }
            GP::Join { left, right }
            | GP::Lateral { left, right }
            | GP::Union { left, right }
            | GP::Minus { left, right }
            | GP::SemiJoin { left, right }
            | GP::AntiJoin { left, right } => {
                emit(AlgebraMut::Pattern(left));
                emit(AlgebraMut::Pattern(right));
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                emit(AlgebraMut::Pattern(left));
                emit(AlgebraMut::Pattern(right));
                if let Some(expr) = expression {
                    emit(AlgebraMut::Expr(expr));
                }
            }
            GP::Filter { inner, expr } => {
                emit(AlgebraMut::Pattern(inner));
                emit(AlgebraMut::Expr(expr));
            }
            GP::OrderBy { inner, expression } => {
                emit(AlgebraMut::Pattern(inner));
                for order in expression {
                    emit(AlgebraMut::Expr(order_key(order)));
                }
            }
            GP::Group {
                inner, aggregates, ..
            } => {
                emit(AlgebraMut::Pattern(inner));
                for (_, aggregate) in aggregates {
                    match aggregate {
                        AggregateExpression::CountSolutions { .. } => {}
                        AggregateExpression::FunctionCall { expr, .. } => {
                            emit(AlgebraMut::Expr(expr));
                        }
                        AggregateExpression::Call { args, .. } => {
                            for expr in args {
                                emit(AlgebraMut::Expr(expr));
                            }
                        }
                        AggregateExpression::Fold {
                            expr, value, order, ..
                        } => {
                            emit(AlgebraMut::Expr(expr));
                            if let Some(value) = value {
                                emit(AlgebraMut::Expr(value));
                            }
                            for order in order {
                                emit(AlgebraMut::Expr(order_key(order)));
                            }
                        }
                    }
                }
            }
            GP::Graph { inner, .. }
            | GP::Service { inner, .. }
            | GP::Project { inner, .. }
            | GP::Distinct { inner }
            | GP::Reduced { inner }
            | GP::Slice { inner, .. } => emit(AlgebraMut::Pattern(inner)),
            GP::Bgp { .. } | GP::Path { .. } | GP::Values { .. } => {}
        },
        AlgebraMut::Expr(expr) => match expr {
            Expr::NamedNode(_) | Expr::Literal(_) | Expr::Variable(_) | Expr::Bound(_) => {}
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Equal(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Greater(a, b)
            | Expr::GreaterOrEqual(a, b)
            | Expr::Less(a, b)
            | Expr::LessOrEqual(a, b)
            | Expr::Add(a, b)
            | Expr::Subtract(a, b)
            | Expr::Multiply(a, b)
            | Expr::Divide(a, b) => {
                emit(AlgebraMut::Expr(a));
                emit(AlgebraMut::Expr(b));
            }
            Expr::UnaryPlus(a) | Expr::UnaryMinus(a) | Expr::Not(a) => emit(AlgebraMut::Expr(a)),
            Expr::In(a, list) => {
                emit(AlgebraMut::Expr(a));
                for expr in list {
                    emit(AlgebraMut::Expr(expr));
                }
            }
            Expr::If(a, b, c) => {
                emit(AlgebraMut::Expr(a));
                emit(AlgebraMut::Expr(b));
                emit(AlgebraMut::Expr(c));
            }
            Expr::Coalesce(list) | Expr::FunctionCall(_, list) => {
                for expr in list {
                    emit(AlgebraMut::Expr(expr));
                }
            }
            Expr::Exists(pattern) => emit(AlgebraMut::Pattern(pattern)),
        },
    }
}

fn walk<'a, E>(
    root: Algebra<'a>,
    preparation: Option<&Preparation>,
    visit_aggregates: bool,
    mut visit: impl FnMut(Algebra<'a>) -> std::result::Result<Visit, E>,
    error: impl Fn(Error) -> E,
) -> std::result::Result<(), E> {
    let mut plain = Vec::new();
    let mut admitted = preparation
        .map(PreparationBuffer::new)
        .transpose()
        .map_err(&error)?;
    let push = |work, plain: &mut Vec<_>, admitted: &mut Option<PreparationBuffer<_>>| {
        if let Some(stack) = admitted {
            stack.push(work).map_err(&error)
        } else {
            plain.push(work);
            Ok(())
        }
    };
    push(root, &mut plain, &mut admitted)?;
    while let Some(next) = match &mut admitted {
        Some(stack) => stack.pop(),
        None => plain.pop(),
    } {
        if visit(next)? == Visit::SkipChildren {
            continue;
        }
        for_each_child(next, visit_aggregates, |child| {
            push(child, &mut plain, &mut admitted)
        })?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Queries that together hold every graph pattern operator and an `EXISTS` in every
    /// expression position. Each `EXISTS` and each group holds one blank node `_:bN` and
    /// one `<urn:p>` pattern. The number is how many of those a query has.
    pub(crate) const POSITIONS: &[(&str, usize)] = &[
        ("SELECT * { ?s <urn:p> _:b1 }", 1),
        ("SELECT * { ?s <urn:p>+ _:b1 . ?s <urn:p> _:b1 }", 2),
        (
            "SELECT * { ?s <urn:p> _:b1 OPTIONAL { ?s <urn:p> _:b2 FILTER EXISTS { ?s <urn:p> _:b3 } } }",
            3,
        ),
        (
            "SELECT * { { ?s <urn:p> _:b1 } UNION { ?s <urn:p> _:b2 } MINUS { ?s <urn:p> _:b3 } }",
            3,
        ),
        (
            "SELECT * { ?s <urn:p> _:b1 LATERAL { ?s <urn:p> _:b2 } SEMIJOIN { ?s <urn:p> _:b3 } ANTIJOIN { ?s <urn:p> _:b4 } }",
            4,
        ),
        (
            "SELECT * { ?s <urn:p> _:b1 BIND(EXISTS { ?s <urn:p> _:b2 } AS ?x) LET(?y := EXISTS { ?s <urn:p> _:b3 }) UNFOLD(IF(EXISTS { ?s <urn:p> _:b4 }, 1, 2) AS ?z) }",
            4,
        ),
        (
            "SELECT DISTINCT ?s { ?s <urn:p> _:b1 } ORDER BY DESC(EXISTS { ?s <urn:p> _:b2 }) ASC(EXISTS { ?s <urn:p> _:b3 }) LIMIT 5",
            3,
        ),
        (
            "SELECT (SUM(IF(EXISTS { ?s <urn:p> _:b2 }, 1, 0)) AS ?n) { ?s <urn:p> _:b1 } GROUP BY (EXISTS { ?s <urn:p> _:b3 } AS ?g) HAVING(NOT EXISTS { ?g <urn:p> _:b4 })",
            4,
        ),
        (
            "SELECT (FOLD(EXISTS { ?s <urn:p> _:b2 }, EXISTS { ?s <urn:p> _:b3 } ORDER BY EXISTS { ?s <urn:p> _:b4 } DESC(EXISTS { ?s <urn:p> _:b5 })) AS ?m) { ?s <urn:p> _:b1 }",
            5,
        ),
        (
            "SELECT (AGG <urn:f>(EXISTS { ?s <urn:p> _:b2 }, ?s, EXISTS { ?s <urn:p> _:b3 }) AS ?n) (AGG <urn:f>() AS ?m) { ?s <urn:p> _:b1 }",
            3,
        ),
        (
            "SELECT REDUCED ?s { VALUES ?s { <urn:a> } FILTER(COALESCE(?s IN (EXISTS { ?s <urn:p> _:b1 }), EXISTS { ?s <urn:p> _:b2 }) && !(-1 < 2 + ABS(EXISTS { ?s <urn:p> _:b3 }))) { SELECT ?s { ?s <urn:p> _:b4 } } }",
            4,
        ),
        (
            "SELECT * { FILTER EXISTS { ?s <urn:p> _:b1 FILTER NOT EXISTS { ?s <urn:p> _:b2 } } }",
            2,
        ),
    ];

    pub(crate) fn pattern(text: &str) -> GraphPattern {
        match spargebra::SparqlParser::new()
            .parse_query(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
        {
            spargebra::Query::Select { pattern, .. } => pattern,
            other => panic!("a SELECT: {other}"),
        }
    }

    /// The nodes of a shared walk, in order, without the aggregates that the mutable walk
    /// expands.
    fn nodes(p: &GraphPattern) -> Vec<String> {
        let mut out = Vec::new();
        let _ = visit_algebra_inline::<()>(Algebra::Pattern(p), |item| {
            match item {
                Algebra::Pattern(p) => out.push(format!("{p:?}")),
                Algebra::Expr(e) => out.push(format!("{e:?}")),
                Algebra::Aggregate(_) => {}
            }
            Ok(())
        });
        out
    }

    #[test]
    fn the_mutable_walk_visits_what_the_shared_walk_visits() {
        for (text, patterns) in POSITIONS {
            let mut p = pattern(text);
            let expected = nodes(&p);
            let mut seen = Vec::new();
            let mut leaves = 0;
            rewrite_algebra(AlgebraMut::Pattern(&mut p), &mut |item| {
                match item {
                    AlgebraMut::Pattern(p) => {
                        match p {
                            GraphPattern::Bgp { patterns } => leaves += patterns.len(),
                            GraphPattern::Path { .. } => leaves += 1,
                            _ => {}
                        }
                        seen.push(format!("{p:?}"));
                    }
                    AlgebraMut::Expr(e) => seen.push(format!("{e:?}")),
                }
                Visit::Continue
            });
            assert_eq!(seen, expected, "{text}");
            assert_eq!(leaves, *patterns, "{text}");
        }
    }

    #[test]
    fn skipping_leaves_the_children_unvisited() {
        let mut p = pattern("SELECT * { SERVICE <urn:e> { ?s <urn:p> ?o } }");
        let mut bgps = 0;
        rewrite_algebra(AlgebraMut::Pattern(&mut p), &mut |item| match item {
            AlgebraMut::Pattern(GraphPattern::Service { .. }) => Visit::SkipChildren,
            AlgebraMut::Pattern(GraphPattern::Bgp { .. }) => {
                bgps += 1;
                Visit::Continue
            }
            _ => Visit::Continue,
        });
        assert_eq!(bgps, 0);
    }
}
