//! Planning for `SERVICE path:search` blocks (spec F07).

use super::{Algorithm, DEFAULT_MAX_VISITED, Direction, NS, PathSearchSpec, RDF_REIFIES, bad};
use crate::error::Result;
use crate::sparql::plan::{ActiveGraph, Kind, Node, PT, PathEnd, Planner};
use crate::sparql::table::VarId;
use crate::sparql::value::Value;
use spargebra::algebra::GraphPattern;
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

// ----------------------------------------------------------------- planning ------

/// The parts of a search's block: the configuration triples (those with a `path:`
/// predicate, list arguments taken out), and the rest, the pattern of the edges if any.
pub(in crate::sparql) fn split_block(
    inner: &GraphPattern,
    ns: &str,
    what: &str,
) -> Result<(Vec<TriplePattern>, Option<GraphPattern>)> {
    // a FILTER of the block filters the pattern of the edges
    if let GraphPattern::Filter { expr, inner } = inner {
        let (config, pattern) = split_block(inner, ns, what)?;
        let Some(pattern) = pattern else {
            return Err(bad(
                "a FILTER in the block needs a nested pattern of edges to filter",
            ));
        };
        let filtered = GraphPattern::Filter {
            expr: expr.clone(),
            inner: Box::new(pattern),
        };
        return Ok((config, Some(filtered)));
    }
    fn parts<'g>(gp: &'g GraphPattern, out: &mut Vec<&'g GraphPattern>) {
        match gp {
            GraphPattern::Join { left, right } => {
                parts(left, out);
                parts(right, out);
            }
            _ => out.push(gp),
        }
    }
    let mut all = Vec::new();
    parts(inner, &mut all);
    let mut config = Vec::new();
    let mut rest: Vec<GraphPattern> = Vec::new();
    for gp in all {
        let GraphPattern::Bgp { patterns } = gp else {
            rest.push(gp.clone());
            continue;
        };
        let mut patterns = patterns.clone();
        let is_param = |t: &TriplePattern| matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_str().starts_with(ns));
        // a list argument's rdf:first / rdf:rest triples are part of its parameter
        let heads: Vec<TermPattern> = patterns
            .iter()
            .filter(|t| is_param(t))
            .map(|t| t.object.clone())
            .filter(|o| matches!(o, TermPattern::BlankNode(_)))
            .collect();
        let mut lists = Vec::new();
        for h in heads {
            if let Some(items) = super::super::textpf::take_list(&mut patterns, &h, what)? {
                lists.push((h, items));
            }
        }
        let mut edges = Vec::new();
        for t in patterns {
            if is_param(&t) {
                let o = lists
                    .iter()
                    .find(|(h, _)| *h == t.object)
                    .map(|(_, items)| items);
                config.push(match o {
                    // the list, as one object the parameter decodes
                    Some(items) => TriplePattern {
                        object: list_term(items),
                        ..t
                    },
                    None => t,
                });
            } else {
                edges.push(t);
            }
        }
        if !edges.is_empty() {
            rest.push(GraphPattern::Bgp { patterns: edges });
        }
    }
    let pattern = rest.into_iter().reduce(|l, r| GraphPattern::Join {
        left: Box::new(l),
        right: Box::new(r),
    });
    Ok((config, pattern))
}

/// A list argument kept in one term until its parameter decodes it: a triple term whose
/// subject is a marker blank node, predicate `rdf:first` and object the first element,
/// nested in the subject for the next elements.
fn list_term(items: &[TermPattern]) -> TermPattern {
    let mut t = TermPattern::BlankNode(spargebra::term::BlankNode::new_unchecked(LIST_END));
    for item in items.iter().rev() {
        t = TermPattern::Triple(Box::new(TriplePattern {
            subject: t,
            predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::FIRST.into_owned()),
            object: item.clone(),
        }));
    }
    t
}

