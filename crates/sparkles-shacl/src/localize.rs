//! Localizable SHACL-SPARQL (C10 §6.3): which edges a SPARQL-based constraint reads,
//! relative to its focus node, when every triple pattern of its query is anchored there.
//!
//! The patterns of a query form a graph whose nodes are its variables, blank nodes and
//! constants. Starting from the pre-bound `$this` (and `$value`, which the shape's path
//! reaches), each pattern that shares a node with the part reached so far extends it: a
//! pattern `?a p ?b` reached at `?a` over the path `π` reads the `p` edges whose subject
//! is a node `π` reaches from the focus node, and reaches `?b` over `π/p`. Every edge a
//! solution matches is then reached from the focus node over edges the same solution
//! matches, so in the state the solution belongs to, a changed edge it matches is found
//! from the focus node by the reversed path. Those reads become dependencies of the
//! shape, like the reads of its paths ([`crate::incremental`]).
//!
//! A query is not localizable, and its shape is validated in full on every write, when
//! some pattern is not anchored (it may match anywhere), or when it has a subquery,
//! `GRAPH`, `SERVICE`, `VALUES`, `MINUS`, a negated property set inside a longer path,
//! or more than [`MAX_PREFIXES`] ways to reach one node. Negation (`FILTER NOT EXISTS`)
//! and `OPTIONAL` are localizable when their patterns are anchored by the enclosing
//! ones. A variable bound only by one branch of a `UNION`, or only inside an
//! `OPTIONAL`, does not anchor the patterns after it, because a solution may leave it
//! unbound.

use crate::incremental::analysis_control as admission;
use crate::incremental::{Dir, Fallback};
use crate::path::PropertyPath;
use crate::vocab::rdf;
use oxrdf::NamedNode;
use rustc_hash::FxHashMap;
use spargebra::Query;
use spargebra::algebra::{
    AggregateExpression, Expression, GraphPattern, OrderExpression, PropertyPathExpression,
};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::sparql::arqpf::{self, PfKind};
use sparkles_core::sparql::patternplan;

/// Ways to reach one node of a query past which it is not localized.
pub(crate) const MAX_PREFIXES: usize = 16;

/// One read of a query: the edges with predicate `pred` (any, for `None`) whose subject
/// (`out`) or object is a node `prefix` reaches from the focus node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Read {
    pub prefix: Vec<PropertyPath>,
    pub pred: Option<NamedNode>,
    pub out: bool,
}

/// Why an analysis stopped: the query is not localizable, or the caller's control
/// refused a copy the analysis was about to make.
#[derive(Debug)]
enum Stop {
    Global,
    Refused(Fallback),
}

impl From<Fallback> for Stop {
    fn from(f: Fallback) -> Stop {
        Stop::Refused(f)
    }
}

type R<T> = Result<T, Stop>;

/// The admission of an analysis that a form check runs. `None` for the write guard, whose
/// analysis is made once per shapes graph and copies freely.
type Control<'a> = Option<&'a mut dyn FnMut() -> Result<(), Fallback>>;

/// The paths from the focus node to one node.
type Prefixes = Vec<Vec<PropertyPath>>;

/// The paths from the focus node to each node reached; `None`: reached over a
/// variable predicate, so no path leads to it.
type Reach = FxHashMap<String, Option<Prefixes>>;

/// Deeper patterns and paths of a controlled analysis are not localized.
const MAX_CONTROLLED_DEPTH: usize = 64;

/// The edges a query reads, when they are all anchored at the pre-bound variables
/// `anchors` (each with the paths from the focus node to its value).
pub(crate) fn reads(q: &Query, anchors: &[(&str, Vec<PropertyPath>)]) -> Option<Vec<Read>> {
    reads_controlled(q, anchors, &mut None).unwrap_or(None)
}

