//! Bounded dependency analysis for local and disconnected SHACL-SPARQL patterns.

use super::analysis_control::{self as admission, charge};
use super::{Dir, Fallback, PropertyPath};
use crate::localize::Read;
use spargebra::{
    Query,
    algebra::{Expression, GraphPattern, PropertyPathExpression},
    term::{NamedNodePattern, TermPattern},
};

type Control<'a> = Option<&'a mut dyn FnMut() -> Result<(), Fallback>>;

pub(super) enum Reads {
    Local(Vec<Read>),
    Global,
    /// some pattern is not directly anchored, which the connected analysis decides
    Indirect,
}

fn anchor<'a>(
    term: &TermPattern,
    anchors: &'a [(&str, Vec<PropertyPath>)],
) -> Option<&'a [PropertyPath]> {
    let TermPattern::Variable(variable) = term else {
        return None;
    };
    anchors
        .iter()
        .find(|(name, _)| *name == variable.as_str())
        .map(|(_, path)| path.as_slice())
}

fn pure(
    expression: &Expression,
    control: &mut Control<'_>,
    depth: usize,
) -> Result<bool, Fallback> {
    charge(control)?;
    if depth > 64 {
        return Ok(false);
    }
    use Expression as E;
    Ok(match expression {
        E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => true,
        E::Exists(_) => false,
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
        | E::Divide(a, b) => pure(a, control, depth + 1)? && pure(b, control, depth + 1)?,
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => pure(a, control, depth + 1)?,
        E::In(a, xs) => {
            let mut safe = pure(a, control, depth + 1)?;
            for x in xs {
                safe &= pure(x, control, depth + 1)?;
            }
            safe
        }
        E::If(a, b, c) => {
            pure(a, control, depth + 1)?
                && pure(b, control, depth + 1)?
                && pure(c, control, depth + 1)?
        }
        E::Coalesce(xs) | E::FunctionCall(_, xs) => {
            let mut safe = true;
            for x in xs {
                safe &= pure(x, control, depth + 1)?;
            }
            safe
        }
    })
}

fn path(
    expression: &PropertyPathExpression,
    control: &mut Control<'_>,
    depth: usize,
) -> Result<Option<PropertyPath>, Fallback> {
    charge(control)?;
    if depth > 64 {
        return Ok(None);
    }
    use PropertyPath as P;
    use PropertyPathExpression as E;
    Ok(Some(match expression {
        E::NamedNode(n) => {
            if crate::predicate_reads::computed(n.as_str()) {
                return Ok(None);
            }
            admission::admit_iri(n, control)?;
            P::Predicate(n.clone())
        }
        E::Reverse(p) => {
            let Some(p) = path(p, control, depth + 1)? else {
                return Ok(None);
            };
            P::Inverse(Box::new(p))
        }
        E::Sequence(a, b) | E::Alternative(a, b) => {
            let (Some(a), Some(b)) = (path(a, control, depth + 1)?, path(b, control, depth + 1)?)
            else {
                return Ok(None);
            };
            if matches!(expression, E::Sequence(..)) {
                P::Sequence(vec![a, b])
            } else {
                P::Alternative(vec![a, b])
            }
        }
        E::ZeroOrMore(p) => {
            let Some(p) = path(p, control, depth + 1)? else {
                return Ok(None);
            };
            P::ZeroOrMore(Box::new(p))
        }
        E::OneOrMore(p) => {
            let Some(p) = path(p, control, depth + 1)? else {
                return Ok(None);
            };
            P::OneOrMore(Box::new(p))
        }
        E::ZeroOrOne(p) => {
            let Some(p) = path(p, control, depth + 1)? else {
                return Ok(None);
            };
            P::ZeroOrOne(Box::new(p))
        }
        _ => return Ok(None),
    }))
}

pub(super) fn reads(
    query: &Query,
    anchors: &[(&str, Vec<PropertyPath>)],
    control: &mut Control<'_>,
) -> Result<Reads, Fallback> {
    let (Query::Select { pattern, .. }
    | Query::Ask { pattern, .. }
    | Query::Construct { pattern, .. }
    | Query::Describe { pattern, .. }) = query;
    charge(control)?;
    let mut pattern = pattern;
    loop {
        charge(control)?;
        pattern = match pattern {
            GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => inner,
            _ => break,
        };
    }
    analyze(pattern, anchors, control, 0)
}

