//! From a query's algebra to a circuit of incremental operators (spec F13 §3.2, §4).
//!
//! The compiler works on the parsed algebra rather than on the planner's tree, because
//! the planner fuses operators (index joins, stars, key filters) whose boundaries the
//! incremental rules need. Joins of triple patterns, also under `GRAPH` and in simple
//! paths, become one basic graph pattern node, whose own probes choose their order.
//! Every subtree outside the fragment of §4.1 becomes a `recompute` node, and features
//! without a value per snapshot are refused (§4.5).

use super::footprint::{Entry, FGraph, Footprint};
use super::ops::bgp::{Bgp, GSlot, Pat, Slot};
use super::ops::distinct::Distinct;
use super::ops::exists::{ExistsOp, Probes, exists_patterns};
use super::ops::first::First;
use super::ops::group::{AggKind, AggSpec, Group};
use super::ops::join::Join;
use super::ops::linear::{Extend, Filter, Project, Union, Values};
use super::ops::matching::{MatchMode, MatchOp};
use super::ops::recompute::Recompute;
use super::ops::template::{TSlot, Template};
use super::ops::window::Window;
use super::ops::{Node, Op};
use super::zset::ZSet;
use oxrdf::{NamedNode, Term, Variable};
use rustc_hash::FxHashMap;
use spargebra::Query;
use spargebra::algebra::{
    AggregateExpression, AggregateFunction, Expression, Function, GraphPattern as GP,
    OrderExpression, PropertyPathExpression as PPE, QueryDataset,
};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::error::{ComponentError, Error, Result};
use sparkles_core::sparql::viewsvc::{ViewPatterns, limit_columns as scope_vars};

/// The prefix of the variables the compiler adds for the inner nodes of paths. A SPARQL
/// variable name cannot hold `#`, so no query variable takes one of these names.
const HIDDEN: &str = "#incr";
/// The most alternatives a path expands to before it is recomputed instead.
const MAX_PATH_ALTERNATIVES: usize = 16;

/// What a circuit's result is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Kind {
    Select,
    Ask,
    Construct,
}

/// A compiled query.
#[derive(Clone, Debug)]
pub struct Compiled {
    pub kind: Kind,
    /// every variable of the circuit, by number
    pub vars: Vec<String>,
    pub root: Node,
    pub footprint: Footprint,
    /// the query's base IRI
    pub base: Option<oxiri::Iri<String>>,
    /// the query's pattern and dataset clause, which a circuit over inferred data reads
    /// its footprint from
    pub pattern: GP,
    pub dataset: Option<QueryDataset>,
    pub(crate) rebuild_patterns: ViewPatterns,
}

/// The footprint of `gp` read in the default graph.
pub(crate) fn pattern_footprint(gp: &GP) -> Footprint {
    let mut fp = Footprint::default();
    footprint_of(gp, &Scope::Default, &mut fp);
    fp
}

/// The error of a query that cannot be a view or a live query (`400 not-incremental`).
pub fn not_incremental(feature: &str) -> Error {
    Error::Component(Box::new(ComponentError::new(
        "views",
        "not-incremental",
        format!("{feature} cannot be used in a view or a live query"),
    )))
}

/// The active graph of a subtree.
#[derive(Clone, Debug)]
enum Scope {
    Default,
    Graph(NamedNode),
    Var(Variable),
}

impl Scope {
    fn fgraph(&self) -> FGraph {
        match self {
            Scope::Default => FGraph::Default,
            Scope::Graph(n) => FGraph::Graph(Term::NamedNode(n.clone())),
            Scope::Var(_) => FGraph::Named,
        }
    }

    fn wrap(&self, gp: GP) -> GP {
        match self {
            Scope::Default => gp,
            Scope::Graph(n) => GP::Graph {
                name: NamedNodePattern::NamedNode(n.clone()),
                inner: Box::new(gp),
            },
            Scope::Var(v) => GP::Graph {
                name: NamedNodePattern::Variable(v.clone()),
                inner: Box::new(gp),
            },
        }
    }
}

/// The feature that makes a query unfit for a view, if any (spec F13 §4.5).
pub fn refused(q: &Query) -> Option<String> {
    let pattern = match q {
        Query::Select { pattern, .. } | Query::Ask { pattern, .. } => pattern,
        Query::Construct {
            pattern,
            graph_templates,
            ..
        } => {
            if !graph_templates.is_empty() {
                return Some("a GRAPH block in a CONSTRUCT template".into());
            }
            pattern
        }
        Query::Describe { .. } => return Some("DESCRIBE".into()),
    };
    let mut found = None;
    refused_gp(pattern, &mut found);
    found
}

fn refused_expr(e: &Expression, found: &mut Option<String>) {
    if found.is_some() {
        return;
    }
    use Expression as E;
    match e {
        E::FunctionCall(f, args) => {
            let name = match f {
                Function::Now => Some("NOW"),
                Function::Rand => Some("RAND"),
                Function::Uuid => Some("UUID"),
                Function::StrUuid => Some("STRUUID"),
                Function::BNode => Some("BNODE"),
                _ => None,
            };
            if let Some(n) = name {
                *found = Some(n.into());
                return;
            }
            for a in args {
                refused_expr(a, found);
            }
        }
        E::Exists(p) => refused_gp(p, found),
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
            refused_expr(a, found);
            refused_expr(b, found);
        }
        E::In(a, l) => {
            refused_expr(a, found);
            for x in l {
                refused_expr(x, found);
            }
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => refused_expr(a, found),
        E::If(a, b, c) => {
            refused_expr(a, found);
            refused_expr(b, found);
            refused_expr(c, found);
        }
        E::Coalesce(l) => {
            for x in l {
                refused_expr(x, found);
            }
        }
        _ => {}
    }
}

/// Whether `iri` names a property function, which computes its answers instead of
/// matching stored triples.
pub(super) fn property_function(iri: &str) -> bool {
    iri == sparkles_core::sparql::arqpf::RDFS_MEMBER
        || sparkles_core::sparql::catalog::property_functions()
            .iter()
            .any(|f| f == iri)
}

/// Whether the predicate `iri` names a function the query engine computes, whose answers
/// read triples the pattern does not name. The GeoSPARQL relations and metric properties
/// count as computed whether or not the dataset rewrites them, since the classifier does not
/// see the dataset's configuration and a pattern that is evaluated again is always correct.
pub(crate) fn computed_predicate(iri: &str) -> bool {
    property_function(iri)
        || iri == sparkles_core::sparql::patternplan::HAS_PREDICATE
        || iri == sparkles_core::sparql::patternplan::QL_HAS_PREDICATE
        || sparkles_core::sparql::georewrite::computed_predicate(iri, true)
}

/// The search property functions, which read indexes built after the commit.
fn search_function(iri: &str) -> Option<&'static str> {
    if iri == sparkles_core::sparql::textpf::TEXT_QUERY {
        Some("text:query")
    } else if iri == sparkles_core::sparql::textpf::TEXT_ENTITY {
        Some("text:entity")
    } else if iri == sparkles_core::vector::VECTOR_SEARCH {
        Some("spk:vectorSearch")
    } else if iri == sparkles_core::sparql::hybrid::HYBRID_SEARCH {
        Some("spk:hybridSearch")
    } else if iri.starts_with("http://jena.apache.org/spatial#") {
        Some("spatial property functions")
    } else {
        None
    }
}

fn refused_gp(gp: &GP, found: &mut Option<String>) {
    if found.is_some() {
        return;
    }
    match gp {
        GP::Bgp { patterns } => {
            for t in patterns {
                if let NamedNodePattern::NamedNode(p) = &t.predicate
                    && let Some(f) = search_function(p.as_str())
                {
                    *found = Some(f.into());
                    return;
                }
            }
        }
        GP::Service { name, .. } => {
            let what = match name {
                NamedNodePattern::NamedNode(n) if n.as_str() == super::VIEW_READ => {
                    "SERVICE view:read".to_string()
                }
                NamedNodePattern::NamedNode(_)
                    if sparkles_core::sparql::history_svc::is_changes(name) =>
                {
                    "SERVICE hist:changes".to_string()
                }
                NamedNodePattern::NamedNode(_)
                    if sparkles_core::sparql::history_svc::is_periods(name) =>
                {
                    "SERVICE hist:periods".to_string()
                }
                NamedNodePattern::NamedNode(_)
                    if sparkles_core::sparql::pathsearch::is_search(name) =>
                {
                    "SERVICE path:search".to_string()
                }
                _ => "SERVICE".to_string(),
            };
            *found = Some(what);
        }
        GP::Filter { expr, inner } => {
            refused_expr(expr, found);
            refused_gp(inner, found);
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
            refused_expr(expression, found);
            refused_gp(inner, found);
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if let Some(e) = expression {
                refused_expr(e, found);
            }
            refused_gp(left, found);
            refused_gp(right, found);
        }
        GP::Join { left, right }
        | GP::Lateral { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => {
            refused_gp(left, found);
            refused_gp(right, found);
        }
        GP::OrderBy { inner, expression } => {
            for o in expression {
                let e = match o {
                    spargebra::algebra::OrderExpression::Asc(e)
                    | spargebra::algebra::OrderExpression::Desc(e) => e,
                };
                refused_expr(e, found);
            }
            refused_gp(inner, found);
        }
        GP::Group {
            inner, aggregates, ..
        } => {
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::FunctionCall { expr, .. } => refused_expr(expr, found),
                    AggregateExpression::Call { args, .. } => {
                        for arg in args {
                            refused_expr(arg, found);
                        }
                    }
                    AggregateExpression::Fold { expr, value, .. } => {
                        refused_expr(expr, found);
                        if let Some(v) = value {
                            refused_expr(v, found);
                        }
                    }
                    AggregateExpression::CountSolutions { .. } => {}
                }
            }
            refused_gp(inner, found);
        }
        GP::Graph { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. } => refused_gp(inner, found),
        GP::Path { .. } | GP::Values { .. } => {}
    }
}