/// [`reads`] under the admission of a form check: every copy of a path or a term is
/// charged before it is made, and a refusal is an error rather than an answer. A
/// controlled analysis also localizes the property functions and computed predicates
/// whose reads start at a node it reached, which the write guard validates in full.
pub(crate) fn reads_controlled(
    q: &Query,
    anchors: &[(&str, Vec<PropertyPath>)],
    control: &mut Control<'_>,
) -> Result<Option<Vec<Read>>, Fallback> {
    let mut gp = match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    };
    // the solution modifiers of the query itself (a nested one is a subquery)
    loop {
        gp = match gp {
            GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => inner,
            _ => break,
        };
    }
    let mut reach = Reach::default();
    for (v, prefix) in anchors {
        let prefix = admission::prefix(prefix, control)?;
        reach.insert(format!("?{v}"), Some(vec![prefix]));
    }
    let mut out = match analyze(gp, &reach, control, 0) {
        Ok((_, out)) => out,
        Err(Stop::Global) => return Ok(None),
        Err(Stop::Refused(f)) => return Err(f),
    };
    let mut seen = Vec::with_capacity(out.len());
    let mut refused = None;
    out.retain(|r| {
        if refused.is_some() || seen.contains(r) {
            return false;
        }
        if let Err(f) = admit_read(r, control) {
            refused = Some(f);
            return false;
        }
        seen.push(r.clone());
        true
    });
    match refused {
        Some(f) => Err(f),
        None => Ok(Some(out)),
    }
}

fn admit_read(r: &Read, control: &mut Control<'_>) -> Result<(), Fallback> {
    admission::admit_prefix(&r.prefix, control)?;
    if let Some(p) = &r.pred {
        admission::admit_iri(p, control)?;
    }
    Ok(())
}

fn copy_prefixes(
    prefixes: &Option<Prefixes>,
    control: &mut Control<'_>,
) -> Result<Option<Prefixes>, Fallback> {
    let Some(prefixes) = prefixes else {
        return Ok(None);
    };
    for p in prefixes {
        admission::admit_prefix(p, control)?;
    }
    Ok(Some(prefixes.clone()))
}

fn copy_reach(reach: &Reach, control: &mut Control<'_>) -> Result<Reach, Fallback> {
    if control.is_some() {
        for prefixes in reach.values() {
            admission::charge(control)?;
            for p in prefixes.iter().flatten() {
                admission::admit_prefix(p, control)?;
            }
        }
    }
    Ok(reach.clone())
}

/// A pattern as an edge of the query graph: from `a` to `b` over `path` (`None`: any
/// one predicate).
struct Edge {
    a: String,
    b: String,
    path: Option<PropertyPath>,
    /// the solutions also depend on every cell of the list that starts at `a`
    list: bool,
    /// the reads can only start at `a`
    forward_only: bool,
}

impl Edge {
    fn new(a: String, b: String, path: Option<PropertyPath>) -> Edge {
        Edge {
            a,
            b,
            path,
            list: false,
            forward_only: false,
        }
    }
}

fn key(t: &TermPattern) -> R<String> {
    Ok(match t {
        TermPattern::Variable(v) => format!("?{}", v.as_str()),
        // a blank node of a pattern is a variable
        TermPattern::BlankNode(b) => format!("?_:{}", b.as_str()),
        TermPattern::NamedNode(n) => n.to_string(),
        TermPattern::Literal(l) => l.to_string(),
        TermPattern::Triple(_) => return Err(Stop::Global),
    })
}

/// A property path without negated property sets.
fn path(p: &PropertyPathExpression, control: &mut Control<'_>, depth: usize) -> R<PropertyPath> {
    use PropertyPathExpression as E;
    admission::charge(control)?;
    if control.is_some() && depth > MAX_CONTROLLED_DEPTH {
        return Err(Stop::Global);
    }
    let mut b = |x: &E| path(x, control, depth + 1).map(Box::new);
    Ok(match p {
        E::NamedNode(n) => {
            if control.is_some() && crate::predicate_reads::computed(n.as_str()) {
                return Err(Stop::Global);
            }
            admission::admit_iri(n, control)?;
            PropertyPath::Predicate(n.clone())
        }
        E::Reverse(x) => PropertyPath::Inverse(b(x)?),
        E::Sequence(x, y) => PropertyPath::Sequence(vec![*b(x)?, *b(y)?]),
        E::Alternative(x, y) => PropertyPath::Alternative(vec![*b(x)?, *b(y)?]),
        E::ZeroOrMore(x) => PropertyPath::ZeroOrMore(b(x)?),
        E::OneOrMore(x) => PropertyPath::OneOrMore(b(x)?),
        E::ZeroOrOne(x) => PropertyPath::ZeroOrOne(b(x)?),
        E::NegatedPropertySet(_)
        | E::Range { .. }
        | E::Distinct(_)
        | E::Multi(_)
        | E::Shortest(_) => return Err(Stop::Global),
    })
}

