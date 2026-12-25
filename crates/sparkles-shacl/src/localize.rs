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
//!
//! SPARQL evaluates the operands of a join on their own. A triple pattern of one operand
//! can still be anchored by a variable of the other, since only the solutions that agree
//! on it are kept. `EXISTS`, `OPTIONAL` and `BIND` decide something before the join, when
//! a variable that only the other operand binds has no value yet, so the names that their
//! own group binds and the pre-bound ones are the only variables that anchor them.

use crate::incremental::analysis_control as admission;
use crate::incremental::{Dir, Fallback};
use crate::path::PropertyPath;
use crate::vocab::rdf;
use oxrdf::NamedNode;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::Query;
use spargebra::algebra::{
    AggregateExpression, Expression, GraphPattern, OrderExpression, PropertyPathExpression,
};
use spargebra::term::{BlankNode, NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::sparql::arqpf::{self, PfKind};
use sparkles_core::sparql::patternplan;
use std::borrow::Cow;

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

/// The variables that every solution of a group binds.
type Bound = FxHashSet<String>;

/// What the analysis of a group found.
struct Found {
    /// the nodes reached, those of the patterns joined before the group included
    reach: Reach,
    bound: Bound,
    reads: Vec<Read>,
}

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
        let name = admission::format_text(format_args!("?{v}"), control)?;
        reach.insert(name, Some(vec![prefix]));
    }
    let mut out = match analyze(gp, &reach, &reach, control, 0) {
        Ok(found) => found.reads,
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

/// Whether the node `k` has the value `reach` gives it while a group that binds `bound` is
/// evaluated on its own: a constant, a pre-bound variable or one of the group.
fn visible(k: &str, base: &Reach, bound: &Bound) -> bool {
    !k.starts_with('?') || base.contains_key(k) || bound.contains(k)
}

/// The part of `reach` that is [`visible`] to a group.
fn scoped<'r>(
    reach: &'r Reach,
    base: &Reach,
    bound: &Bound,
    control: &mut Control<'_>,
) -> Result<Cow<'r, Reach>, Fallback> {
    if reach.keys().all(|k| visible(k, base, bound)) {
        return Ok(Cow::Borrowed(reach));
    }
    let mut out = Reach::default();
    for (k, prefixes) in reach {
        admission::charge(control)?;
        if visible(k, base, bound) {
            let k = admission::copy_text(k, control)?;
            out.insert(k, copy_prefixes(prefixes, control)?);
        }
    }
    Ok(Cow::Owned(out))
}