/// Whether a path matches the empty path, which joins every node of the graph to
/// itself and a bound end term to itself whether or not it is a node of the graph.
fn nullable(p: &PPE) -> bool {
    match p {
        PPE::ZeroOrMore(_) | PPE::ZeroOrOne(_) => true,
        PPE::Range { min, path, .. } => *min == 0 || nullable(path),
        PPE::Reverse(a) | PPE::Distinct(a) | PPE::Multi(a) | PPE::Shortest(a) => nullable(a),
        PPE::OneOrMore(a) => nullable(a),
        PPE::Sequence(a, b) => nullable(a) && nullable(b),
        PPE::Alternative(a, b) => nullable(a) || nullable(b),
        PPE::NamedNode(_) | PPE::NegatedPropertySet(_) => false,
    }
}

/// The variables at the ends of the paths in a subtree, and in its `EXISTS`
/// expressions, that match the empty path.
///
/// Substituting a term for such a variable matches the term to itself even when it
/// is no node of the active graph, while the path evaluated alone binds the variable
/// only to nodes of the graph. A join with the outer rows therefore differs from the
/// substitution that `EXISTS` makes.
fn nullable_ends(gp: &GP, out: &mut Vec<String>) {
    fn expr(e: &Expression, out: &mut Vec<String>) {
        use Expression as E;
        match e {
            E::Exists(p) => nullable_ends(p, out),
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
                expr(a, out);
                expr(b, out);
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr(a, out),
            E::In(a, l) => {
                expr(a, out);
                l.iter().for_each(|x| expr(x, out));
            }
            E::If(a, b, c) => {
                expr(a, out);
                expr(b, out);
                expr(c, out);
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|x| expr(x, out)),
            _ => {}
        }
    }
    match gp {
        GP::Path {
            subject,
            path,
            object,
        } => {
            if nullable(path) {
                for t in [subject, object] {
                    if let TermPattern::Variable(v) = t {
                        out.push(v.as_str().to_string());
                    }
                }
            }
        }
        GP::Filter { expr: e, inner } => {
            expr(e, out);
            nullable_ends(inner, out);
        }
        GP::Extend {
            inner, expression, ..
        } => {
            expr(expression, out);
            nullable_ends(inner, out);
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if let Some(e) = expression {
                expr(e, out);
            }
            nullable_ends(left, out);
            nullable_ends(right, out);
        }
        GP::Join { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::Lateral { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => {
            nullable_ends(left, out);
            nullable_ends(right, out);
        }
        GP::Group {
            inner, aggregates, ..
        } => {
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::FunctionCall { expr: e, .. } => expr(e, out),
                    AggregateExpression::Call { args, .. } => {
                        for e in args {
                            expr(e, out);
                        }
                    }
                    _ => {}
                }
            }
            nullable_ends(inner, out);
        }
        GP::OrderBy { inner, .. }
        | GP::Graph { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. }
        | GP::Assign { inner, .. }
        | GP::Unfold { inner, .. }
        | GP::Service { inner, .. } => nullable_ends(inner, out),
        _ => {}
    }
}

/// The footprint entries of a subtree read in `scope`.
fn footprint_of(gp: &GP, scope: &Scope, fp: &mut Footprint) {
    fn term(t: &TermPattern) -> Option<Term> {
        match t {
            TermPattern::NamedNode(n) => Some(Term::NamedNode(n.clone())),
            TermPattern::Literal(l) => Some(Term::Literal(l.clone())),
            _ => None,
        }
    }
    fn any_quad(scope: &Scope, fp: &mut Footprint) {
        fp.add(Entry {
            g: scope.fgraph(),
            s: None,
            p: None,
            o: None,
        });
    }
    fn path(p: &PPE, scope: &Scope, fp: &mut Footprint) {
        match p {
            PPE::NamedNode(n) => fp.add(Entry {
                g: scope.fgraph(),
                s: None,
                p: Some(Term::NamedNode(n.clone())),
                o: None,
            }),
            PPE::Reverse(a)
            | PPE::ZeroOrMore(a)
            | PPE::OneOrMore(a)
            | PPE::ZeroOrOne(a)
            | PPE::Distinct(a)
            | PPE::Multi(a)
            | PPE::Shortest(a)
            | PPE::Range { path: a, .. } => path(a, scope, fp),
            PPE::Sequence(a, b) | PPE::Alternative(a, b) => {
                path(a, scope, fp);
                path(b, scope, fp);
            }
            PPE::NegatedPropertySet(_) => fp.add(Entry {
                g: scope.fgraph(),
                s: None,
                p: None,
                o: None,
            }),
        }
    }
    fn expr(e: &Expression, scope: &Scope, fp: &mut Footprint) {
        use Expression as E;
        match e {
            E::Exists(p) => footprint_of(p, scope, fp),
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
                expr(a, scope, fp);
                expr(b, scope, fp);
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr(a, scope, fp),
            E::In(a, l) => {
                expr(a, scope, fp);
                l.iter().for_each(|x| expr(x, scope, fp));
            }
            E::If(a, b, c) => {
                expr(a, scope, fp);
                expr(b, scope, fp);
                expr(c, scope, fp);
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|x| expr(x, scope, fp)),
            _ => {}
        }
    }
    match gp {
        GP::Bgp { patterns } => {
            for t in patterns {
                // a property function, a GeoSPARQL relation or metric property and
                // `ql:has-predicate` read triples their pattern does not name, such as the
                // geometries' `geo:asWKT` literals
                if let NamedNodePattern::NamedNode(n) = &t.predicate
                    && computed_predicate(n.as_str())
                {
                    fp.all = true;
                }
                fp.add(Entry {
                    g: scope.fgraph(),
                    s: term(&t.subject),
                    p: match &t.predicate {
                        NamedNodePattern::NamedNode(n) => Some(Term::NamedNode(n.clone())),
                        NamedNodePattern::Variable(_) => None,
                    },
                    o: term(&t.object),
                });
            }
        }
        GP::Path { path: p, .. } => {
            path(p, scope, fp);
            if nullable(p) {
                any_quad(scope, fp);
            }
        }
        GP::Graph { name, inner } => {
            let s = match name {
                NamedNodePattern::NamedNode(n) => Scope::Graph(n.clone()),
                NamedNodePattern::Variable(v) => Scope::Var(v.clone()),
            };
            let before = (fp.entries.len(), fp.all);
            footprint_of(inner, &s, fp);
            // a group that reads no triple, or can match without one, still depends on
            // which graphs exist, and so does a group whose triples a GRAPH inside it
            // reads from other graphs
            if (fp.entries.len(), fp.all) == before
                || nested_graph(inner)
                || super::ops::exists::matches_without_quads(inner)
            {
                any_quad(&s, fp);
            }
            // the special graphs of ARQ read other graphs
            if let NamedNodePattern::NamedNode(n) = name
                && n.as_str().starts_with("urn:x-arq:")
            {
                footprint_of(inner, &Scope::Var(Variable::new_unchecked("g")), fp);
                footprint_of(inner, &Scope::Default, fp);
            }
        }
        GP::Service { .. } => fp.all = true,
        GP::Filter { expr: e, inner } => {
            expr(e, scope, fp);
            footprint_of(inner, scope, fp);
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
            expr(expression, scope, fp);
            footprint_of(inner, scope, fp);
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if let Some(e) = expression {
                expr(e, scope, fp);
            }
            footprint_of(left, scope, fp);
            footprint_of(right, scope, fp);
        }
        GP::Join { left, right }
        | GP::Lateral { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => {
            footprint_of(left, scope, fp);
            footprint_of(right, scope, fp);
        }
        GP::Group {
            inner, aggregates, ..
        } => {
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::FunctionCall { expr: e, .. } => expr(e, scope, fp),
                    AggregateExpression::Call { args, .. } => {
                        for e in args {
                            expr(e, scope, fp);
                        }
                    }
                    AggregateExpression::Fold {
                        expr: e,
                        value,
                        order,
                        ..
                    } => {
                        expr(e, scope, fp);
                        if let Some(v) = value {
                            expr(v, scope, fp);
                        }
                        for o in order {
                            let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                            expr(e, scope, fp);
                        }
                    }
                    AggregateExpression::CountSolutions { .. } => {}
                }
            }
            footprint_of(inner, scope, fp);
        }
        GP::OrderBy { inner, expression } => {
            for o in expression {
                match o {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => expr(e, scope, fp),
                }
            }
            footprint_of(inner, scope, fp);
        }
        GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. } => footprint_of(inner, scope, fp),
        GP::Values { .. } => {}
    }
}