/// The edge of a path pattern: a negated property set alone (or reversed) reads one
/// edge with any predicate.
fn path_edge(
    s: &TermPattern,
    p: &PropertyPathExpression,
    o: &TermPattern,
    control: &mut Control<'_>,
) -> R<Edge> {
    let (a, b) = (key(s)?, key(o)?);
    Ok(match p {
        PropertyPathExpression::NegatedPropertySet(_) => Edge::new(a, b, None),
        PropertyPathExpression::Reverse(x)
            if matches!(**x, PropertyPathExpression::NegatedPropertySet(_)) =>
        {
            Edge::new(b, a, None)
        }
        p => Edge::new(a, b, Some(path(p, control, 0)?)),
    })
}

/// The reads of an edge from its end `from` (its start when `forward`), reached over
/// `prefixes`; `None` when no path leads there.
fn reads_from(
    e: &Edge,
    forward: bool,
    prefixes: &Option<Prefixes>,
    out: &mut Vec<Read>,
    control: &mut Control<'_>,
) -> R<()> {
    let prefixes = prefixes.as_ref().ok_or(Stop::Global)?;
    for pre in prefixes {
        match &e.path {
            None => out.push(Read {
                prefix: admission::prefix(pre, control)?,
                pred: None,
                out: forward,
            }),
            Some(p) => {
                let p = admission::nnf(p, !forward, control)?;
                for (rest, pred, dir) in admission::steps(&p, control)? {
                    let mut prefix = admission::prefix(pre, control)?;
                    prefix.extend(rest);
                    out.push(Read {
                        prefix,
                        pred: Some(pred),
                        out: dir == Dir::Out,
                    });
                }
            }
        }
    }
    Ok(())
}

/// The reads of a list function whose list is reached over `prefixes`: both edges of
/// every cell, and whether another cell leads to its first one, which decides the lists
/// that a call with an unbound subject finds.
fn list_reads(prefixes: &Prefixes, out: &mut Vec<Read>, control: &mut Control<'_>) -> R<()> {
    for pre in prefixes {
        out.push(Read {
            prefix: admission::prefix(pre, control)?,
            pred: Some(rdf::REST.into_owned()),
            out: false,
        });
        for p in [rdf::FIRST, rdf::REST] {
            let mut prefix = admission::prefix(pre, control)?;
            prefix.push(cells());
            out.push(Read {
                prefix,
                pred: Some(p.into_owned()),
                out: true,
            });
        }
    }
    Ok(())
}

/// The path from a list to each of its cells.
fn cells() -> PropertyPath {
    PropertyPath::ZeroOrMore(Box::new(PropertyPath::Predicate(rdf::REST.into_owned())))
}

/// The paths to the far end of an edge, from the paths to its near end.
fn extend(
    e: &Edge,
    forward: bool,
    prefixes: &Option<Prefixes>,
    control: &mut Control<'_>,
) -> R<Option<Prefixes>> {
    let (Some(p), Some(prefixes)) = (e.path.as_ref(), prefixes.as_ref()) else {
        return Ok(None);
    };
    let step = admission::nnf(p, !forward, control)?;
    let mut out = Vec::new();
    for pre in prefixes {
        let mut v = admission::prefix(pre, control)?;
        admission::admit_path(&step, control)?;
        v.push(step.clone());
        out.push(v);
    }
    Ok(Some(out))
}