/// The elements of a list kept by [`list_term`], or `None` when `t` is not one.
pub(in crate::sparql) fn list_items(t: &TermPattern) -> Option<Vec<TermPattern>> {
    let mut items = Vec::new();
    let mut t = t;
    loop {
        match t {
            TermPattern::BlankNode(b) if b.as_str() == LIST_END => return Some(items),
            TermPattern::Triple(tp) if matches!(&tp.predicate, NamedNodePattern::NamedNode(n) if *n == oxrdf::vocab::rdf::FIRST) =>
            {
                items.push(tp.object.clone());
                t = &tp.subject;
            }
            _ => return None,
        }
    }
}

/// The label of the marker that ends a list kept by [`list_term`].
const LIST_END: &str = "sparklesPathListEnd";

/// A `SERVICE path:search { … }` call as a leaf (with its nested pattern of edges as its
/// child).
pub(in crate::sparql) fn path_search_leaf(
    p: &mut Planner<'_>,
    inner: &GraphPattern,
    g: &ActiveGraph,
) -> Result<Node> {
    let (patterns, edge_gp) = split_block(inner, NS, "path:search")?;
    let patterns = &patterns;
    if patterns.is_empty() {
        return Err(bad("missing path:source and path:target"));
    }
    let subject = &patterns[0].subject;
    let ctx = p.ctx;
    let mut algorithm = None;
    let (mut source, mut target) = (None, None);
    let mut preds: Option<Vec<u64>> = None;
    let mut dirs: Vec<Option<Direction>> = Vec::new();
    let mut pred_names = Vec::new();
    let mut exclude: Vec<u64> = Vec::new();
    let mut exclude_names: Vec<String> = Vec::new();
    let mut max_degree = None;
    let mut direction = None;
    let (mut start, mut end_var) = (None, None);
    let (mut min_len, mut max_len, mut k, mut limit, mut max_visited) =
        (None, None, None, None, None);
    let (mut weight, mut default_weight) = (None, None);
    let mut outs: [Option<VarId>; 8] = [None; 8];
    const OUT_NAMES: [&str; 8] = [
        "pathIndex",
        "edgeIndex",
        "edgeSubject",
        "edgePredicate",
        "edgeObject",
        "length",
        "cost",
        "edge",
    ];
    fn once<T>(slot: &mut Option<T>, v: T, name: &str) -> Result<()> {
        if slot.replace(v).is_some() {
            return Err(bad(format!("path:{name} is given twice")));
        }
        Ok(())
    }
    let direction_of = |t: &TermPattern, name: &str| -> Result<Direction> {
        Ok(match t {
            TermPattern::NamedNode(n) => match n.as_str().strip_prefix(NS) {
                Some("forward") => Direction::Forward,
                Some("backward") => Direction::Backward,
                Some("both") => Direction::Both,
                _ => {
                    return Err(bad(format!(
                        "unknown direction {n} in path:{name} (path:forward, path:backward or path:both)"
                    )));
                }
            },
            _ => return Err(bad(format!("path:{name} takes a path: IRI"))),
        })
    };
    let iri_in_ns = |t: &TermPattern, name: &str| -> Result<String> {
        match t {
            TermPattern::NamedNode(n) if n.as_str().starts_with(NS) => {
                Ok(n.as_str()[NS.len()..].to_string())
            }
            _ => Err(bad(format!("path:{name} takes a path: IRI"))),
        }
    };
    let integer = |t: &TermPattern, name: &str| -> Result<u64> {
        match t {
            TermPattern::Literal(l)
                if l.datatype()
                    .as_str()
                    .starts_with("http://www.w3.org/2001/XMLSchema#")
                    && l.datatype() != oxrdf::vocab::xsd::STRING =>
            {
                l.value()
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| bad(format!("path:{name} takes a non-negative integer")))
            }
            TermPattern::Variable(_) | TermPattern::BlankNode(_) => {
                Err(bad(format!("path:{name} must be a constant")))
            }
            _ => Err(bad(format!("path:{name} takes a non-negative integer"))),
        }
    };
    let output = |t: &TermPattern, name: &str| -> Result<VarId> {
        match t {
            TermPattern::Variable(_) | TermPattern::BlankNode(_) => match p.term_pattern(t) {
                PT::V(v) => Ok(v),
                PT::C(_) => Err(bad(format!("path:{name} must be an unbound variable"))),
            },
            _ => Err(bad(format!("path:{name} must be a variable"))),
        }
    };
    for tp in patterns {
        if tp.subject != *subject {
            return Err(bad(
                "the configuration triples must share one subject (one search per SERVICE)",
            ));
        }
        let NamedNodePattern::NamedNode(pn) = &tp.predicate else {
            return Err(bad("a parameter must be a path: IRI, not a variable"));
        };
        let Some(name) = pn.as_str().strip_prefix(NS) else {
            return Err(bad(format!("unknown parameter <{}>", pn.as_str())));
        };
        let o = &tp.object;
        match name {
            "source" | "target" => {
                let end = match o {
                    TermPattern::Triple(_) => return Err(bad(format!("path:{name} takes a term"))),
                    _ => match p.term_pattern(o) {
                        PT::C(id) => PathEnd::Const(id),
                        PT::V(v) => PathEnd::Var(v),
                    },
                };
                once(
                    if name == "source" {
                        &mut source
                    } else {
                        &mut target
                    },
                    end,
                    name,
                )?;
            }
            "algorithm" => {
                let a = match iri_in_ns(o, name)?.as_str() {
                    "shortest" => Algorithm::Shortest,
                    "allShortest" => Algorithm::AllShortest,
                    "kShortest" => Algorithm::KShortest,
                    "all" => Algorithm::All,
                    other => {
                        return Err(bad(format!(
                            "unknown algorithm path:{other} (path:shortest, path:allShortest, path:kShortest or path:all)"
                        )));
                    }
                };
                once(&mut algorithm, a, name)?;
            }
            "direction" => {
                let d = match iri_in_ns(o, name)?.as_str() {
                    "forward" => Direction::Forward,
                    "backward" => Direction::Backward,
                    "both" => Direction::Both,
                    other => {
                        return Err(bad(format!(
                            "unknown direction path:{other} (path:forward, path:backward or path:both)"
                        )));
                    }
                };
                once(&mut direction, d, name)?;
            }
            "predicate" => {
                // an IRI, or a list of an IRI and its own direction
                let (n, d) = match (o, list_items(o)) {
                    (TermPattern::NamedNode(n), _) => (n.clone(), None),
                    (_, Some(items)) => match items.as_slice() {
                        [TermPattern::NamedNode(n), d] => (n.clone(), Some(direction_of(d, name)?)),
                        _ => {
                            return Err(bad(
                                "path:predicate takes an IRI, or a list of an IRI and a direction such as (ex:p path:backward)",
                            ));
                        }
                    },
                    _ => return Err(bad("path:predicate takes an IRI")),
                };
                if pred_names.iter().any(|(x, _)| x == n.as_str()) {
                    return Err(bad(format!("path:predicate {n} is given twice")));
                }
                pred_names.push((n.as_str().to_string(), d));
                let list = preds.get_or_insert_with(Vec::new);
                if let Some(id) = ctx.snap.lookup_iri(n.as_str())
                    && !list.contains(&id.0)
                {
                    list.push(id.0);
                    dirs.push(d);
                }
            }
            "excludePredicate" => {
                let TermPattern::NamedNode(n) = o else {
                    return Err(bad("path:excludePredicate takes an IRI"));
                };
                if exclude_names.iter().any(|x| x == n.as_str()) {
                    return Err(bad(format!("path:excludePredicate {n} is given twice")));
                }
                exclude_names.push(n.as_str().to_string());
                // a predicate the store does not have has no triples to skip
                if let Some(id) = ctx.snap.lookup_iri(n.as_str()) {
                    exclude.push(id.0);
                }
            }
            "maxDegree" => once(&mut max_degree, integer(o, name)?, name)?,
            "start" => once(&mut start, output(o, name)?, name)?,
            "end" => once(&mut end_var, output(o, name)?, name)?,
            "minLength" => once(&mut min_len, integer(o, name)?, name)?,
            "maxLength" => once(&mut max_len, integer(o, name)?, name)?,
            "k" => once(&mut k, integer(o, name)?, name)?,
            "limit" => once(&mut limit, integer(o, name)?, name)?,
            "maxVisited" => once(&mut max_visited, integer(o, name)?, name)?,
            "weight" => {
                let TermPattern::NamedNode(n) = o else {
                    return Err(bad("path:weight takes an IRI"));
                };
                once(
                    &mut weight,
                    (n.as_str().to_string(), ctx.snap.lookup_iri(n.as_str())),
                    name,
                )?;
            }
            "defaultWeight" => {
                let w = match o {
                    TermPattern::Literal(l) => {
                        super::super::value::approx_f64(&Value::from_literal(l))
                    }
                    _ => None,
                };
                match w {
                    Some(w) if w >= 0.0 && w.is_finite() => once(&mut default_weight, w, name)?,
                    _ => return Err(bad("path:defaultWeight takes a non-negative number")),
                }
            }
            _ => {
                let Some(i) = OUT_NAMES.iter().position(|n| *n == name) else {
                    return Err(bad(format!("unknown parameter path:{name}")));
                };
                once(&mut outs[i], output(o, name)?, name)?;
            }
        }
    }
    let source = source.ok_or_else(|| bad("missing path:source"))?;
    let target = target.ok_or_else(|| bad("missing path:target"))?;
    // edges from a nested pattern: its variables of an edge's ends, no predicates
    let edge_pattern = match (&edge_gp, start, end_var) {
        (None, None, None) => None,
        (Some(_), Some(s), Some(e)) if s != e => {
            if !pred_names.is_empty() {
                return Err(bad(
                    "path:predicate and a nested pattern of edges cannot be combined; put the predicates in the pattern",
                ));
            }
            if !exclude_names.is_empty() {
                return Err(bad(
                    "path:excludePredicate and a nested pattern of edges cannot be combined; filter the pattern instead",
                ));
            }
            for (i, what) in [(3, "path:edgePredicate"), (7, "path:edge")] {
                if outs[i].is_some() {
                    return Err(bad(format!(
                        "{what} needs edges from predicates; the edges of a nested pattern have no triple"
                    )));
                }
            }
            if weight.is_some() {
                return Err(bad(
                    "path:weight needs edges from predicates; the edges of a nested pattern have no triple",
                ));
            }
            Some((s, e))
        }
        (Some(_), Some(_), Some(_)) => {
            return Err(bad("path:start and path:end need two variables"));
        }
        (Some(_), _, _) => {
            return Err(bad(
                "a nested pattern of edges needs path:start and path:end, the variables of each edge's ends",
            ));
        }
        (None, _, _) => {
            return Err(bad(
                "path:start and path:end name the variables of a nested pattern of edges, and the block has none",
            ));
        }
    };
    if !pred_names.is_empty() && !exclude_names.is_empty() {
        return Err(bad(
            "path:excludePredicate cannot be combined with path:predicate; name the predicates to follow or the ones to skip",
        ));
    }
    if max_degree == Some(0) {
        return Err(bad("path:maxDegree must be positive"));
    }
    exclude.sort_unstable();
    exclude.dedup();
    let algorithm = algorithm.unwrap_or(Algorithm::Shortest);
    let min_len =
        u32::try_from(min_len.unwrap_or(1)).map_err(|_| bad("path:minLength is too large"))?;
    let max_len = max_len
        .map(|m| u32::try_from(m).map_err(|_| bad("path:maxLength is too large")))
        .transpose()?;
    if matches!(algorithm, Algorithm::Shortest | Algorithm::AllShortest) && min_len > 1 {
        return Err(bad(
            "path:minLength above 1 needs path:kShortest or path:all",
        ));
    }
    let k = match (algorithm, k) {
        (Algorithm::KShortest, None) => return Err(bad("path:kShortest needs path:k")),
        (Algorithm::KShortest, Some(0)) => return Err(bad("path:k must be positive")),
        (Algorithm::KShortest, Some(k)) => usize::try_from(k).unwrap_or(usize::MAX),
        (_, Some(_)) => return Err(bad("path:k applies to path:kShortest only")),
        (_, None) => 1,
    };
    if algorithm == Algorithm::All && max_len.is_none() {
        return Err(bad("path:all needs path:maxLength"));
    }
    if limit == Some(0) {
        return Err(bad("path:limit must be positive"));
    }
    if max_visited == Some(0) {
        return Err(bad("path:maxVisited must be positive"));
    }
    if default_weight.is_some() && weight.is_none() {
        return Err(bad("path:defaultWeight needs path:weight"));
    }
    // each output its own variable, none of them the source or the target
    let mut seen: Vec<VarId> = Vec::new();
    for v in outs.iter().flatten() {
        let clash = seen.contains(v)
            || matches!(source, PathEnd::Var(s) if s == *v)
            || matches!(target, PathEnd::Var(t) if t == *v);
        if clash {
            return Err(bad(format!(
                "?{} is bound by two parameters; each output needs its own variable",
                ctx.var_name(*v)
            )));
        }
        seen.push(*v);
    }
    let mut vars: Vec<VarId> = Vec::new();
    for v in [&source, &target]
        .into_iter()
        .filter_map(|e| match e {
            PathEnd::Var(v) => Some(*v),
            PathEnd::Const(_) => None,
        })
        .chain(outs.iter().flatten().copied())
    {
        if !vars.contains(&v) {
            vars.push(v);
        }
    }
    let Some((graph, graph_var)) = p.graph_filter(g)? else {
        return Ok(Node::empty(vars));
    };
    if graph_var.is_some() {
        return Err(bad(
            "GRAPH ?g around a path search is not supported; name the graph or use the default graph",
        ));
    }
    let direction = direction.unwrap_or(Direction::Forward);
    let directions: Vec<Direction> = dirs.iter().map(|d| d.unwrap_or(direction)).collect();
    let end = |e: &PathEnd| match e {
        PathEnd::Var(v) => format!("?{}", ctx.var_name(*v)),
        PathEnd::Const(id) => ctx
            .plan_term(*id)
            .map_or_else(|| format!("{id:?}"), |t| t.to_string()),
    };
    let desc = format!(
        "{} {} → {} via {}{} {}{}{}{}{}{}{}",
        algorithm.name(),
        end(&source),
        end(&target),
        if edge_pattern.is_some() {
            "the nested pattern".to_string()
        } else if pred_names.is_empty() {
            "every predicate".to_string()
        } else {
            pred_names
                .iter()
                .map(|(p, d)| match d {
                    None => format!("<{p}>"),
                    Some(Direction::Forward) => format!("<{p}>(forward)"),
                    Some(Direction::Backward) => format!("<{p}>(backward)"),
                    Some(Direction::Both) => format!("<{p}>(both)"),
                })
                .collect::<Vec<_>>()
                .join(" ")
        },
        if exclude_names.is_empty() {
            String::new()
        } else {
            format!(
                " except {}",
                exclude_names
                    .iter()
                    .map(|p| format!("<{p}>"))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        },
        match direction {
            Direction::Forward => "forward",
            Direction::Backward => "backward",
            Direction::Both => "both ways",
        },
        if min_len != 1 {
            format!(" min={min_len}")
        } else {
            String::new()
        },
        max_len.map_or(String::new(), |m| format!(" max={m}")),
        if algorithm == Algorithm::KShortest {
            format!(" k={k}")
        } else {
            String::new()
        },
        limit.map_or(String::new(), |l| format!(" limit={l}")),
        max_degree.map_or(String::new(), |d| format!(" maxDegree={d}")),
        weight
            .as_ref()
            .map_or(String::new(), |(w, _)| format!(" weight=<{w}>")),
    );
    let edge_vars = [outs[1], outs[2], outs[3], outs[4], outs[7]];
    // the pattern's own variables stay inside it
    let edges_node = match &edge_gp {
        Some(gp) if edge_pattern.is_some() => {
            let n = p.plan(gp, g, Vec::new())?;
            for (v, name) in [
                (edge_pattern.unwrap().0, "start"),
                (edge_pattern.unwrap().1, "end"),
            ] {
                if !n.vars.contains(&v) {
                    return Err(bad(format!(
                        "path:{name} ?{} is not a variable of the nested pattern",
                        ctx.var_name(v)
                    )));
                }
            }
            Some(n)
        }
        _ => None,
    };
    let spec = PathSearchSpec {
        algorithm,
        source,
        target,
        predicates: if edge_pattern.is_some() {
            Some(Vec::new())
        } else {
            preds
        },
        directions,
        edge_pattern,
        direction,
        exclude,
        max_degree,
        min_len,
        max_len,
        k,
        limit: limit.map(|l| usize::try_from(l).unwrap_or(usize::MAX)),
        max_visited: max_visited.unwrap_or(DEFAULT_MAX_VISITED),
        weight: weight.map(|(_, id)| id.map(|i| i.0)),
        default_weight: default_weight.unwrap_or(1.0),
        reifies: ctx.snap.lookup_iri(RDF_REIFIES).map(|i| i.0),
        path_index: outs[0],
        edge_index: outs[1],
        edge_s: outs[2],
        edge_p: outs[3],
        edge_o: outs[4],
        edge: outs[7],
        length: outs[5],
        cost: outs[6],
        graph,
    };
    let est = 100.0;
    let mut n = Node::leaf(Kind::PathSearch(Box::new(spec)), vars, est, desc);
    if let Some(e) = edges_node {
        n.cost += e.cost;
        n.children.push(e);
    }
    // a path of length zero has no edge
    if min_len == 0 {
        n.certain.retain(|v| !edge_vars.contains(&Some(*v)));
    }
    n.cost = 10_000.0;
    Ok(n)
}