/// The variables a subtree binds in every solution, for the join keys of a `recompute`
/// node's parents.
fn certain_of(gp: &GP) -> Vec<String> {
    fn tp_vars(t: &TermPattern, out: &mut Vec<String>) {
        if let TermPattern::Variable(v) = t {
            out.push(v.as_str().to_string());
        }
    }
    let inter = |a: Vec<String>, b: Vec<String>| a.into_iter().filter(|x| b.contains(x)).collect();
    match gp {
        GP::Bgp { patterns } => {
            let mut out = Vec::new();
            for t in patterns {
                tp_vars(&t.subject, &mut out);
                if let NamedNodePattern::Variable(v) = &t.predicate {
                    out.push(v.as_str().to_string());
                }
                tp_vars(&t.object, &mut out);
            }
            out
        }
        GP::Path {
            subject, object, ..
        } => {
            let mut out = Vec::new();
            tp_vars(subject, &mut out);
            tp_vars(object, &mut out);
            out
        }
        GP::Join { left, right } | GP::Lateral { left, right } => {
            let mut a = certain_of(left);
            a.extend(certain_of(right));
            a
        }
        GP::LeftJoin { left, .. }
        | GP::Minus { left, .. }
        | GP::SemiJoin { left, .. }
        | GP::AntiJoin { left, .. } => certain_of(left),
        GP::Union { left, right } => inter(certain_of(left), certain_of(right)),
        GP::Graph { name, inner } => {
            let mut a = certain_of(inner);
            if let NamedNodePattern::Variable(v) = name {
                a.push(v.as_str().to_string());
            }
            a
        }
        GP::Filter { inner, .. }
        | GP::Extend { inner, .. }
        | GP::Assign { inner, .. }
        | GP::Unfold { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. } => certain_of(inner),
        GP::Project { inner, variables } => {
            let vs: Vec<String> = variables.iter().map(|v| v.as_str().to_string()).collect();
            inter(certain_of(inner), vs)
        }
        GP::Values {
            variables,
            bindings,
        } => variables
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                bindings
                    .iter()
                    .all(|b| b.get(*i).is_some_and(|x| x.is_some()))
            })
            .map(|(_, v)| v.as_str().to_string())
            .collect(),
        GP::Group {
            inner,
            variables,
            aggregates,
        } => {
            let c = certain_of(inner);
            let mut out: Vec<String> = variables
                .iter()
                .map(|v| v.as_str().to_string())
                .filter(|v| c.contains(v))
                .collect();
            for (v, a) in aggregates {
                let counts = matches!(
                    a,
                    AggregateExpression::CountSolutions { .. }
                        | AggregateExpression::FunctionCall {
                            name: AggregateFunction::Count,
                            ..
                        }
                );
                if counts {
                    out.push(v.as_str().to_string());
                }
            }
            out
        }
        GP::Service { .. } => Vec::new(),
    }
}