/// Reach the edges of a basic graph pattern from `reach`, every one of them.
fn bgp(edges: &[Edge], reach: &Reach, control: &mut Control<'_>) -> R<(Reach, Vec<Read>)> {
    let mut reach = copy_reach(reach, control)?;
    let mut out = Vec::new();
    let mut done = vec![false; edges.len()];
    loop {
        let mut progress = false;
        for (i, e) in edges.iter().enumerate() {
            admission::charge(control)?;
            if done[i] {
                continue;
            }
            let pa = reach
                .get(&e.a)
                .map(|p| copy_prefixes(p, control))
                .transpose()?;
            let pb = reach
                .get(&e.b)
                .map(|p| copy_prefixes(p, control))
                .transpose()?;
            match (pa, pb) {
                (None, None) => continue,
                (None, Some(_)) if e.forward_only => continue,
                (Some(pa), None) => {
                    reads_from(e, true, &pa, &mut out, control)?;
                    reach.insert(e.b.clone(), extend(e, true, &pa, control)?);
                }
                (None, Some(pb)) => {
                    reads_from(e, false, &pb, &mut out, control)?;
                    reach.insert(e.a.clone(), extend(e, false, &pb, control)?);
                }
                // neither path passes through this edge
                (Some(pa), Some(pb)) => {
                    if pa.is_some() || e.forward_only {
                        reads_from(e, true, &pa, &mut out, control)?;
                    } else {
                        reads_from(e, false, &pb, &mut out, control)?;
                    }
                }
            }
            if e.list {
                let list = reach.get(&e.a).and_then(Option::as_ref);
                list_reads(list.ok_or(Stop::Global)?, &mut out, control)?;
            }
            done[i] = true;
            progress = true;
        }
        if !progress {
            break;
        }
    }
    if done.contains(&false) {
        return Err(Stop::Global);
    }
    if reach
        .values()
        .any(|p| p.as_ref().is_some_and(|p| p.len() > MAX_PREFIXES))
    {
        return Err(Stop::Global);
    }
    Ok((reach, out))
}

/// The edges of a basic graph pattern of a controlled analysis, and the variables that
/// its calls compute from other values without reading the graph. A call of a property
/// function whose reads start at its subject is an edge. One that reads an index, such as
/// a text or spatial search, is not localizable.
fn computed_edges(
    patterns: &[TriplePattern],
    control: &mut Control<'_>,
) -> R<(Vec<Edge>, Vec<String>)> {
    for t in patterns {
        for term in [&t.subject, &t.object] {
            admission::charge(control)?;
            match term {
                TermPattern::NamedNode(n) => admission::admit_iri(n, control)?,
                TermPattern::Literal(l) => {
                    for _ in 0..l.value().len().div_ceil(128) {
                        admission::charge(control)?;
                    }
                }
                _ => {}
            }
        }
        if let NamedNodePattern::NamedNode(n) = &t.predicate {
            admission::admit_iri(n, control)?;
        }
    }
    // the list arguments of a call are syntax, not patterns over the graph
    let (calls, rest) = arqpf::take_calls(patterns).map_err(|_| Stop::Global)?;
    let mut edges = Vec::new();
    let mut values = Vec::new();
    for call in &calls {
        admission::charge(control)?;
        let subject = key(&call.subject)?;
        let objects = call.object.iter().map(key).collect::<R<Vec<_>>>()?;
        let any = |b: &str| Edge {
            forward_only: true,
            ..Edge::new(subject.clone(), b.to_string(), None)
        };
        match (call.kind, objects.as_slice()) {
            (PfKind::Member, [m]) | (PfKind::Index, [_, m]) => {
                edges.push(Edge {
                    list: true,
                    ..Edge::new(
                        subject.clone(),
                        m.clone(),
                        Some(PropertyPath::Sequence(vec![
                            cells(),
                            PropertyPath::Predicate(rdf::FIRST.into_owned()),
                        ])),
                    )
                });
                values.extend(objects.iter().take(objects.len() - 1).cloned());
            }
            (PfKind::Length, [n]) => edges.push(Edge {
                list: true,
                ..any(n)
            }),
            // the type and the numbered members of a container are its own edges
            (PfKind::Container(_) | PfKind::RdfsMember, [m]) => edges.push(any(m)),
            (
                PfKind::StrSplit
                | PfKind::Concat
                | PfKind::Str
                | PfKind::SplitIri
                | PfKind::Assign
                | PfKind::BNode
                | PfKind::Version,
                _,
            ) => {
                values.push(subject);
                values.extend(objects);
            }
            _ => return Err(Stop::Global),
        }
    }
    for t in &rest {
        let (a, b) = (key(&t.subject)?, key(&t.object)?);
        edges.push(match &t.predicate {
            NamedNodePattern::NamedNode(n)
                if n.as_str() == arqpf::RDFS_MEMBER
                    || n.as_str() == patternplan::HAS_PREDICATE
                    || n.as_str() == patternplan::QL_HAS_PREDICATE =>
            {
                Edge {
                    forward_only: true,
                    ..Edge::new(a, b, None)
                }
            }
            NamedNodePattern::NamedNode(n) if crate::predicate_reads::computed(n.as_str()) => {
                return Err(Stop::Global);
            }
            NamedNodePattern::NamedNode(n) => {
                Edge::new(a, b, Some(PropertyPath::Predicate(n.clone())))
            }
            NamedNodePattern::Variable(_) => Edge::new(a, b, None),
        });
    }
    Ok((edges, values))
}

