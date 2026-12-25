//! Short constructors of spargebra's algebra.

use crate::error::Result;
use crate::meter::Meter;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{Literal, NamedNode, Variable};
use spargebra::algebra::{
    AggregateExpression, AggregateFunction, Expression, Function, GraphPattern,
};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::sparql::cypher;

pub(crate) type E = Expression;
pub(crate) type P = GraphPattern;

/// The node that null stands for where a join would read an unbound variable as any
/// term. No dataset should hold it, and a pattern on it matches nothing.
pub(crate) const NULL_NODE: &str = "urn:x-sparkles:cypher:null";

const SPK: &str = "urn:x-sparkles:";
const FN: &str = "http://www.w3.org/2005/xpath-functions#";
const MATH: &str = "http://www.w3.org/2005/xpath-functions/math#";

pub(crate) fn var(v: &Variable) -> E {
    E::Variable(v.clone())
}

pub(crate) fn iri(n: &NamedNode) -> E {
    E::NamedNode(n.clone())
}

pub(crate) fn boolean(b: bool) -> E {
    E::Literal(Literal::from(b))
}

pub(crate) fn string(s: impl Into<String>) -> E {
    E::Literal(Literal::new_simple_literal(s))
}

pub(crate) fn integer(n: i64) -> E {
    E::Literal(Literal::from(n))
}

pub(crate) fn custom(iri: String, args: Vec<E>) -> E {
    E::FunctionCall(Function::Custom(NamedNode::new_unchecked(iri)), args)
}

/// An engine function of the Cypher view, such as `spk:cypherAdd`.
pub(crate) fn spk(name: &str, args: Vec<E>) -> E {
    custom(format!("{SPK}{name}"), args)
}

pub(crate) fn math(name: &str, args: Vec<E>) -> E {
    custom(format!("{MATH}{name}"), args)
}

pub(crate) fn xpath(name: &str, args: Vec<E>) -> E {
    custom(format!("{FN}{name}"), args)
}

/// Null: an expression that is always an error.
pub(crate) fn null() -> E {
    xpath("error", Vec::new())
}

pub(crate) fn double(e: E) -> E {
    custom(xsd::DOUBLE.as_str().to_string(), vec![e])
}

pub(crate) fn call(f: Function, args: Vec<E>) -> E {
    E::FunctionCall(f, args)
}

pub(crate) fn not(e: E) -> E {
    E::Not(Box::new(e))
}

pub(crate) fn and(a: E, b: E) -> E {
    E::And(Box::new(a), Box::new(b))
}

pub(crate) fn or(a: E, b: E) -> E {
    E::Or(Box::new(a), Box::new(b))
}

pub(crate) fn all(list: impl IntoIterator<Item = E>) -> Option<E> {
    list.into_iter().reduce(and)
}

/// The expressions under one associative operator, as a tree whose depth is the logarithm
/// of their number. Joining them stops with the request.
pub(crate) fn balanced(
    mut list: Vec<E>,
    join: fn(E, E) -> E,
    meter: &mut Meter,
) -> Result<Option<E>> {
    while list.len() > 1 {
        let mut next = Vec::with_capacity(list.len().div_ceil(2));
        let mut rest = list.into_iter();
        while let Some(a) = rest.next() {
            meter.tick()?;
            next.push(match rest.next() {
                Some(b) => join(a, b),
                None => a,
            });
        }
        list = next;
    }
    Ok(list.pop())
}

pub(crate) fn equal(a: E, b: E) -> E {
    E::Equal(Box::new(a), Box::new(b))
}

pub(crate) fn same(a: E, b: E) -> E {
    E::SameTerm(Box::new(a), Box::new(b))
}

pub(crate) fn iff(c: E, a: E, b: E) -> E {
    E::If(Box::new(c), Box::new(a), Box::new(b))
}

/// `c`, with null read as false.
pub(crate) fn holds(c: E) -> E {
    E::Coalesce(vec![c, boolean(false)])
}

pub(crate) fn exists(p: P) -> E {
    E::Exists(Box::new(p))
}

pub(crate) fn literal_check(v: &Variable) -> E {
    call(Function::IsLiteral, vec![var(v)])
}

pub(crate) fn resource_check(v: &Variable) -> E {
    or(
        call(Function::IsIri, vec![var(v)]),
        call(Function::IsBlank, vec![var(v)]),
    )
}

/// The term `<<( s p o )>>`.
pub(crate) fn triple_term(s: E, p: E, o: E) -> E {
    call(Function::Triple, vec![s, p, o])
}