/// Every variable a subtree mentions, its expressions' included.
fn mentioned(gp: &GP, out: &mut Vec<String>) {
    fn expr(e: &Expression, out: &mut Vec<String>) {
        use Expression as E;
        match e {
            E::Variable(v) | E::Bound(v) => out.push(v.as_str().to_string()),
            E::Exists(p) => mentioned(p, out),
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
                expr(a, out);
                expr(b, out);
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr(a, out),
            E::In(a, l) => {
                expr(a, out);
                l.iter().for_each(|x| expr(x, out));
            }
            E::If(a, b, c) => {
                expr(a, out);
                expr(b, out);
                expr(c, out);
            }
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|x| expr(x, out)),
            _ => {}
        }
    }
    gp.on_in_scope_variable(|v| out.push(v.as_str().to_string()));
    match gp {
        GP::Filter { expr: e, inner } => {
            expr(e, out);
            mentioned(inner, out);
        }
        GP::Extend {
            inner, expression, ..
        } => {
            expr(expression, out);
            mentioned(inner, out);
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            if let Some(e) = expression {
                expr(e, out);
            }
            mentioned(left, out);
            mentioned(right, out);
        }
        GP::Join { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::Lateral { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => {
            mentioned(left, out);
            mentioned(right, out);
        }
        GP::Group {
            inner, aggregates, ..
        } => {
            for (_, a) in aggregates {
                match a {
                    AggregateExpression::FunctionCall { expr: e, .. } => expr(e, out),
                    AggregateExpression::Call { args, .. } => {
                        for e in args {
                            expr(e, out);
                        }
                    }
                    AggregateExpression::Fold {
                        expr: e,
                        value,
                        order,
                        ..
                    } => {
                        expr(e, out);
                        if let Some(v) = value {
                            expr(v, out);
                        }
                        for o in order {
                            let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                            expr(e, out);
                        }
                    }
                    AggregateExpression::CountSolutions { .. } => {}
                }
            }
            mentioned(inner, out);
        }
        GP::OrderBy { inner, expression } => {
            for o in expression {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                expr(e, out);
            }
            mentioned(inner, out);
        }
        GP::Assign {
            inner, expression, ..
        }
        | GP::Unfold {
            inner, expression, ..
        } => {
            expr(expression, out);
            mentioned(inner, out);
        }
        GP::Graph { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. }
        | GP::Service { inner, .. } => mentioned(inner, out),
        _ => {}
    }
}

/// Whether `gp` contains a `LIMIT` / `OFFSET` slice whose inner pattern mentions a
/// variable in `outer`.
///
/// Join semantics (`Op::Match`) evaluate the slice over all right-hand rows before
/// matching against the outer row, while SPARQL `EXISTS` substitution prunes the
/// inner pattern to the outer row's bindings before deduplication and slicing.
fn slice_uses_outer(gp: &GP, outer: &[String]) -> bool {
    fn expr(e: &Expression, outer: &[String]) -> bool {
        use Expression as E;
        match e {
            E::Exists(p) => slice_uses_outer(p, outer),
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
            | E::Divide(a, b) => expr(a, outer) || expr(b, outer),
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr(a, outer),
            E::In(a, l) => expr(a, outer) || l.iter().any(|x| expr(x, outer)),
            E::If(a, b, c) => expr(a, outer) || expr(b, outer) || expr(c, outer),
            E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().any(|x| expr(x, outer)),
            _ => false,
        }
    }
    if outer.is_empty() {
        return false;
    }
    match gp {
        GP::Slice { inner, .. } => {
            let mut vars = Vec::new();
            mentioned(inner, &mut vars);
            vars.iter().any(|v| outer.contains(v)) || slice_uses_outer(inner, outer)
        }
        GP::Filter { expr: e, inner } => expr(e, outer) || slice_uses_outer(inner, outer),
        GP::Extend {
            inner, expression, ..
        }
        | GP::Assign {
            inner, expression, ..
        }
        | GP::Unfold {
            inner, expression, ..
        } => expr(expression, outer) || slice_uses_outer(inner, outer),
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            expression.as_ref().is_some_and(|e| expr(e, outer))
                || slice_uses_outer(left, outer)
                || slice_uses_outer(right, outer)
        }
        GP::Join { left, right }
        | GP::Union { left, right }
        | GP::Minus { left, right }
        | GP::Lateral { left, right }
        | GP::SemiJoin { left, right }
        | GP::AntiJoin { left, right } => {
            slice_uses_outer(left, outer) || slice_uses_outer(right, outer)
        }
        GP::Group {
            inner, aggregates, ..
        } => {
            aggregates.iter().any(|(_, a)| match a {
                AggregateExpression::FunctionCall { expr: e, .. } => expr(e, outer),
                AggregateExpression::Call { args, .. } => args.iter().any(|e| expr(e, outer)),
                AggregateExpression::Fold {
                    expr: e,
                    value,
                    order,
                    ..
                } => {
                    expr(e, outer)
                        || value.as_ref().is_some_and(|v| expr(v, outer))
                        || order.iter().any(|o| {
                            let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                            expr(e, outer)
                        })
                }
                AggregateExpression::CountSolutions { .. } => false,
            }) || slice_uses_outer(inner, outer)
        }
        GP::OrderBy { inner, expression } => {
            expression.iter().any(|o| {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                expr(e, outer)
            }) || slice_uses_outer(inner, outer)
        }
        GP::Graph { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Service { inner, .. } => slice_uses_outer(inner, outer),
        GP::Bgp { .. } | GP::Path { .. } | GP::Values { .. } => false,
    }
}

pub(crate) fn has_exists(e: &Expression) -> bool {
    use Expression as E;
    match e {
        E::Exists(_) => true,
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
        | E::Divide(a, b) => has_exists(a) || has_exists(b),
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => has_exists(a),
        E::In(a, l) => has_exists(a) || l.iter().any(has_exists),
        E::If(a, b, c) => has_exists(a) || has_exists(b) || has_exists(c),
        E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().any(has_exists),
        _ => false,
    }
}

fn conjuncts<'a>(e: &'a Expression, out: &mut Vec<&'a Expression>) {
    match e {
        Expression::And(a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        e => out.push(e),
    }
}

/// Whether a subtree may hold a `GRAPH` of its own, which sets the active graph of its
/// group again: the outer `GRAPH ?g` still ranges over every named graph, and a
/// constant outer graph still has to exist. Expressions with `EXISTS` and patterns
/// not listed count as holding one.
fn nested_graph(gp: &GP) -> bool {
    match gp {
        GP::Bgp { .. } | GP::Path { .. } | GP::Values { .. } => false,
        GP::Graph { .. } => true,
        GP::Join { left, right } | GP::Union { left, right } | GP::Minus { left, right } => {
            nested_graph(left) || nested_graph(right)
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            nested_graph(left) || nested_graph(right) || expression.as_ref().is_some_and(has_exists)
        }
        GP::Filter { expr, inner } => has_exists(expr) || nested_graph(inner),
        GP::Extend {
            inner, expression, ..
        } => has_exists(expression) || nested_graph(inner),
        GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Project { inner, .. }
        | GP::Slice { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Group { inner, .. } => nested_graph(inner),
        _ => true,
    }
}

/// Whether a subtree under `GRAPH ?g` binds `?g` in every row by its own patterns, so
/// that the incremental operators evaluate it graph by graph.
fn graph_var_ok(gp: &GP) -> bool {
    match gp {
        GP::Bgp { patterns } => !patterns.is_empty(),
        GP::Path { .. } => true,
        GP::Join { left, right } | GP::Union { left, right } => {
            graph_var_ok(left) && graph_var_ok(right)
        }
        GP::LeftJoin {
            left,
            right,
            expression,
        } => {
            graph_var_ok(left)
                && graph_var_ok(right)
                && expression.as_ref().is_none_or(|e| !has_exists(e))
        }
        GP::Filter { expr, inner } => !has_exists(expr) && graph_var_ok(inner),
        GP::Extend {
            inner, expression, ..
        } => !has_exists(expression) && graph_var_ok(inner),
        _ => false,
    }
}

/// The pattern, the keys and the projection of a query level with `ORDER BY`, below its
/// `LIMIT` and `OFFSET`.
#[allow(clippy::type_complexity)]
fn ordered_parts(gp: &GP) -> Option<(&GP, &[OrderExpression], Option<&Vec<Variable>>)> {
    let rest = match gp {
        GP::Distinct { inner } | GP::Reduced { inner } => inner,
        other => other,
    };
    let (projected, rest) = match rest {
        GP::Project { inner, variables } => (Some(variables), &**inner),
        other => (None, other),
    };
    match rest {
        GP::OrderBy { inner, expression } if !expression.is_empty() => {
            Some((inner, expression, projected))
        }
        _ => None,
    }
}

/// Whether the rows of a SELECT with `pattern` have an order.
fn is_ordered(pattern: &GP) -> bool {
    ordered_parts(match pattern {
        GP::Slice { inner, .. } => inner,
        other => other,
    })
    .is_some()
}

struct C {
    vars: Vec<String>,
    index: FxHashMap<String, u32>,
    hidden: usize,
    native_patterns: Vec<usize>,
}

impl C {
    fn var(&mut self, name: &str) -> u32 {
        if let Some(&i) = self.index.get(name) {
            return i;
        }
        let i = self.vars.len() as u32;
        self.vars.push(name.to_string());
        self.index.insert(name.to_string(), i);
        i
    }

    fn vars_of(&mut self, names: &[String]) -> Vec<u32> {
        names.iter().map(|n| self.var(n)).collect()
    }

    fn fresh(&mut self) -> Variable {
        self.hidden += 1;
        Variable::new_unchecked(format!("{HIDDEN}{}", self.hidden))
    }

    fn recompute(
        &mut self,
        gp: &GP,
        scope: &Scope,
        reason: &str,
        dataset: Option<&QueryDataset>,
    ) -> Node {
        let pattern = scope.wrap(gp.clone());
        let names = scope_vars(&pattern);
        let certain_names = certain_of(&pattern);
        let schema = self.vars_of(&names);
        let certain = schema
            .iter()
            .zip(&names)
            .filter(|(_, n)| certain_names.contains(n))
            .map(|(v, _)| *v)
            .collect();
        let mut fp = Footprint::default();
        footprint_of(&pattern, &Scope::Default, &mut fp);
        if dataset.is_some() {
            fp.all = true;
        }
        let mut r = Recompute::new(pattern, fp, reason.to_string());
        r.dataset = dataset.cloned();
        Node {
            op: Op::Recompute(Box::new(r)),
            schema,
            certain,
        }
    }

    /// The paths of a simple property path as alternatives of pattern sequences, or
    /// `None` for `*`, `+`, `?` and negated property sets (recomputed until Phase 3).
    fn expand_path(
        &mut self,
        s: &TermPattern,
        p: &PPE,
        o: &TermPattern,
    ) -> Option<Vec<Vec<TriplePattern>>> {
        match p {
            PPE::NamedNode(n) => Some(vec![vec![TriplePattern {
                subject: s.clone(),
                predicate: NamedNodePattern::NamedNode(n.clone()),
                object: o.clone(),
            }]]),
            PPE::Reverse(a) => self.expand_path(o, a, s),
            PPE::Sequence(a, b) => {
                let h = TermPattern::Variable(self.fresh());
                let x = self.expand_path(s, a, &h)?;
                let y = self.expand_path(&h, b, o)?;
                if x.len() * y.len() > MAX_PATH_ALTERNATIVES {
                    return None;
                }
                let mut out = Vec::new();
                for a in &x {
                    for b in &y {
                        let mut v = a.clone();
                        v.extend(b.iter().cloned());
                        out.push(v);
                    }
                }
                Some(out)
            }
            PPE::Alternative(a, b) => {
                let mut x = self.expand_path(s, a, o)?;
                x.extend(self.expand_path(s, b, o)?);
                (x.len() <= MAX_PATH_ALTERNATIVES).then_some(x)
            }
            _ => None,
        }
    }

    /// A path `s step+ o` or `s step* o` whose step is a simple path, as a fixed-point
    /// operator (spec F13 §4.3), or `None` when the path has another form. Its ends are
    /// variables, IRIs or literals, and a variable end is not the graph's variable.
    fn fixpoint(
        &mut self,
        s: &TermPattern,
        path: &PPE,
        o: &TermPattern,
        scope: &Scope,
    ) -> Option<Node> {
        use super::ops::path::{Closure, End, PathOp, Scope as PScope, Step};
        let (s, o, inner, zero) = match path {
            PPE::OneOrMore(a) => (s, o, &**a, false),
            PPE::ZeroOrMore(a) => (s, o, &**a, true),
            PPE::Reverse(a) => return self.fixpoint(o, a, s, scope),
            _ => return None,
        };
        let gvar = match scope {
            Scope::Var(v) => Some(v.as_str().to_string()),
            _ => None,
        };
        let end = |t: &TermPattern, c: &mut C| -> Option<End> {
            match t {
                TermPattern::Variable(v) if Some(v.as_str()) == gvar.as_deref() => None,
                TermPattern::Variable(v) => Some(End::Var(c.var(v.as_str()))),
                TermPattern::NamedNode(n) => Some(End::Const(Term::NamedNode(n.clone()))),
                TermPattern::Literal(l) => Some(End::Const(Term::Literal(l.clone()))),
                _ => None,
            }
        };
        let subj = end(s, self)?;
        let obj = end(o, self)?;
        self.hidden += 1;
        // `#` cannot occur in a SPARQL variable name, so these names never capture the
        // query's variables; they appear only in the step's patterns, which are never
        // written back as SPARQL
        let xs = format!("#fp{}x", self.hidden);
        let ys = format!("#fp{}y", self.hidden);
        let (xv, yv) = (
            TermPattern::Variable(Variable::new_unchecked(xs.clone())),
            TermPattern::Variable(Variable::new_unchecked(ys.clone())),
        );
        let alts = self.expand_path(&xv, inner, &yv)?;
        if alts.is_empty() {
            return None;
        }
        let (xi, yi) = (self.var(&xs), self.var(&ys));
        let gi = gvar.as_deref().map(|g| self.var(g));
        let mut steps = Vec::new();
        for alt in alts {
            let node = self.bgp(alt.into_iter().map(|t| (t, scope.clone())).collect());
            let Op::Bgp(bgp) = node.op else {
                return None;
            };
            let pos = |v: u32| node.schema.iter().position(|&x| x == v);
            let (x, y) = (pos(xi)?, pos(yi)?);
            let g = match gi {
                Some(g) => Some(pos(g)?),
                None => None,
            };
            steps.push(Step {
                bgp: *bgp,
                schema: node.schema,
                x,
                y,
                g,
            });
        }
        let (start, forward) = match (&subj, &obj) {
            (End::Const(t), _) => (Some(t.clone()), true),
            (_, End::Const(t)) => (Some(t.clone()), false),
            _ => (None, true),
        };
        let pscope = match scope {
            Scope::Default => PScope::Default,
            Scope::Graph(n) => PScope::Graph(Term::NamedNode(n.clone())),
            Scope::Var(_) => PScope::Var(gi.expect("a graph variable")),
        };
        let mut schema = Vec::new();
        for e in [&subj, &obj] {
            if let End::Var(v) = e
                && !schema.contains(v)
            {
                schema.push(*v);
            }
        }
        if let Some(g) = gi {
            schema.push(g);
        }
        let text = format!("{s} {} {o}", sparkles_core::sparql::exec::path_text(path));
        let closure = Closure::new(steps, forward, start, pscope);
        Some(Node {
            op: Op::Path(Box::new(PathOp::new(closure, subj, obj, zero, text))),
            certain: schema.clone(),
            schema,
        })
    }

    /// The triple patterns of a subtree made only of joins of patterns (under `GRAPH`
    /// too, and with paths of one alternative), with their scopes.
    fn factors(&mut self, gp: &GP, scope: &Scope, out: &mut Vec<(TriplePattern, Scope)>) -> bool {
        match gp {
            GP::Bgp { patterns } => {
                for t in patterns {
                    let triple_term = matches!(t.subject, TermPattern::Triple(_))
                        || matches!(t.object, TermPattern::Triple(_));
                    let pf = match &t.predicate {
                        NamedNodePattern::NamedNode(p) => computed_predicate(p.as_str()),
                        NamedNodePattern::Variable(_) => false,
                    };
                    if triple_term || pf {
                        return false;
                    }
                    out.push((t.clone(), scope.clone()));
                }
                true
            }
            GP::Join { left, right } => {
                self.factors(left, scope, out) && self.factors(right, scope, out)
            }
            // a GRAPH inside GRAPH: the outer graph still constrains the rows
            GP::Graph { .. } if !matches!(scope, Scope::Default) => false,
            GP::Graph {
                name: NamedNodePattern::NamedNode(n),
                inner,
            } if !n.as_str().starts_with("urn:x-arq:") => {
                self.factors(inner, &Scope::Graph(n.clone()), out)
            }
            GP::Graph {
                name: NamedNodePattern::Variable(v),
                inner,
            } => {
                let before = out.len();
                let ok = self.factors(inner, &Scope::Var(v.clone()), out);
                // an empty group binds nothing per graph
                ok && out.len() > before
            }
            GP::Path {
                subject,
                path,
                object,
            } => match self.expand_path(subject, path, object) {
                Some(alts) if alts.len() == 1 => {
                    for t in alts.into_iter().next().expect("one alternative") {
                        out.push((t, scope.clone()));
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn bgp(&mut self, factors: Vec<(TriplePattern, Scope)>) -> Node {
        struct Slots {
            names: Vec<String>,
            visible: Vec<bool>,
        }
        impl Slots {
            fn get(&mut self, name: String, vis: bool) -> usize {
                match self.names.iter().position(|s| *s == name) {
                    Some(i) => i,
                    None => {
                        self.names.push(name);
                        self.visible.push(vis);
                        self.names.len() - 1
                    }
                }
            }
            fn pos(&mut self, tp: &TermPattern) -> Slot {
                match tp {
                    TermPattern::Variable(v) => {
                        let hidden = v.as_str().starts_with(HIDDEN);
                        Slot::Var(self.get(v.as_str().to_string(), !hidden))
                    }
                    TermPattern::BlankNode(b) => {
                        Slot::Var(self.get(format!("_:{}", b.as_str()), false))
                    }
                    TermPattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
                    TermPattern::Literal(l) => Slot::Const(Term::Literal(l.clone())),
                    TermPattern::Triple(_) => unreachable!("factors refuse triple terms"),
                }
            }
        }
        let mut sl = Slots {
            names: Vec::new(),
            visible: Vec::new(),
        };
        let mut pats = Vec::new();
        for (t, scope) in &factors {
            let s = sl.pos(&t.subject);
            let p = match &t.predicate {
                NamedNodePattern::NamedNode(n) => Slot::Const(Term::NamedNode(n.clone())),
                NamedNodePattern::Variable(v) => Slot::Var(sl.get(v.as_str().to_string(), true)),
            };
            let o = sl.pos(&t.object);
            let g = match scope {
                Scope::Default => GSlot::Default,
                Scope::Graph(n) => GSlot::Const(Term::NamedNode(n.clone())),
                Scope::Var(v) => GSlot::Var(sl.get(v.as_str().to_string(), true)),
            };
            pats.push(Pat { s, p, o, g });
        }
        let (slots, visible) = (sl.names, sl.visible);
        let out_slots: Vec<usize> = (0..slots.len()).filter(|&i| visible[i]).collect();
        let names: Vec<String> = out_slots.iter().map(|&i| slots[i].clone()).collect();
        let schema = self.vars_of(&names);
        // the patterns as algebra, grouped by scope
        let mut groups: Vec<(String, Scope, Vec<TriplePattern>)> = Vec::new();
        for (t, scope) in factors {
            let key = format!("{scope:?}");
            match groups.iter_mut().find(|g| g.0 == key) {
                Some(g) => g.2.push(t),
                None => groups.push((key, scope, vec![t])),
            }
        }
        let mut source: Option<GP> = None;
        for (_, scope, patterns) in groups {
            let gp = scope.wrap(GP::Bgp { patterns });
            source = Some(match source {
                None => gp,
                Some(l) => GP::Join {
                    left: Box::new(l),
                    right: Box::new(gp),
                },
            });
        }
        let display = slots
            .iter()
            .map(|s| {
                if s.starts_with("_:") {
                    s.clone()
                } else {
                    format!("?{s}")
                }
            })
            .collect();
        Node {
            op: Op::Bgp(Box::new(Bgp {
                pats,
                slots: slots.len(),
                out: out_slots,
                names: display,
                source: source.unwrap_or(GP::Bgp { patterns: vec![] }),
            })),
            certain: schema.clone(),
            schema,
        }
    }

    /// The node of one empty solution, the identity of joins.
    fn unit() -> Node {
        Node {
            op: Op::Values(Box::new(Values { rows: vec![vec![]] })),
            schema: vec![],
            certain: vec![],
        }
    }

    fn is_unit(n: &Node) -> bool {
        matches!(&n.op, Op::Values(v) if v.rows.len() == 1 && n.schema.is_empty())
    }

    fn compile(&mut self, gp: &GP, scope: &Scope) -> Node {
        let mark = self.native_patterns.len();
        let node = self.compile_pattern(gp, scope);
        if matches!(node.op, Op::Recompute(_)) {
            self.native_patterns.truncate(mark);
        }
        node
    }

    fn compile_pattern(&mut self, gp: &GP, scope: &Scope) -> Node {
        if matches!(
            gp,
            GP::Bgp { .. } | GP::Join { .. } | GP::Graph { .. } | GP::Path { .. }
        ) {
            let mut f = Vec::new();
            if self.factors(gp, scope, &mut f) {
                if f.is_empty() {
                    return match scope {
                        Scope::Var(_) | Scope::Graph(_) => {
                            self.recompute(gp, scope, "an empty group under GRAPH", None)
                        }
                        Scope::Default => C::unit(),
                    };
                }
                return self.bgp(f);
            }
        }
        match gp {
            GP::Bgp { .. } => {
                self.recompute(gp, scope, "a triple term or a property function", None)
            }
            GP::Path {
                subject,
                path,
                object,
            } => match self.expand_path(subject, path, object) {
                Some(alts) => {
                    let mut nodes: Vec<Node> = alts
                        .into_iter()
                        .map(|a| self.bgp(a.into_iter().map(|t| (t, scope.clone())).collect()))
                        .collect();
                    let first = nodes.remove(0);
                    nodes.into_iter().fold(first, |l, r| self.union(l, r))
                }
                None => match self.fixpoint(subject, path, object, scope) {
                    Some(n) => n,
                    None => self.recompute(
                        gp,
                        scope,
                        "a property path with ?, a negated property set or a nested * or +",
                        None,
                    ),
                },
            },
            GP::Join { left, right } => {
                let l = self.compile(left, scope);
                let r = self.compile(right, scope);
                if C::is_unit(&l) {
                    return r;
                }
                if C::is_unit(&r) {
                    return l;
                }
                let j = Join::new(l, r);
                let mut certain = j.left.certain.clone();
                for v in &j.right.certain {
                    if !certain.contains(v) {
                        certain.push(*v);
                    }
                }
                Node {
                    schema: j.m.out.clone(),
                    certain,
                    op: Op::Join(Box::new(j)),
                }
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                if expression.as_ref().is_some_and(has_exists) {
                    return self.recompute(gp, scope, "EXISTS in an OPTIONAL filter", None);
                }
                let l = self.compile(left, scope);
                let r = self.compile(right, scope);
                let certain = l.certain.clone();
                let m = MatchOp::new(MatchMode::LeftJoin, l, r, expression.clone());
                Node {
                    schema: m.m.out.clone(),
                    certain,
                    op: Op::Match(Box::new(m)),
                }
            }
            GP::Minus { left, right } => {
                if matches!(scope, Scope::Var(_)) {
                    return self.recompute(gp, scope, "MINUS under GRAPH ?g", None);
                }
                let l = self.compile(left, scope);
                let r = self.compile(right, scope);
                let (schema, certain) = (l.schema.clone(), l.certain.clone());
                Node {
                    op: Op::Match(Box::new(MatchOp::new(MatchMode::Minus, l, r, None))),
                    schema,
                    certain,
                }
            }
            GP::Filter { expr, inner } => self.filter(gp, expr, inner, scope),
            GP::Union { left, right } => {
                let l = self.compile(left, scope);
                let r = self.compile(right, scope);
                self.union(l, r)
            }
            GP::Graph { name, inner } => match name {
                _ if !matches!(scope, Scope::Default) => {
                    self.recompute(gp, scope, "GRAPH inside GRAPH", None)
                }
                NamedNodePattern::NamedNode(n) if !n.as_str().starts_with("urn:x-arq:") => {
                    self.compile(inner, &Scope::Graph(n.clone()))
                }
                NamedNodePattern::Variable(v) if graph_var_ok(inner) => {
                    self.compile(inner, &Scope::Var(v.clone()))
                }
                NamedNodePattern::Variable(_) => self.recompute(
                    gp,
                    scope,
                    "a group under GRAPH ?g that its patterns do not bind graph by graph",
                    None,
                ),
                NamedNodePattern::NamedNode(_) => {
                    self.recompute(gp, scope, "an ARQ special graph", None)
                }
            },
            GP::Extend {
                inner,
                variable,
                expression,
            } => {
                if has_exists(expression) {
                    return self.recompute(gp, scope, "EXISTS in BIND", None);
                }
                let i = self.compile(inner, scope);
                self.extend(i, variable, expression.clone())
            }
            GP::Values {
                variables,
                bindings,
            } => {
                if matches!(scope, Scope::Var(_)) {
                    return self.recompute(gp, scope, "VALUES under GRAPH ?g", None);
                }
                if bindings.iter().flatten().any(|term| {
                    matches!(term, Some(GroundTerm::Literal(l))
                        if sparkles_core::sparql::cdt::is_cdt(l.datatype().as_str()))
                }) {
                    self.native_patterns.push(std::ptr::from_ref(gp) as usize);
                }
                let names: Vec<String> = variables.iter().map(|v| v.as_str().to_string()).collect();
                let schema = self.vars_of(&names);
                let certain = self.vars_of(&certain_of(gp));
                let rows = bindings
                    .iter()
                    .map(|b| {
                        b.iter()
                            .map(|t| {
                                t.as_ref().map(|t| match t {
                                    GroundTerm::NamedNode(n) => Term::NamedNode(n.clone()),
                                    GroundTerm::Literal(l) => Term::Literal(l.clone()),
                                    GroundTerm::Triple(t) => {
                                        Term::Triple(Box::new((**t).clone().into()))
                                    }
                                })
                            })
                            .collect()
                    })
                    .collect();
                Node {
                    op: Op::Values(Box::new(Values { rows })),
                    schema,
                    certain,
                }
            }
            GP::OrderBy { inner, .. } => self.compile(inner, scope),
            GP::Project { inner, variables } => {
                if matches!(scope, Scope::Var(_)) {
                    return self.recompute(gp, scope, "a subquery under GRAPH ?g", None);
                }
                let i = self.compile(inner, scope);
                self.project(i, variables)
            }
            GP::Distinct { inner } | GP::Reduced { inner } => {
                if matches!(scope, Scope::Var(_)) {
                    return self.recompute(gp, scope, "DISTINCT under GRAPH ?g", None);
                }
                if matches!(gp, GP::Reduced { .. }) {
                    self.native_patterns.push(std::ptr::from_ref(gp) as usize);
                }
                let i = self.compile(inner, scope);
                Self::distinct(i)
            }
            GP::Slice {
                inner,
                start,
                length: Some(limit),
            } => self.window(gp, inner, *start, *limit, scope),
            GP::Slice {
                inner,
                start,
                length: None,
            } => self.window(gp, inner, *start, usize::MAX, scope),
            GP::Group {
                inner,
                variables,
                aggregates,
            } => self.group(gp, inner, variables, aggregates, scope),
            GP::Lateral { .. } => self.recompute(gp, scope, "LATERAL", None),
            GP::SemiJoin { .. } | GP::AntiJoin { .. } => {
                self.recompute(gp, scope, "a semi-join", None)
            }
            GP::Assign { .. } | GP::Unfold { .. } => {
                self.recompute(gp, scope, "an ARQ extension", None)
            }
            GP::Service { .. } => self.recompute(gp, scope, "SERVICE", None),
        }
    }

    fn extend(&mut self, inner: Node, variable: &Variable, expr: Expression) -> Node {
        let var = self.var(variable.as_str());
        let mut schema = inner.schema.clone();
        schema.push(var);
        let certain = inner.certain.clone();
        Node {
            op: Op::Extend(Box::new(Extend { inner, var, expr })),
            schema,
            certain,
        }
    }

    fn project(&mut self, inner: Node, variables: &[Variable]) -> Node {
        let schema: Vec<_> = variables.iter().map(|v| self.var(v.as_str())).collect();
        let cols = schema
            .iter()
            .map(|v| inner.schema.iter().position(|x| x == v))
            .collect();
        let certain = schema
            .iter()
            .filter(|v| inner.certain.contains(v))
            .copied()
            .collect();
        Node {
            op: Op::Project(Box::new(Project { inner, cols })),
            schema,
            certain,
        }
    }

    fn distinct(inner: Node) -> Node {
        let (schema, certain) = (inner.schema.clone(), inner.certain.clone());
        Node {
            op: Op::Distinct(Box::new(Distinct {
                inner,
                weights: super::ops::RowSlab::new(schema.len(), None),
            })),
            schema,
            certain,
        }
    }

    /// `ORDER BY`, `LIMIT` and `OFFSET` as an ordered window (spec F13 §4.4), where a
    /// `limit` of `usize::MAX` stands for none. The order's expressions become hidden
    /// variables bound below the projection, so the window compares columns, and a
    /// projection above it drops them again. Without `ORDER BY` the window orders the
    /// rows by their terms.
    fn window(&mut self, gp: &GP, inner: &GP, offset: usize, limit: usize, scope: &Scope) -> Node {
        if matches!(scope, Scope::Var(_)) {
            return self.recompute(gp, scope, "an ordered window under GRAPH ?g", None);
        }
        let Some((base, expression, projected)) = ordered_parts(inner) else {
            let i = self.compile(inner, scope);
            if matches!(i.op, Op::Recompute(_)) {
                // the engine can stop at the limit, and evaluates the input either way
                return self.recompute(gp, scope, "LIMIT without ORDER BY", None);
            }
            // an evaluation by the engine reports the same rows
            self.native_patterns.push(std::ptr::from_ref(gp) as usize);
            let (schema, certain) = (i.schema.clone(), i.certain.clone());
            let named = self.vars_of(&scope_vars(inner));
            let mut columns: Vec<usize> = named
                .iter()
                .filter_map(|v| schema.iter().position(|x| x == v))
                .collect();
            for c in 0..schema.len() {
                if !columns.contains(&c) {
                    columns.push(c);
                }
            }
            return Node {
                op: Op::Window(Box::new(Window::by_terms(i, &columns, limit, offset))),
                schema,
                certain,
            };
        };
        let distinct = matches!(inner, GP::Distinct { .. } | GP::Reduced { .. });
        let projected = projected.cloned().unwrap_or_else(|| {
            scope_vars(base)
                .into_iter()
                .map(Variable::new_unchecked)
                .collect()
        });
        let mut expressions = Vec::new();
        let mut keys: Vec<(Variable, bool)> = Vec::new();
        for o in expression {
            let (e, asc) = match o {
                OrderExpression::Asc(e) => (e, true),
                OrderExpression::Desc(e) => (e, false),
            };
            if has_exists(e) {
                return self.recompute(gp, scope, "EXISTS in an ORDER BY key", None);
            }
            let var = match e {
                Expression::Variable(v) => v.clone(),
                _ => {
                    // a name no query can write, so it never meets a query's variable
                    self.hidden += 1;
                    let v = Variable::new_unchecked(format!("#ord{}", self.hidden));
                    expressions.push((v.clone(), e.clone()));
                    v
                }
            };
            keys.push((var, asc));
        }
        // a row of DISTINCT holds the value of an expression over its own columns
        let own = |v: &Variable| {
            let own = |x: &str| projected.iter().any(|p| p.as_str() == x);
            match expressions.iter().find(|(x, _)| x == v) {
                None => own(v.as_str()),
                Some((_, e)) => {
                    let mut used = Vec::new();
                    mentioned(
                        &GP::Filter {
                            expr: e.clone(),
                            inner: Box::new(GP::Bgp { patterns: vec![] }),
                        },
                        &mut used,
                    );
                    used.iter().all(|u| own(u))
                }
            }
        };
        let sorts_apart = distinct && !keys.iter().all(|(v, _)| own(v));
        let mut cols = projected.clone();
        for (v, _) in &keys {
            if !cols.contains(v) {
                cols.push(v.clone());
            }
        }
        if matches!(inner, GP::Reduced { .. }) {
            self.native_patterns
                .push(std::ptr::from_ref(inner) as usize);
        }
        let mut i = self.compile(base, scope);
        // the same input as algebra, for the engine's bounded top-k
        let mut source = i.engine_gives_ids().then(|| scope.wrap(base.clone()));
        for (variable, expression) in expressions {
            source = source.map(|s| GP::Extend {
                inner: Box::new(s),
                variable: variable.clone(),
                expression: expression.clone(),
            });
            i = self.extend(i, &variable, expression);
        }
        i = self.project(i, &cols);
        let width = projected.len();
        let key_cols: Vec<(usize, bool)> = keys
            .iter()
            .map(|(v, asc)| {
                let x = self.var(v.as_str());
                (
                    i.schema.iter().position(|s| *s == x).expect("a key column"),
                    *asc,
                )
            })
            .collect();
        if sorts_apart {
            source = None;
            let dropped = key_cols.iter().copied().filter(|k| k.0 >= width).collect();
            let (schema, certain) = (i.schema.clone(), i.certain.clone());
            i = Node {
                op: Op::First(Box::new(First::new(i, width, dropped))),
                schema,
                certain,
            };
        } else if distinct {
            source = source.map(|s| GP::Distinct {
                inner: Box::new(GP::Project {
                    inner: Box::new(s),
                    variables: cols.clone(),
                }),
            });
            i = Self::distinct(i);
        }
        let (schema, certain) = (i.schema.clone(), i.certain.clone());
        let mut window = Window::new(i, key_cols, limit, offset);
        window.source = source;
        let node = Node {
            op: Op::Window(Box::new(window)),
            schema: schema.clone(),
            certain: certain.clone(),
        };
        if cols.len() == width {
            return node;
        }
        let names: Vec<String> = projected.iter().map(|v| v.as_str().to_string()).collect();
        let out = self.vars_of(&names);
        let pcols = out
            .iter()
            .map(|v| schema.iter().position(|x| x == v))
            .collect();
        let certain = out
            .iter()
            .filter(|v| certain.contains(v))
            .copied()
            .collect();
        Node {
            op: Op::Project(Box::new(Project {
                inner: node,
                cols: pcols,
            })),
            schema: out,
            certain,
        }
    }

    fn union(&mut self, l: Node, r: Node) -> Node {
        let mut schema = l.schema.clone();
        for v in &r.schema {
            if !schema.contains(v) {
                schema.push(*v);
            }
        }
        let lmap = schema
            .iter()
            .map(|v| l.schema.iter().position(|x| x == v))
            .collect();
        let rmap = schema
            .iter()
            .map(|v| r.schema.iter().position(|x| x == v))
            .collect();
        let certain = l
            .certain
            .iter()
            .filter(|v| r.certain.contains(v))
            .copied()
            .collect();
        Node {
            op: Op::Union(Box::new(Union {
                left: l,
                right: r,
                lmap,
                rmap,
            })),
            schema,
            certain,
        }
    }

    fn filter(&mut self, gp: &GP, expr: &Expression, inner: &GP, scope: &Scope) -> Node {
        let mut cs = Vec::new();
        conjuncts(expr, &mut cs);
        let mut plain: Vec<Expression> = Vec::new();
        let mut exists: Vec<(&GP, MatchMode)> = Vec::new();
        // conjuncts evaluated by substitution: a correlated EXISTS, and an EXISTS inside
        // an expression
        let mut correlated: Vec<Expression> = Vec::new();
        for c in cs {
            match c {
                Expression::Exists(p) => exists.push((p.as_ref(), MatchMode::Exists)),
                Expression::Not(e) if matches!(**e, Expression::Exists(_)) => {
                    let Expression::Exists(p) = &**e else {
                        unreachable!()
                    };
                    exists.push((p.as_ref(), MatchMode::NotExists));
                }
                e if has_exists(e) => {
                    if !matches!(scope, Scope::Default) {
                        return self.recompute(
                            gp,
                            scope,
                            "EXISTS inside an expression under GRAPH",
                            None,
                        );
                    }
                    correlated.push(c.clone());
                }
                _ => plain.push(c.clone()),
            }
        }
        let mut node = self.compile(inner, scope);
        if let Some(first) = plain.first().cloned() {
            let e = plain[1..]
                .iter()
                .cloned()
                .fold(first, |a, b| Expression::And(Box::new(a), Box::new(b)));
            let (schema, certain) = (node.schema.clone(), node.certain.clone());
            node = Node {
                op: Op::Filter(Box::new(Filter {
                    inner: node,
                    expr: e,
                })),
                schema,
                certain,
            };
        }
        for (p, mode) in exists {
            // join semantics equal substitution only when the pattern shares nothing but
            // variables both sides always bind, its expressions read only its own, no
            // path of it that matches the empty path ends at an outer variable, and no
            // LIMIT/OFFSET slice inside it mentions an outer variable
            let outer: Vec<String> = node
                .schema
                .iter()
                .map(|&v| self.vars[v as usize].clone())
                .collect();
            let mut own: Vec<String> = Vec::new();
            p.on_in_scope_variable(|v| own.push(v.as_str().to_string()));
            let mut all = Vec::new();
            mentioned(p, &mut all);
            let free_outer = all.iter().any(|v| !own.contains(v) && outer.contains(v));
            let mut ends = Vec::new();
            nullable_ends(p, &mut ends);
            let nullable_outer = ends.iter().any(|v| outer.contains(v));
            let slice_outer = slice_uses_outer(p, &outer);
            let mark = self.native_patterns.len();
            let right = self.compile(p, scope);
            let shared_ok = right.schema.iter().all(|v| {
                !node.schema.contains(v) || (node.certain.contains(v) && right.certain.contains(v))
            });
            if free_outer
                || !shared_ok
                || nullable_outer
                || slice_outer
                || right.has_recompute() && matches!(scope, Scope::Var(_))
            {
                self.native_patterns.truncate(mark);
                // substitution semantics: the engine evaluates the pattern per row
                if !matches!(scope, Scope::Default) {
                    return self.recompute(gp, scope, "a correlated EXISTS under GRAPH", None);
                }
                let e = Expression::Exists(Box::new(p.clone()));
                correlated.push(match mode {
                    MatchMode::Exists => e,
                    _ => Expression::Not(Box::new(e)),
                });
                continue;
            }
            let (schema, certain) = (node.schema.clone(), node.certain.clone());
            node = Node {
                op: Op::Match(Box::new(MatchOp::new(mode, node, right, None))),
                schema,
                certain,
            };
        }
        if let Some(first) = correlated.first().cloned() {
            let e = correlated[1..]
                .iter()
                .cloned()
                .fold(first, |a, b| Expression::And(Box::new(a), Box::new(b)));
            let mut patterns: Vec<&GP> = Vec::new();
            exists_patterns(&e, &mut patterns);
            let mut fp = Footprint::default();
            for p in &patterns {
                footprint_of(p, scope, &mut fp);
            }
            let outer: Vec<String> = node
                .schema
                .iter()
                .map(|&v| self.vars[v as usize].clone())
                .collect();
            let owned: Vec<GP> = patterns.into_iter().cloned().collect();
            let probes = Probes::of(&owned, &outer);
            let (schema, certain) = (node.schema.clone(), node.certain.clone());
            node = Node {
                op: Op::Exists(Box::new(ExistsOp::new(node, e, fp, probes))),
                schema,
                certain,
            };
        }
        node
    }

    fn group(
        &mut self,
        gp: &GP,
        inner: &GP,
        variables: &[Variable],
        aggregates: &[(Variable, AggregateExpression)],
        scope: &Scope,
    ) -> Node {
        if matches!(scope, Scope::Var(_)) {
            return self.recompute(gp, scope, "GROUP BY under GRAPH ?g", None);
        }
        #[allow(clippy::type_complexity)]
        let mut specs: Vec<(Variable, AggKind, bool, Option<Expression>, Option<String>)> =
            Vec::new();
        for (v, a) in aggregates {
            match a {
                AggregateExpression::CountSolutions { distinct } => {
                    specs.push((v.clone(), AggKind::CountAll, *distinct, None, None))
                }
                AggregateExpression::FunctionCall {
                    name,
                    expr,
                    distinct,
                } => {
                    let mut separator = None;
                    let kind = match name {
                        AggregateFunction::Count => AggKind::Count,
                        AggregateFunction::Sum => AggKind::Sum,
                        AggregateFunction::Avg => AggKind::Avg,
                        AggregateFunction::Min => AggKind::Min,
                        AggregateFunction::Max => AggKind::Max,
                        AggregateFunction::GroupConcat { separator: s } => {
                            separator = s.clone();
                            AggKind::Concat
                        }
                        AggregateFunction::Sample => AggKind::Sample,
                        AggregateFunction::Custom(_) => {
                            return self.recompute(gp, scope, "a custom aggregate", None);
                        }
                    };
                    if has_exists(expr) {
                        return self.recompute(gp, scope, "EXISTS in an aggregate", None);
                    }
                    specs.push((v.clone(), kind, *distinct, Some(expr.clone()), separator));
                }
                AggregateExpression::Call { .. } => {
                    return self.recompute(gp, scope, "a custom aggregate", None);
                }
                AggregateExpression::Fold { .. } => {
                    return self.recompute(gp, scope, "FOLD", None);
                }
            }
        }
        let i = self.compile(inner, scope);
        let key_vars: Vec<u32> = variables.iter().map(|v| self.var(v.as_str())).collect();
        let keys: Vec<Option<usize>> = key_vars
            .iter()
            .map(|v| i.schema.iter().position(|x| x == v))
            .collect();
        let mut schema = key_vars.clone();
        let mut certain: Vec<u32> = key_vars
            .iter()
            .filter(|v| i.certain.contains(v))
            .copied()
            .collect();
        let mut aggs = Vec::new();
        for (v, kind, distinct, expr, separator) in specs {
            let var = self.var(v.as_str());
            schema.push(var);
            if matches!(kind, AggKind::CountAll | AggKind::Count) {
                certain.push(var);
            }
            let column = match &expr {
                Some(Expression::Variable(x)) => {
                    let xv = self.var(x.as_str());
                    Some(i.schema.iter().position(|s| *s == xv))
                }
                _ => None,
            };
            aggs.push(AggSpec {
                kind,
                distinct,
                expr,
                column,
                separator,
            });
        }
        let implicit = variables.is_empty();
        Node {
            op: Op::Group(Box::new(Group::new(i, keys, aggs, implicit))),
            schema,
            certain,
        }
    }
}

/// Compile a parsed query. `whole` names a reason to evaluate the whole query again on
/// every relevant commit (protections that depend on the data, or inference).
pub fn compile(q: &Query, whole: Option<&str>) -> Result<Compiled> {
    if let Some(f) = refused(q) {
        return Err(not_incremental(&f));
    }
    let (kind, pattern, dataset) = match q {
        Query::Select {
            pattern, dataset, ..
        } => (Kind::Select, pattern, dataset.as_ref()),
        Query::Ask {
            pattern, dataset, ..
        } => (Kind::Ask, pattern, dataset.as_ref()),
        Query::Construct {
            pattern, dataset, ..
        } => (Kind::Construct, pattern, dataset.as_ref()),
        Query::Describe { .. } => return Err(not_incremental("DESCRIBE")),
    };
    let mut c = C {
        vars: Vec::new(),
        index: FxHashMap::default(),
        hidden: 0,
        native_patterns: Vec::new(),
    };
    let mut footprint = Footprint::default();
    footprint_of(pattern, &Scope::Default, &mut footprint);
    let mut root = match (whole, dataset) {
        (Some(reason), _) => {
            footprint.all = true;
            let mut n = c.recompute(pattern, &Scope::Default, reason, dataset);
            if let Op::Recompute(r) = &mut n.op {
                r.footprint.all = true;
            }
            n
        }
        (None, Some(_)) => {
            footprint.all = true;
            c.recompute(pattern, &Scope::Default, "a dataset clause (FROM)", dataset)
        }
        // the order of a SELECT's own rows is part of its result without a LIMIT too,
        // except for a key that no window maintains, which leaves the rows incremental
        (None, None)
            if kind == Kind::Select
                && !matches!(pattern, GP::Slice { .. })
                && ordered_parts(pattern).is_some_and(|(_, keys, _)| {
                    !keys.iter().any(|k| match k {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => has_exists(e),
                    })
                }) =>
        {
            c.window(pattern, pattern, 0, usize::MAX, &Scope::Default)
        }
        (None, None) => c.compile(pattern, &Scope::Default),
    };
    match (kind, q) {
        (Kind::Ask, _) => {
            root = Node {
                op: Op::Project(Box::new(Project {
                    inner: root,
                    cols: vec![],
                })),
                schema: vec![],
                certain: vec![],
            };
        }
        (Kind::Construct, Query::Construct { template, .. }) => {
            let slot = |c: &mut C, root: &Node, t: &TermPattern| -> TSlot {
                match t {
                    TermPattern::Variable(v) => {
                        let x = c.var(v.as_str());
                        TSlot::Var(root.schema.iter().position(|s| *s == x))
                    }
                    TermPattern::BlankNode(b) => TSlot::Blank(b.as_str().to_string()),
                    TermPattern::NamedNode(n) => TSlot::Const(Term::NamedNode(n.clone())),
                    TermPattern::Literal(l) => TSlot::Const(Term::Literal(l.clone())),
                    TermPattern::Triple(_) => TSlot::Var(None),
                }
            };
            let mut triples = Vec::new();
            for t in template {
                let s = slot(&mut c, &root, &t.subject);
                let p = match &t.predicate {
                    NamedNodePattern::NamedNode(n) => TSlot::Const(Term::NamedNode(n.clone())),
                    NamedNodePattern::Variable(v) => {
                        let x = c.var(v.as_str());
                        TSlot::Var(root.schema.iter().position(|s| *s == x))
                    }
                };
                let o = slot(&mut c, &root, &t.object);
                triples.push([s, p, o]);
            }
            let schema = vec![c.var("subject"), c.var("predicate"), c.var("object")];
            let t = Node {
                op: Op::Template(Box::new(Template {
                    inner: root,
                    triples,
                    graph_name: None,
                    seed: String::new(),
                    counts: ZSet::new(),
                })),
                schema: schema.clone(),
                certain: schema.clone(),
            };
            root = Node {
                op: Op::Distinct(Box::new(Distinct {
                    inner: t,
                    weights: super::ops::RowSlab::new(schema.len(), None),
                })),
                schema: schema.clone(),
                certain: schema,
            };
        }
        _ => {}
    }
    let base = match q {
        Query::Select { base_iri, .. }
        | Query::Ask { base_iri, .. }
        | Query::Construct { base_iri, .. }
        | Query::Describe { base_iri, .. } => base_iri.clone(),
    };
    // the window of a SELECT's own ORDER BY and LIMIT orders its result and reports
    // positions (a window in a subquery does not)
    if kind == Kind::Select && is_ordered(pattern) {
        if let Op::Recompute(r) = &mut root.op {
            r.ordered = true;
        } else if let Some(w) = root.result_window_mut() {
            w.positions = true;
        }
    }
    Ok(Compiled {
        kind,
        vars: c.vars,
        root,
        footprint,
        base,
        pattern: pattern.clone(),
        dataset: dataset.cloned(),
        rebuild_patterns: ViewPatterns {
            native: c.native_patterns.into_iter().collect(),
        },
    })
}

/// Compile the set-valued CONSTRUCT of a graph view. Skolem identities
/// depend on the solution, never the copy number of a repeated binding. `whole` is as for
/// [`compile`].
pub fn compile_graph(q: &Query, name: &str, whole: Option<&str>) -> Result<Compiled> {
    if !crate::views::valid_name(name) {
        return Err(crate::error("invalid-view", "invalid graph view name"));
    }
    let mut q = q.clone();
    let Query::Construct { pattern, .. } = &mut q else {
        return Err(crate::error(
            "invalid-view",
            "graph views require CONSTRUCT",
        ));
    };
    *pattern = GP::Distinct {
        inner: Box::new(pattern.clone()),
    };
    let mut plan = compile(&q, whole)?;
    let Op::Distinct(output) = &mut plan.root.op else {
        unreachable!()
    };
    let Op::Template(template) = &mut output.inner.op else {
        unreachable!()
    };
    template.graph_name = Some(name.into());
    // Anonymous template labels are parser-generated. Number labels in
    // template order so reparsing the same definition keeps its identities.
    let mut labels = FxHashMap::default();
    for slot in template.triples.iter_mut().flatten() {
        if let TSlot::Blank(label) = slot {
            let next = labels.len();
            *label = labels.entry(label.clone()).or_insert(next).to_string();
        }
    }
    Ok(plan)
}

#[test]
fn compile_refuses_entity_search_for_views_and_live_queries() {
    for q in [
        r#"SELECT ?s WHERE { ?s <http://jena.apache.org/text#entity> "fox" }"#,
        r#"ASK { FILTER EXISTS { GRAPH ?g { (?s ?score) <http://jena.apache.org/text#entity> ("name:fox" 1) } } }"#,
    ] {
        let query = sparkles_core::sparql::parse_query(q, None, &[]).unwrap();
        assert_eq!(refused(&query).as_deref(), Some("text:entity"));
        assert!(
            matches!(compile(&query, None), Err(Error::Component(e)) if e.code == "not-incremental")
        );
    }
}
