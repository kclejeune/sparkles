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
    fn recur<'a, E>(
        item: Algebra<'a>,
        visit: &mut impl FnMut(Algebra<'a>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        visit(item)?;
        for_each_child(item, true, |child| recur(child, visit))
    }
    recur(root, &mut visit)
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