fn copy_reach(reach: &Reach, control: &mut Control<'_>) -> Result<Reach, Fallback> {
    if control.is_some() {
        for (k, prefixes) in reach {
            admission::admit_text(k.len(), control)?;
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

/// The name of a term in [`Reach`], whose whole text is charged before it is made.
fn key(t: &TermPattern, control: &mut Control<'_>) -> R<String> {
    Ok(match t {
        TermPattern::Variable(v) => {
            admission::format_text(format_args!("?{}", v.as_str()), control)?
        }
        // a blank node of a pattern is a variable
        TermPattern::BlankNode(b) => {
            admission::format_text(format_args!("?_:{}", b.as_str()), control)?
        }
        TermPattern::NamedNode(n) => admission::format_text(format_args!("{n}"), control)?,
        TermPattern::Literal(l) => admission::format_text(format_args!("{l}"), control)?,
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
    let (a, b) = (key(s, control)?, key(o, control)?);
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

/// Add the variable `k` to those a group binds.
fn bind(bound: &mut Bound, k: &str, control: &mut Control<'_>) -> Result<(), Fallback> {
    if !bound.contains(k) {
        bound.insert(admission::copy_text(k, control)?);
    }
    Ok(())
}

/// Reach the edges of a basic graph pattern from `reach`, every one of them.
fn bgp(edges: &[Edge], reach: &Reach, control: &mut Control<'_>) -> R<Found> {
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
                    let end = admission::copy_text(&e.b, control)?;
                    reach.insert(end, extend(e, true, &pa, control)?);
                }
                (None, Some(pb)) => {
                    reads_from(e, false, &pb, &mut out, control)?;
                    let end = admission::copy_text(&e.a, control)?;
                    reach.insert(end, extend(e, false, &pb, control)?);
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
    let mut bound = Bound::default();
    for k in edges.iter().flat_map(|e| [&e.a, &e.b]) {
        if k.starts_with('?') {
            bind(&mut bound, k, control)?;
        }
    }
    Ok(Found {
        reach,
        bound,
        reads: out,
    })
}

/// A call of a property function, with the terms of the patterns it was written as.
struct Call<'p> {
    kind: PfKind,
    subject: &'p TermPattern,
    objects: Vec<&'p TermPattern>,
}

/// The most elements of a list argument, as the query engine takes them.
const MAX_ARGUMENTS: usize = 64;

/// The patterns that spell one cell of a list argument.
#[derive(Default)]
struct Cell {
    first: Option<usize>,
    rest: Option<usize>,
    /// more than one pattern gives an element or a next cell
    repeated: bool,
}

/// The calls of a basic graph pattern and its other patterns, without the cells of the
/// calls' list arguments. It borrows every term, and each element of a list is charged for
/// every call that takes the list.
fn take_calls<'p>(
    patterns: &'p [TriplePattern],
    control: &mut Control<'_>,
) -> R<(Vec<Call<'p>>, Vec<&'p TriplePattern>)> {
    for _ in patterns {
        admission::charge(control)?;
    }
    let kind = |t: &TriplePattern| match &t.predicate {
        NamedNodePattern::NamedNode(p) => PfKind::of(p.as_str()),
        NamedNodePattern::Variable(_) => None,
    };
    if !patterns.iter().any(|t| kind(t).is_some()) {
        return Ok((Vec::new(), patterns.iter().collect()));
    }
    let mut lists: FxHashMap<&BlankNode, Cell> = FxHashMap::default();
    for (i, t) in patterns.iter().enumerate() {
        let (TermPattern::BlankNode(b), NamedNodePattern::NamedNode(p)) =
            (&t.subject, &t.predicate)
        else {
            continue;
        };
        let first = *p == rdf::FIRST;
        if first || *p == rdf::REST {
            let cell = lists.entry(b).or_default();
            let slot = if first {
                &mut cell.first
            } else {
                &mut cell.rest
            };
            cell.repeated |= slot.replace(i).is_some();
        }
    }
    let mut used = vec![false; patterns.len()];
    let mut arguments = |t: &'p TermPattern, used: &mut [bool]| -> R<Vec<&'p TermPattern>> {
        let mut at = match t {
            TermPattern::BlankNode(b) if lists.get(b).is_some_and(|c| c.first.is_some()) => b,
            t => return Ok(vec![t]),
        };
        let mut out = Vec::new();
        loop {
            admission::charge(control)?;
            let Some(&Cell {
                first: Some(first),
                rest: Some(rest),
                repeated: false,
            }) = lists.get(at)
            else {
                return Err(Stop::Global);
            };
            used[first] = true;
            used[rest] = true;
            out.push(&patterns[first].object);
            match &patterns[rest].object {
                TermPattern::NamedNode(n) if *n == rdf::NIL => return Ok(out),
                TermPattern::BlankNode(next) if out.len() < MAX_ARGUMENTS => at = next,
                _ => return Err(Stop::Global),
            }
        }
    };
    let mut calls = Vec::new();
    for (i, t) in patterns.iter().enumerate() {
        let Some(kind) = kind(t) else {
            continue;
        };
        used[i] = true;
        let [subject] = arguments(&t.subject, &mut used)?[..] else {
            return Err(Stop::Global);
        };
        calls.push(Call {
            kind,
            subject,
            objects: arguments(&t.object, &mut used)?,
        });
    }
    let rest = patterns
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|(t, _)| t)
        .collect();
    Ok((calls, rest))
}

/// The edges of a basic graph pattern of a controlled analysis, and the variables that
/// its calls compute from other values without reading the graph. A call of a property
/// function whose reads start at its subject is an edge. One that reads an index, such as
/// a text or spatial search, is not localizable.
fn computed_edges(
    patterns: &[TriplePattern],
    control: &mut Control<'_>,
) -> R<(Vec<Edge>, Vec<String>)> {
    // the list arguments of a call are syntax, not patterns over the graph
    let (calls, rest) = take_calls(patterns, control)?;
    let mut edges = Vec::new();
    let mut values = Vec::new();
    for call in &calls {
        let subject = key(call.subject, control)?;
        // calls can share a list, so its elements are copied more than once
        let mut objects = Vec::with_capacity(call.objects.len());
        for t in &call.objects {
            objects.push(key(t, control)?);
        }
        match (call.kind, objects.len()) {
            (PfKind::Member, 1) | (PfKind::Index, 2) => {
                let member = objects.pop().ok_or(Stop::Global)?;
                edges.push(Edge {
                    list: true,
                    ..Edge::new(
                        subject,
                        member,
                        Some(PropertyPath::Sequence(vec![
                            cells(),
                            PropertyPath::Predicate(rdf::FIRST.into_owned()),
                        ])),
                    )
                });
                values.extend(objects);
            }
            // the type and the numbered members of a container are its own edges
            (PfKind::Length | PfKind::Container(_) | PfKind::RdfsMember, 1) => {
                let object = objects.pop().ok_or(Stop::Global)?;
                edges.push(Edge {
                    list: matches!(call.kind, PfKind::Length),
                    forward_only: true,
                    ..Edge::new(subject, object, None)
                });
            }
            // a call with another number of arguments is an error, which validation reports
            (PfKind::Concat, _)
            | (PfKind::StrSplit | PfKind::SplitIri, 2)
            | (PfKind::Str | PfKind::Assign | PfKind::BNode | PfKind::Version, 1) => {
                values.push(subject);
                values.extend(objects);
            }
            _ => return Err(Stop::Global),
        }
    }
    for t in &rest {
        let (a, b) = (key(&t.subject, control)?, key(&t.object, control)?);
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
                admission::admit_iri(n, control)?;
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
        out.insert(admission::copy_text(k, control)?, merged);
    }
    Ok(out)
}

/// The reads of `a` and then of `b`, which the nodes `a` reaches anchor too.
fn ordered(
    a: &GraphPattern,
    b: &GraphPattern,
    base: &Reach,
    reach: &Reach,
    control: &mut Control<'_>,
    depth: usize,
) -> R<Found> {
    let mut a = analyze(a, base, reach, control, depth)?;
    let b = analyze(b, base, &a.reach, control, depth)?;
    a.bound.extend(b.bound);
    a.reads.extend(b.reads);
    a.reach = b.reach;
    Ok(a)
}

/// Analyze a group. `base` has the pre-bound variables, which have their value everywhere,
/// and `reach` also the nodes of the patterns that the group is joined with.
fn analyze(
    gp: &GraphPattern,
    base: &Reach,
    reach: &Reach,
    control: &mut Control<'_>,
    depth: usize,
) -> R<Found> {
    use GraphPattern as G;
    admission::charge(control)?;
    if control.is_some() && depth > MAX_CONTROLLED_DEPTH {
        return Err(Stop::Global);
    }
    let next = depth + 1;
    match gp {
        G::Bgp { patterns } if control.is_some() => {
            let (edges, values) = computed_edges(patterns, control)?;
            let mut out = bgp(&edges, reach, control)?;
            // a computed value is bound, but no path leads to it
            for v in values {
                out.reach.entry(v).or_insert(None);
            }
            Ok(out)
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
                    let (a, b) = (key(&t.subject, control)?, key(&t.object, control)?);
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
        G::Join { left, right } => match ordered(left, right, base, reach, control, next) {
            Err(Stop::Global) => ordered(right, left, base, reach, control, next),
            r => r,
        },
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            let mut out = analyze(left, base, reach, control, next)?;
            let anchors = scoped(&out.reach, base, &out.bound, control)?;
            let mut optional = analyze(right, base, &anchors, control, next)?;
            drop(anchors);
            out.reads.append(&mut optional.reads);
            if let Some(e) = expression {
                for v in &out.bound {
                    bind(&mut optional.bound, v, control)?;
                }
                exists(e, base, &optional, &mut out.reads, control, next)?;
            }
            // the optional part may leave its variables unbound
            Ok(out)
        }
        G::Filter { expr, inner } => {
            let mut out = analyze(inner, base, reach, control, next)?;
            let mut reads = std::mem::take(&mut out.reads);
            exists(expr, base, &out, &mut reads, control, next)?;
            Ok(Found { reads, ..out })
        }
        G::Union { left, right } => {
            let mut l = analyze(left, base, reach, control, next)?;
            let r = analyze(right, base, reach, control, next)?;
            l.reads.extend(r.reads);
            l.bound.retain(|v| r.bound.contains(v));
            Ok(Found {
                reach: both(&l.reach, &r.reach, control)?,
                ..l
            })
        }
        G::Extend {
            inner,
            variable,
            expression,
        } => {
            let mut out = analyze(inner, base, reach, control, next)?;
            let mut reads = std::mem::take(&mut out.reads);
            exists(expression, base, &out, &mut reads, control, next)?;
            if let Expression::Variable(v) = expression {
                let from = admission::format_text(format_args!("?{}", v.as_str()), control)?;
                if visible(&from, base, &out.bound)
                    && let Some(p) = out.reach.get(&from)
                {
                    let p = copy_prefixes(p, control)?;
                    let to =
                        admission::format_text(format_args!("?{}", variable.as_str()), control)?;
                    bind(&mut out.bound, &to, control)?;
                    out.reach.insert(to, p);
                }
            }
            Ok(Found { reads, ..out })
        }
        G::OrderBy { inner, expression } => {
            let mut out = analyze(inner, base, reach, control, next)?;
            let mut reads = std::mem::take(&mut out.reads);
            for e in expression {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = e;
                exists(e, base, &out, &mut reads, control, next)?;
            }
            Ok(Found { reads, ..out })
        }
        G::Group {
            inner,
            variables,
            aggregates,
        } => {
            let mut out = analyze(inner, base, reach, control, next)?;
            let mut reads = std::mem::take(&mut out.reads);
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::CountSolutions { .. } => {}
                    AggregateExpression::FunctionCall { expr, .. } => {
                        exists(expr, base, &out, &mut reads, control, next)?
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
            let mut bound = Bound::default();
            for v in variables {
                let k = admission::format_text(format_args!("?{}", v.as_str()), control)?;
                if visible(&k, base, &out.bound)
                    && let Some(p) = out.reach.get(&k)
                {
                    let p = copy_prefixes(p, control)?;
                    bind(&mut bound, &k, control)?;
                    kept.insert(k, p);
                }
            }
            kept.extend(copy_reach(reach, control)?);
            Ok(Found {
                reach: kept,
                bound,
                reads,
            })
        }
        // subqueries, other graphs, inline data and MINUS
        #[allow(unreachable_patterns)]
        _ => Err(Stop::Global),
    }
}

/// The reads of the `EXISTS` patterns of an expression over the solutions of `group`,
/// anchored by the nodes that have a value there.
fn exists(
    e: &Expression,
    base: &Reach,
    group: &Found,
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
            let anchors = scoped(&group.reach, base, &group.bound, control)?;
            out.extend(analyze(p, base, &anchors, control, next)?.reads);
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
            exists(a, base, group, out, control, next)?;
            exists(b, base, group, out, control, next)
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => {
            exists(a, base, group, out, control, next)
        }
        E::In(a, xs) => {
            exists(a, base, group, out, control, next)?;
            xs.iter()
                .try_for_each(|x| exists(x, base, group, out, control, next))
        }
        E::If(a, b, c) => {
            exists(a, base, group, out, control, next)?;
            exists(b, base, group, out, control, next)?;
            exists(c, base, group, out, control, next)
        }
        E::Coalesce(xs) | E::FunctionCall(_, xs) => xs
            .iter()
            .try_for_each(|x| exists(x, base, group, out, control, next)),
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
            // ?x has no value yet where the inner group decides its EXISTS, OPTIONAL or BIND
            "SELECT $this WHERE { $this ex:p ?x . { $this ex:flag ?f FILTER EXISTS { ?x ex:q ?v } } }",
            "SELECT $this WHERE { $this ex:p ?x . { $this ex:flag ?f OPTIONAL { ?x ex:q ?v } } }",
            "SELECT $this WHERE { $this ex:p ?x . { $this ex:flag ?f BIND(?x AS ?y) } ?y ex:q ?v }",
        ] {
            assert!(reads_of(text).is_none(), "{text}");
        }
        // the inner group binds ?x itself, and a joined pattern is anchored from outside
        for text in [
            "SELECT $this WHERE { $this ex:p ?x . { $this ex:flag ?x FILTER EXISTS { ?x ex:q ?v } } }",
            "SELECT $this WHERE { $this ex:p ?x . { ?x ex:flag ?f FILTER EXISTS { $this ex:q ?v } } }",
        ] {
            assert!(reads_of(text).is_some(), "{text}");
        }
        // both branches bind ?x
        assert!(
            reads_of("SELECT $this WHERE { { $this ex:p ?x } UNION { $this ex:q ?x } ?x ex:r ?z }")
                .is_some()
        );
    }

    #[test]
    fn names_are_charged_in_full_before_they_are_copied() {
        use oxrdf::{Literal, Variable};
        let long = "x".repeat(128 * 50);
        let datatype = NamedNode::new_unchecked(format!("urn:{long}"));
        let terms: [TermPattern; 6] = [
            Variable::new_unchecked(&long).into(),
            BlankNode::new_unchecked(&long).into(),
            datatype.clone().into(),
            Literal::new_simple_literal("\n".repeat(128 * 50)).into(),
            Literal::new_typed_literal("v", datatype).into(),
            Literal::new_language_tagged_literal_unchecked("v", &long).into(),
        ];
        for t in &terms {
            let mut charged = 0;
            let name = key(
                t,
                &mut Some(&mut || {
                    charged += 1;
                    Ok(())
                }),
            )
            .unwrap();
            assert!(charged >= 50);
            assert_eq!(charged, name.len().div_ceil(128));
            // a refusal stops the count, so nothing is copied
            let mut charged = 0;
            let refused = key(
                t,
                &mut Some(&mut || {
                    charged += 1;
                    if charged > 10 {
                        Err(Fallback::Budget)
                    } else {
                        Ok(())
                    }
                }),
            );
            assert!(matches!(refused, Err(Stop::Refused(Fallback::Budget))));
            assert_eq!(charged, 11);
        }
        // the copies of the nodes reached and of the names bound
        let name = format!("?{long}");
        let reach = Reach::from_iter([(name.clone(), None), ("?hidden".to_string(), None)]);
        let bound = Bound::from_iter([name.clone()]);
        let copies: [&dyn Fn(&mut Control<'_>); 4] = [
            &|control| drop(copy_reach(&reach, control).unwrap()),
            &|control| drop(scoped(&reach, &Reach::default(), &bound, control).unwrap()),
            &|control| drop(both(&reach, &reach, control).unwrap()),
            &|control| bind(&mut Bound::default(), &name, control).unwrap(),
        ];
        for copy in copies {
            let mut charged = 0;
            copy(&mut Some(&mut || {
                charged += 1;
                Ok(())
            }));
            assert!(charged >= 51, "{charged}");
        }
    }
}