fn analyze(
    pattern: &GraphPattern,
    anchors: &[(&str, Vec<PropertyPath>)],
    control: &mut Control<'_>,
    depth: usize,
) -> Result<Reads, Fallback> {
    charge(control)?;
    if depth > 64 {
        return Ok(Reads::Indirect);
    }
    use GraphPattern as G;
    Ok(match pattern {
        G::Bgp { patterns } => {
            let mut out = Vec::new();
            let mut unanchored = false;
            for triple in patterns {
                charge(control)?;
                if matches!(&triple.predicate, NamedNodePattern::NamedNode(p) if crate::predicate_reads::computed(p.as_str()))
                {
                    return Ok(Reads::Indirect);
                }
                let (prefix, forward) = if let Some(p) = anchor(&triple.subject, anchors) {
                    (p, true)
                } else if let Some(p) = anchor(&triple.object, anchors) {
                    (p, false)
                } else {
                    unanchored = true;
                    continue;
                };
                let pred = match &triple.predicate {
                    NamedNodePattern::NamedNode(n) => {
                        admission::admit_iri(n, control)?;
                        Some(n.clone())
                    }
                    NamedNodePattern::Variable(_) => None,
                };
                let prefix = admission::prefix(prefix, control)?;
                charge(control)?;
                out.push(Read {
                    prefix,
                    pred,
                    out: forward,
                });
            }
            if unanchored {
                if out.is_empty() {
                    Reads::Global
                } else {
                    Reads::Indirect
                }
            } else {
                Reads::Local(out)
            }
        }
        G::Path {
            subject,
            path: expression,
            object,
        } => {
            let (prefix, forward) = if let Some(p) = anchor(subject, anchors) {
                (p, true)
            } else if let Some(p) = anchor(object, anchors) {
                (p, false)
            } else {
                return Ok(Reads::Global);
            };
            let Some(path) = path(expression, control, 0)? else {
                return Ok(Reads::Indirect);
            };
            let normalized = admission::nnf(&path, !forward, control)?;
            let mut out = Vec::new();
            for (tail, pred, dir) in admission::steps(&normalized, control)? {
                let mut full = admission::prefix(prefix, control)?;
                full.extend(tail);
                charge(control)?;
                out.push(Read {
                    prefix: full,
                    pred: Some(pred),
                    out: dir == Dir::Out,
                });
            }
            Reads::Local(out)
        }
        G::Filter { expr, inner } => {
            let reads = analyze(inner, anchors, control, depth + 1)?;
            if matches!(reads, Reads::Global) {
                Reads::Global
            } else if pure(expr, control, 0)? {
                reads
            } else {
                Reads::Indirect
            }
        }
        // These already require global analysis in the ordinary guard.
        G::Graph { .. }
        | G::Service { .. }
        | G::Minus { .. }
        | G::Values { .. }
        | G::Project { .. } => Reads::Global,
        _ => Reads::Indirect,
    })
}

/// A necessary condition for a change to affect a disconnected pattern.
/// A matching delta invalidates the shape even if a later join filters it out.
#[derive(Clone, Debug)]
pub(super) struct Watch {
    pub predicate: oxrdf::NamedNode,
    pub subject: Option<oxrdf::NamedNode>,
    pub object: Option<oxrdf::NamedNode>,
}