/// The nodes reached on both sides, with the paths of either.
fn both(l: &Reach, r: &Reach, control: &mut Control<'_>) -> R<Reach> {
    let mut out = Reach::default();
    for (k, pl) in l {
        admission::charge(control)?;
        let Some(pr) = r.get(k) else { continue };
        let merged = match (pl, pr) {
            (Some(_), Some(b)) => {
                let mut v = copy_prefixes(pl, control)?.unwrap_or_default();
                for p in b {
                    if !v.contains(p) {
                        v.push(admission::prefix(p, control)?);
                    }
                }
                Some(v)
            }
            _ => None,
        };
        out.insert(k.clone(), merged);
    }
    Ok(out)
}

/// The reads of `a` and then of `b`, which the nodes `a` reaches anchor too.
fn ordered(
    a: &GraphPattern,
    b: &GraphPattern,
    reach: &Reach,
    control: &mut Control<'_>,
    depth: usize,
) -> R<(Reach, Vec<Read>)> {
    let (r1, mut d1) = analyze(a, reach, control, depth)?;
    let (r2, d2) = analyze(b, &r1, control, depth)?;
    d1.extend(d2);
    Ok((r2, d1))
}

fn analyze(
    gp: &GraphPattern,
    reach: &Reach,
    control: &mut Control<'_>,
    depth: usize,
) -> R<(Reach, Vec<Read>)> {
    use GraphPattern as G;
    admission::charge(control)?;
    if control.is_some() && depth > MAX_CONTROLLED_DEPTH {
        return Err(Stop::Global);
    }
    let next = depth + 1;
    match gp {
        G::Bgp { patterns } if control.is_some() => {
            let (edges, values) = computed_edges(patterns, control)?;
            let (mut reach, out) = bgp(&edges, reach, control)?;
            // a computed value is bound, but no path leads to it
            for v in values {
                reach.entry(v).or_insert(None);
            }
            Ok((reach, out))
        }
        G::Bgp { patterns } => {
            if patterns.iter().any(|triple| {
                matches!(&triple.predicate,
                NamedNodePattern::NamedNode(p) if crate::predicate_reads::computed(p.as_str()))
            }) {
                return Err(Stop::Global);
            }
            let edges = patterns
                .iter()
                .map(|t| {
                    let (a, b) = (key(&t.subject)?, key(&t.object)?);
                    Ok(match &t.predicate {
                        NamedNodePattern::NamedNode(n) => {
                            Edge::new(a, b, Some(PropertyPath::Predicate(n.clone())))
                        }
                        NamedNodePattern::Variable(_) => Edge::new(a, b, None),
                    })
                })
                .collect::<R<Vec<_>>>()?;
            bgp(&edges, reach, control)
        }
        G::Path {
            subject,
            path,
            object,
        } => {
            let edge = path_edge(subject, path, object, control)?;
            bgp(&[edge], reach, control)
        }
        G::Join { left, right } => match ordered(left, right, reach, control, next) {
            Err(Stop::Global) => ordered(right, left, reach, control, next),
            r => r,
        },
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            let (r1, mut d) = analyze(left, reach, control, next)?;
            let (r2, d2) = analyze(right, &r1, control, next)?;
            d.extend(d2);
            if let Some(e) = expression {
                exists(e, &r2, &mut d, control, next)?;
            }
            // the optional part may leave its variables unbound
            Ok((r1, d))
        }
        G::Filter { expr, inner } => {
            let (r, mut d) = analyze(inner, reach, control, next)?;
            exists(expr, &r, &mut d, control, next)?;
            Ok((r, d))
        }
        G::Union { left, right } => {
            let (r1, mut d) = analyze(left, reach, control, next)?;
            let (r2, d2) = analyze(right, reach, control, next)?;
            d.extend(d2);
            Ok((both(&r1, &r2, control)?, d))
        }
        G::Extend {
            inner,
            variable,
            expression,
        } => {
            let (mut r, mut d) = analyze(inner, reach, control, next)?;
            exists(expression, &r, &mut d, control, next)?;
            if let Expression::Variable(v) = expression
                && let Some(p) = r.get(&format!("?{}", v.as_str()))
            {
                let p = copy_prefixes(p, control)?;
                r.insert(format!("?{}", variable.as_str()), p);
            }
            Ok((r, d))
        }
        G::OrderBy { inner, expression } => {
            let (r, mut d) = analyze(inner, reach, control, next)?;
            for e in expression {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = e;
                exists(e, &r, &mut d, control, next)?;
            }
            Ok((r, d))
        }
        G::Group {
            inner,
            variables,
            aggregates,
        } => {
            let (r, mut d) = analyze(inner, reach, control, next)?;
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::CountSolutions { .. } => {}
                    AggregateExpression::FunctionCall { expr, .. } => {
                        exists(expr, &r, &mut d, control, next)?
                    }
                    // ARQ's AGG with other than one argument, and FOLD, whose order is
                    // its own
                    AggregateExpression::Call { .. } | AggregateExpression::Fold { .. } => {
                        return Err(Stop::Global);
                    }
                }
            }
            // only the grouping variables stay in scope
            let mut kept = Reach::default();
            for v in variables {
                let k = format!("?{}", v.as_str());
                if let Some(p) = r.get(&k) {
                    let p = copy_prefixes(p, control)?;
                    kept.insert(k, p);
                }
            }
            kept.extend(copy_reach(reach, control)?);
            Ok((kept, d))
        }
        // subqueries, other graphs, inline data and MINUS
        #[allow(unreachable_patterns)]
        _ => Err(Stop::Global),
    }
}