/// The search attached to the rest of its group (`left`), which binds its source or
/// target.
pub(in crate::sparql) fn attach(p: &Planner<'_>, left: Node, search: Node) -> Result<Node> {
    let Kind::PathSearch(spec) = &search.kind else {
        unreachable!("a path search");
    };
    let unbound = |e: &PathEnd| matches!(e, PathEnd::Var(v) if !left.vars.contains(v));
    if unbound(&spec.source) && unbound(&spec.target) {
        let name = |e: &PathEnd| match e {
            PathEnd::Var(v) => p.ctx.var_name(*v),
            PathEnd::Const(_) => String::new(),
        };
        return Err(bad(format!(
            "neither path:source ?{} nor path:target ?{} is bound by the rest of the group; bind one, for example with VALUES",
            name(&spec.source),
            name(&spec.target)
        )));
    }
    let mut vars = left.vars.clone();
    for v in &search.vars {
        if !vars.contains(v) {
            vars.push(*v);
        }
    }
    let mut certain = left.certain.clone();
    certain.extend(search.certain.iter().copied());
    let est = (left.est * 10.0).max(1.0);
    // the input first, then the nested pattern of edges if any
    let mut children = vec![left];
    children.extend(search.children);
    Ok(Node {
        dist: vars.iter().map(|&v| (v, est)).collect(),
        cost: children[0].cost + est * 100.0,
        vars,
        certain,
        sorted: Vec::new(),
        est,
        desc: search.desc,
        kind: search.kind,
        children,
    })
}