/// Split only after the connected-path analysis failed. Scope boundaries clear
/// anchors: a subquery variable with the same spelling need not be correlated.
pub(super) fn split(
    query: &Query,
    anchors: &[(&str, Vec<PropertyPath>)],
    watches: &mut Vec<Watch>,
    control: &mut Control<'_>,
) -> Result<Vec<super::Dep>, Fallback> {
    let (Query::Select {
        pattern,
        dataset: None,
        ..
    }
    | Query::Ask {
        pattern,
        dataset: None,
        ..
    }) = query
    else {
        return Err(Fallback::Sparql);
    };
    let mut root = pattern;
    while let GraphPattern::Project { inner, .. }
    | GraphPattern::Distinct { inner }
    | GraphPattern::Reduced { inner }
    | GraphPattern::Slice { inner, .. } = root
    {
        root = inner;
    }
    let mut out = Vec::new();
    let mut stack = vec![(root, anchors)];
    let mut left = super::MAX_DEPS;
    while let Some((g, scope)) = stack.pop() {
        charge(control)?;
        left = left.checked_sub(1).ok_or(Fallback::Budget)?;
        use GraphPattern as G;
        match g {
            G::Bgp { patterns } => {
                for t in patterns {
                    charge(control)?;
                    left = left.checked_sub(1).ok_or(Fallback::Budget)?;
                    let NamedNodePattern::NamedNode(p) = &t.predicate else {
                        return Err(Fallback::Sparql);
                    };
                    if crate::predicate_reads::computed(p.as_str()) {
                        return Err(Fallback::Sparql);
                    }
                    // copied into the dependency and into its watch
                    admission::admit_iri(p, control)?;
                    admission::admit_iri(p, control)?;
                    for t in [&t.subject, &t.object] {
                        if let TermPattern::NamedNode(n) = t {
                            admission::admit_iri(n, control)?;
                        }
                    }
                    let constant = |t: &TermPattern| match t {
                        TermPattern::NamedNode(n) => Some(n.clone()),
                        _ => None,
                    };
                    let (prefix, dir) = if let Some(path) = anchor(&t.subject, scope) {
                        (admission::prefix(path, control)?, Dir::Out)
                    } else if let Some(path) = anchor(&t.object, scope) {
                        (admission::prefix(path, control)?, Dir::In)
                    } else {
                        let index = watches.len();
                        watches.push(Watch {
                            predicate: p.clone(),
                            subject: constant(&t.subject),
                            object: constant(&t.object),
                        });
                        (Vec::new(), Dir::Watch(index))
                    };
                    out.push(super::Dep {
                        prefix,
                        pred: Some(p.clone()),
                        dir,
                    });
                }
            }
            G::Path { path: expr, .. } => match analyze(g, scope, control, 0)? {
                Reads::Local(reads) => out.extend(reads.into_iter().map(super::Dep::from)),
                Reads::Indirect => return Err(Fallback::Sparql),
                Reads::Global => {
                    // A disconnected zero-length path can gain a node when
                    // any predicate changes. Only watch non-nullable paths.
                    let mut paths = vec![expr];
                    while let Some(e) = paths.pop() {
                        charge(control)?;
                        left = left.checked_sub(1).ok_or(Fallback::Budget)?;
                        use PropertyPathExpression as P;
                        match e {
                            P::NamedNode(n) if !crate::predicate_reads::computed(n.as_str()) => {
                                admission::admit_iri(n, control)?;
                                admission::admit_iri(n, control)?;
                                let index = watches.len();
                                watches.push(Watch {
                                    predicate: n.clone(),
                                    subject: None,
                                    object: None,
                                });
                                out.push(super::Dep {
                                    prefix: Vec::new(),
                                    pred: Some(n.clone()),
                                    dir: Dir::Watch(index),
                                });
                            }
                            P::Sequence(a, b) | P::Alternative(a, b) => {
                                paths.extend([a.as_ref(), b.as_ref()])
                            }
                            P::Reverse(p) | P::OneOrMore(p) => paths.push(p),
                            _ => return Err(Fallback::Sparql),
                        }
                    }
                }
            },
            G::Join { left, right } | G::Union { left, right } | G::Minus { left, right } => {
                stack.extend([(left.as_ref(), scope), (right.as_ref(), scope)]);
            }
            G::LeftJoin {
                left,
                right,
                expression: None,
            } => stack.extend([(left.as_ref(), scope), (right.as_ref(), scope)]),
            G::Filter { expr, inner }
            | G::Extend {
                expression: expr,
                inner,
                ..
            } => {
                stack.push((inner, scope));
                match expr {
                    Expression::Exists(sub) => stack.push((sub, scope)),
                    Expression::Not(e) if matches!(**e, Expression::Exists(_)) => {
                        if let Expression::Exists(sub) = &**e {
                            stack.push((sub, scope));
                        }
                    }
                    e if pure(e, control, 0)? => {}
                    _ => return Err(Fallback::Sparql),
                }
            }
            G::Project { inner, .. } => stack.push((inner, &[])),
            G::Reduced { inner } | G::Distinct { inner } | G::Slice { inner, .. } => {
                stack.push((inner, scope))
            }
            G::Group {
                inner, aggregates, ..
            } => {
                use spargebra::algebra::AggregateExpression as A;
                for (_, a) in aggregates {
                    match a {
                        A::CountSolutions { .. } => {}
                        A::FunctionCall { expr, .. } if pure(expr, control, 0)? => {}
                        _ => return Err(Fallback::Sparql),
                    }
                }
                stack.push((inner, scope));
            }
            G::Values { .. } => {}
            // The guard filters its change set to the selected data graphs.
            // Even a constant GRAPH can read outside that set, including via
            // the ARQ union and default aliases.
            G::Graph { .. } => return Err(Fallback::Sparql),
            _ => return Err(Fallback::Sparql),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Query {
        spargebra::SparqlParser::new().parse_query(text).unwrap()
    }

    #[test]
    fn graph_membership_cannot_be_decided_by_a_predicate_watch() {
        for name in [
            "urn:ref",
            "urn:x-arq:DefaultGraph",
            "urn:x-arq:UnionGraph",
            "urn:x-sparkles:inferred",
        ] {
            for body in ["", "OPTIONAL { ?s <urn:p> ?o }", "$this <urn:p> ?o"] {
                let query = parse(&format!(
                    "SELECT $this WHERE {{ GRAPH <{name}> {{ {body} }} }}"
                ));
                assert!(matches!(
                    split(&query, &[("this", Vec::new())], &mut Vec::new(), &mut None),
                    Err(Fallback::Sparql)
                ));
            }
        }
    }

    #[test]
    fn directly_anchored_queries_match_existing_dependency_reads() {
        for text in [
            "SELECT $this WHERE { $this <urn:p> ?value }",
            "SELECT $this WHERE { ?value <urn:p> $this }",
            "SELECT $this WHERE { $this <urn:p> ?value FILTER(?value != 1) }",
            "SELECT $this WHERE { $this (^<urn:p>/<urn:q>*)* ?value }",
        ] {
            let query = parse(text);
            let anchors = [("this", Vec::new())];
            let expected = crate::localize::reads(&query, &anchors).unwrap();
            let mut units = 0;
            let mut check = || {
                units += 1;
                Ok(())
            };
            let Reads::Local(actual) = reads(&query, &anchors, &mut Some(&mut check)).unwrap()
            else {
                panic!("direct anchor was not localized: {text}")
            };
            assert_eq!(actual, expected, "{text}");
            assert!(units > 0);
        }
    }

    #[test]
    fn bounded_query_production_observes_control_before_large_path_copies() {
        let path = std::iter::repeat_n("<urn:p>", 300)
            .collect::<Vec<_>>()
            .join("/");
        let query = parse(&format!("SELECT $this WHERE {{ $this ({path})* ?value }}"));
        let mut units = 0;
        let mut check = || {
            units += 1;
            if units > 20 {
                Err(Fallback::Budget)
            } else {
                Ok(())
            }
        };
        assert!(matches!(
            reads(&query, &[("this", Vec::new())], &mut Some(&mut check)),
            Err(Fallback::Budget)
        ));
        assert_eq!(units, 21);
    }
    #[test]
    fn excessive_query_path_depth_is_left_to_the_connected_analysis() {
        let path = std::iter::repeat_n("<urn:p>", 100)
            .collect::<Vec<_>>()
            .join("/");
        let query = parse(&format!("SELECT $this WHERE {{ $this ({path})* ?value }}"));
        let mut check = || Ok(());
        assert!(matches!(
            reads(&query, &[("this", Vec::new())], &mut Some(&mut check)),
            Ok(Reads::Indirect)
        ));
        assert!(matches!(
            crate::localize::reads_controlled(
                &query,
                &[("this", Vec::new())],
                &mut Some(&mut check)
            ),
            Ok(None)
        ));
    }
}