/// The reads of the `EXISTS` patterns of an expression, anchored by `reach`.
fn exists(
    e: &Expression,
    reach: &Reach,
    out: &mut Vec<Read>,
    control: &mut Control<'_>,
    depth: usize,
) -> R<()> {
    use Expression as E;
    admission::charge(control)?;
    if control.is_some() && depth > MAX_CONTROLLED_DEPTH {
        return Err(Stop::Global);
    }
    let next = depth + 1;
    match e {
        E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => Ok(()),
        E::Exists(p) => {
            let (_, d) = analyze(p, reach, control, next)?;
            out.extend(d);
            Ok(())
        }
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
        | E::Divide(a, b) => {
            exists(a, reach, out, control, next)?;
            exists(b, reach, out, control, next)
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => exists(a, reach, out, control, next),
        E::In(a, xs) => {
            exists(a, reach, out, control, next)?;
            xs.iter()
                .try_for_each(|x| exists(x, reach, out, control, next))
        }
        E::If(a, b, c) => {
            exists(a, reach, out, control, next)?;
            exists(b, reach, out, control, next)?;
            exists(c, reach, out, control, next)
        }
        E::Coalesce(xs) | E::FunctionCall(_, xs) => xs
            .iter()
            .try_for_each(|x| exists(x, reach, out, control, next)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(text: &str) -> Query {
        spargebra::SparqlParser::new()
            .with_prefix("ex", "http://ex.org/")
            .unwrap()
            .parse_query(text)
            .unwrap()
    }

    fn reads_of(text: &str) -> Option<Vec<String>> {
        let r = reads(&q(text), &[("this", Vec::new())])?;
        let mut v: Vec<String> = r
            .iter()
            .map(|r| {
                let pre: Vec<String> = r.prefix.iter().map(|p| p.to_sparql()).collect();
                format!(
                    "{} {} {}",
                    pre.join("/"),
                    r.pred.as_ref().map_or("*".into(), |p| p
                        .as_str()
                        .trim_start_matches("http://ex.org/")
                        .to_string()),
                    if r.out { "out" } else { "in" }
                )
            })
            .collect();
        v.sort();
        Some(v)
    }

    #[test]
    fn anchored_queries_are_localized() {
        // uniqueness of a key
        assert_eq!(
            reads_of(
                "SELECT $this WHERE { $this ex:key ?k . ?other ex:key ?k . FILTER(?other != $this) }"
            )
            .unwrap(),
            [" key out", "<http://ex.org/key> key in"]
        );
        // negation anchored by the enclosing pattern, and a path
        assert_eq!(
            reads_of("SELECT $this WHERE { $this ex:a/ex:b ?x FILTER NOT EXISTS { ?x ex:c ?y } }")
                .unwrap(),
            [
                " a out",
                "<http://ex.org/a> b out",
                "<http://ex.org/a>/<http://ex.org/b> c out"
            ]
        );
        // a variable predicate at the focus node
        assert_eq!(
            reads_of("SELECT $this WHERE { $this ?p ?o }").unwrap(),
            [" * out"]
        );
        // aggregates over anchored patterns
        assert!(
            reads_of(
                "SELECT $this (COUNT(?x) AS ?n) WHERE { $this ex:p ?x } GROUP BY $this HAVING (?n > 2)"
            )
            .is_some()
        );
        // a query that reads nothing
        assert_eq!(
            reads_of("SELECT $this WHERE { }").unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn unanchored_queries_are_not() {
        for text in [
            "SELECT $this WHERE { ?x ex:p ?y }",
            "SELECT $this WHERE { $this ex:p ?x . ?y ex:q ?z }",
            "SELECT $this WHERE { FILTER NOT EXISTS { ?y ex:q ?z } }",
            "SELECT $this WHERE { GRAPH ?g { $this ex:p ?x } }",
            "SELECT $this WHERE { { SELECT ?x WHERE { ?x ex:p ?y } } $this ex:q ?x }",
            // ?x may be unbound: the pattern after the union matches anywhere
            "SELECT $this WHERE { { $this ex:p ?x } UNION { $this ex:q ?y } ?x ex:r ?z }",
            // ?x may be unbound after OPTIONAL
            "SELECT $this WHERE { $this ex:p ?y OPTIONAL { $this ex:q ?x } ?x ex:r ?z }",
            // no path reaches ?o over a variable predicate
            "SELECT $this WHERE { $this ?p ?o . ?o ex:r ?z }",
            "SELECT $this WHERE { $this !ex:p/ex:q ?o }",
        ] {
            assert!(reads_of(text).is_none(), "{text}");
        }
        // both branches bind ?x
        assert!(
            reads_of("SELECT $this WHERE { { $this ex:p ?x } UNION { $this ex:q ?x } ?x ex:r ?z }")
                .is_some()
        );
    }
}