pub(crate) fn tp(
    s: impl Into<TermPattern>,
    p: impl Into<NamedNodePattern>,
    o: impl Into<TermPattern>,
) -> TriplePattern {
    TriplePattern {
        subject: s.into(),
        predicate: p.into(),
        object: o.into(),
    }
}

pub(crate) fn typed(n: &Variable, class: &NamedNode) -> TriplePattern {
    tp(n.clone(), rdf::TYPE.into_owned(), class.clone())
}

pub(crate) fn bgp(patterns: Vec<TriplePattern>) -> P {
    P::Bgp { patterns }
}

fn is_unit(p: &P) -> bool {
    matches!(p, P::Bgp { patterns } if patterns.is_empty())
}

/// The join of two patterns. Adjacent basic graph patterns become one, so that the
/// planner orders them together.
pub(crate) fn join(a: P, b: P) -> P {
    if is_unit(&a) {
        return b;
    }
    if is_unit(&b) {
        return a;
    }
    match (a, b) {
        (P::Bgp { mut patterns }, P::Bgp { patterns: more }) => {
            patterns.extend(more);
            P::Bgp { patterns }
        }
        (P::Join { left, right }, P::Bgp { patterns }) if matches!(*right, P::Bgp { .. }) => {
            P::Join {
                left,
                right: Box::new(join(*right, P::Bgp { patterns })),
            }
        }
        (a, b) => P::Join {
            left: Box::new(a),
            right: Box::new(b),
        },
    }
}

pub(crate) fn left_join(a: P, b: P, on: Option<E>) -> P {
    P::LeftJoin {
        left: Box::new(a),
        right: Box::new(b),
        expression: on,
    }
}

pub(crate) fn union(a: P, b: P) -> P {
    P::Union {
        left: Box::new(a),
        right: Box::new(b),
    }
}

pub(crate) fn filter(inner: P, e: Option<E>) -> P {
    match e {
        Some(expr) => P::Filter {
            expr,
            inner: Box::new(inner),
        },
        None => inner,
    }
}

pub(crate) fn extend(inner: P, v: &Variable, e: E) -> P {
    P::Extend {
        inner: Box::new(inner),
        variable: v.clone(),
        expression: e,
    }
}

pub(crate) fn project(inner: P, variables: Vec<Variable>) -> P {
    P::Project {
        inner: Box::new(inner),
        variables,
    }
}

pub(crate) fn distinct(inner: P) -> P {
    P::Distinct {
        inner: Box::new(inner),
    }
}

pub(crate) fn values(variables: Vec<Variable>, bindings: Vec<Vec<Option<GroundTerm>>>) -> P {
    P::Values {
        variables,
        bindings,
    }
}

pub(crate) fn aggregate(name: AggregateFunction, expr: E, distinct: bool) -> AggregateExpression {
    AggregateExpression::FunctionCall {
        name,
        expr,
        distinct,
    }
}

pub(crate) fn engine_aggregate(iri: &str) -> AggregateFunction {
    debug_assert!(cypher::AGGREGATES.contains(&iri));
    AggregateFunction::Custom(NamedNode::new_unchecked(iri))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CypherError;
    use crate::meter::unlimited;
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::sparql::output::OutputBudget;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn joining_expressions_stops_at_a_cancellation() {
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let budget = OutputBudget::for_request(store.snapshot(), &opts).unwrap();
        let mut meter = Meter::new(&budget).unwrap();
        let list: Vec<E> = (0..5000).map(integer).collect();
        balanced(list.clone(), or, &mut meter).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            balanced(list, or, &mut meter),
            Err(CypherError::Engine(sparkles_core::Error::Cancelled))
        ));
    }

    #[test]
    fn a_balanced_tree_keeps_every_expression_in_order() {
        fn leaves(e: &E, depth: usize, out: &mut Vec<String>) -> usize {
            match e {
                E::Or(a, b) => leaves(a, depth + 1, out).max(leaves(b, depth + 1, out)),
                e => {
                    out.push(e.to_string());
                    depth
                }
            }
        }
        let mut meter = unlimited();
        assert_eq!(balanced(Vec::new(), or, &mut meter).unwrap(), None);
        for n in [1, 2, 3, 7, 4950] {
            let list: Vec<E> = (0..n).map(integer).collect();
            let want: Vec<String> = list.iter().map(E::to_string).collect();
            let mut out = Vec::new();
            let depth = leaves(
                &balanced(list, or, &mut meter).unwrap().unwrap(),
                0,
                &mut out,
            );
            assert_eq!(out, want);
            assert!(depth <= 13, "{n}: {depth}");
        }
    }
}
