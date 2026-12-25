//! What a query source of embeddings reads, found statically from its SELECT query, so
//! that a commit can be matched against it without running the query.
//!
//! The analysis gives two things. The footprint is the set of predicates and graphs any
//! of the query's patterns can match. A commit that changes no quad inside it leaves the
//! query's solutions as they were. The locality says, when it can be proven, that the
//! solutions binding `?s` to a node depend only on quads that hold that node as their
//! subject or object, in positions the analysis records per predicate. A commit then
//! changes the texts of the nodes its quads name in those positions, and of no others.
//!
//! The analysis fails closed. A pattern, function or clause it does not model makes the
//! footprint unknown (`None` from [`QueryScope::of`]), which keeps the full pass on
//! every commit, or leaves the locality out, which keeps the full pass on every commit
//! that touches the footprint. The footprint is unknown when a solution can depend on
//! more than the quads the patterns match: a volatile function, a GeoSPARQL property
//! the planner may rewrite into a spatial relation, a `GRAPH` pattern whose solutions
//! depend on which graphs exist, or a `?s` or `?g` that can hold a term the store does
//! not hold yet. The locality is left out for `MINUS`, whose shared variables bounding
//! `?s` would remove, and for a `GRAPH` pattern inside `EXISTS` or a subquery.

use spargebra::algebra::{
    AggregateExpression, AggregateFunction, Expression, Function, GraphPattern, OrderExpression,
    PropertyPathExpression,
};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use spargebra::{Query, SparqlParser};
use std::collections::BTreeSet;

/// The variable of a source's subject.
const S: &str = "s";
/// The variable of a source's graph.
const G: &str = "g";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// Namespaces whose predicates may be read by the engine as functions over other data,
/// beyond the property functions the catalog lists.
const OPAQUE_PREDICATES: &[&str] = &[
    "urn:x-sparkles:",
    "http://jena.apache.org/",
    "http://qlever.cs.uni-freiburg.de/",
    "https://qlever.cs.uni-freiburg.de/",
];
/// Graph names that stand for more than one stored graph, or for the default graph.
const SPECIAL_GRAPHS: &str = "urn:x-arq:";
/// Jena's ARQ function namespace.
const AFN: &str = "http://jena.apache.org/ARQ/function#";
/// The XPath function namespace.
const XFN: &str = "http://www.w3.org/2005/xpath-functions#";
/// The service enhancer's `cacheRm`, which empties the service cache.
const CACHE_RM: &str = "http://jena.apache.org/service-enhancer#cacheRm";
/// Extension functions under [`AFN`] whose value can differ between two calls on the
/// same input, as `sparql::exprcache::impurity` lists them with the system's timezone.
const VOLATILE_AFN: &[&str] = &[
    "uuid",
    "struuid",
    "wait",
    "print",
    "execTime",
    "eval",
    "system-timezone",
    "nowtz",
];

/// The static read footprint and the locality of a query source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueryScope {
    /// The predicates the query's patterns can match (`None`: any predicate).
    pub preds: Option<BTreeSet<String>>,
    /// The graphs the query's patterns can match (`None`: any graph, the default graph
    /// among them).
    pub graphs: Option<BTreeSet<String>>,
    /// The locality of the solutions, when it is proven.
    pub local: Option<Locality>,
}

/// Which quads decide the solutions of one subject.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Locality {
    /// Predicates whose quads decide the solutions of their subject.
    pub subject_of: BTreeSet<String>,
    /// Predicates whose quads decide the solutions of their object.
    pub object_of: BTreeSet<String>,
    /// Every quad decides the solutions of its subject (a pattern `?s ?p ?o`).
    pub any_subject: bool,
    /// Every quad decides the solutions of its object (a pattern `?o ?p ?s`).
    pub any_object: bool,
    /// The query selects `?g`, and `?g` is the graph of every quad it reads: a quad then
    /// decides the solutions of its node in its own graph only. Without `?g` selected,
    /// every solution is in the default graph.
    pub graph_scoped: bool,
}

/// How a pattern's solutions depend on the stored quads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// It reads no quad: its solutions are constants.
    Free,
    /// Every solution binds `?s`, and the solutions binding `?s` to a node depend only
    /// on quads holding that node in a recorded position.
    Local,
    /// Anything else.
    Wide,
}

/// The active graph of a pattern.
#[derive(Clone, Copy)]
enum Active<'a> {
    Default,
    Named(&'a str),
    Var(&'a str),
}

struct Walk {
    preds: Option<BTreeSet<String>>,
    graphs: Option<BTreeSet<String>>,
    local: Locality,
    /// a pattern or function outside the model: no footprint at all
    opaque: bool,
    /// every quad read is read inside `GRAPH ?g`
    in_graph_g: bool,
    /// `?g` is bound by something other than `GRAPH ?g`
    g_assigned: bool,
    /// `GRAPH ?var` patterns around the current one
    graph_var: usize,
    /// `EXISTS` patterns and subqueries around the current one
    nested: usize,
    functions: Vec<String>,
    aggregates: Vec<String>,
    property_functions: Vec<String>,
}

impl QueryScope {
    /// The scope of the SELECT query `q` (`None`: no footprint can be proven).
    pub fn of(q: &str) -> Option<QueryScope> {
        let parsed = SparqlParser::new().parse_query(q).ok()?;
        let Query::Select { pattern, .. } = parsed else {
            return None;
        };
        let mut w = Walk {
            preds: Some(BTreeSet::new()),
            graphs: Some(BTreeSet::new()),
            local: Locality::default(),
            opaque: false,
            in_graph_g: true,
            g_assigned: false,
            graph_var: 0,
            nested: 0,
            functions: crate::sparql::catalog::extension_functions(),
            aggregates: crate::sparql::catalog::extension_aggregates(),
            property_functions: crate::sparql::catalog::property_functions(),
        };
        let (shape, projected) = w.top(&pattern);
        // a solution's `?s` or `?g` that need not come from a stored quad may name a term
        // that a commit outside the footprint interns
        let unsafe_vars = binds(&pattern).unsafe_vars;
        if w.opaque || unsafe_vars.contains(S) || unsafe_vars.contains(G) {
            return None;
        }
        let selects_g = projected.iter().any(|v| v == G);
        let local = (shape == Shape::Local
            && projected.iter().any(|v| v == S)
            && (!selects_g || (w.in_graph_g && !w.g_assigned)))
            .then_some(Locality {
                graph_scoped: selects_g,
                ..w.local
            });
        Some(QueryScope {
            preds: w.preds,
            graphs: w.graphs,
            local,
        })
    }
}

impl Walk {
    /// The shape of the top of a SELECT, with its projected variables. The solution
    /// modifiers that keep each subject's rows apart are looked through. A slice is not.
    fn top(&mut self, p: &GraphPattern) -> (Shape, Vec<String>) {
        match p {
            GraphPattern::Project { inner, variables } => (
                self.pattern(inner, Active::Default),
                variables.iter().map(|v| v.as_str().to_string()).collect(),
            ),
            GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } => self.top(inner),
            GraphPattern::OrderBy { inner, expression } => {
                let (shape, vars) = self.top(inner);
                let e = self.orders(expression, Active::Default);
                (and(shape, e), vars)
            }
            other => {
                // a slice, or anything else: the footprint still counts
                self.pattern(other, Active::Default);
                (Shape::Wide, Vec::new())
            }
        }
    }

    fn read_graph(&mut self, active: Active<'_>) {
        match active {
            Active::Named(n) if !n.starts_with(SPECIAL_GRAPHS) => {
                if let Some(g) = &mut self.graphs {
                    g.insert(n.to_string());
                }
            }
            _ => self.graphs = None,
        }
        if !matches!(active, Active::Var(G)) {
            self.in_graph_g = false;
        }
    }

    fn read_pred(&mut self, p: &str) {
        // the planner may rewrite a GeoSPARQL property into a spatial relation between
        // geometries, which reads quads of other predicates
        let geo = crate::geo::vocab::Relation::from_property(p).is_some()
            || crate::geo::vocab::MetricProperty::from_property(p).is_some()
            || p == crate::sparql::georewrite::SPATIAL_EQUALS;
        if geo
            || self.property_functions.iter().any(|f| f == p)
            || OPAQUE_PREDICATES.iter().any(|ns| p.starts_with(ns))
        {
            self.opaque = true;
        }
        if let Some(ps) = &mut self.preds {
            ps.insert(p.to_string());
        }
    }

    fn triple(&mut self, t: &TriplePattern, active: Active<'_>) -> Shape {
        if matches!(t.subject, TermPattern::Triple(_)) || matches!(t.object, TermPattern::Triple(_))
        {
            self.opaque = true;
            return Shape::Wide;
        }
        self.read_graph(active);
        let pred = match &t.predicate {
            NamedNodePattern::NamedNode(n) => {
                self.read_pred(n.as_str());
                Some(n.as_str())
            }
            NamedNodePattern::Variable(_) => {
                self.preds = None;
                None
            }
        };
        let is_s = |t: &TermPattern| matches!(t, TermPattern::Variable(v) if v.as_str() == S);
        let (sub, obj) = (is_s(&t.subject), is_s(&t.object));
        let s_elsewhere = matches!(&t.predicate, NamedNodePattern::Variable(v) if v.as_str() == S)
            || matches!(active, Active::Var(S));
        if s_elsewhere || !(sub || obj) {
            return Shape::Wide;
        }
        self.at(pred, sub, obj);
        Shape::Local
    }

    /// Record that quads of `pred` (`None`: any) decide their subject's or object's rows.
    fn at(&mut self, pred: Option<&str>, sub: bool, obj: bool) {
        match pred {
            Some(p) => {
                if sub {
                    self.local.subject_of.insert(p.to_string());
                }
                if obj {
                    self.local.object_of.insert(p.to_string());
                }
            }
            None => {
                self.local.any_subject |= sub;
                self.local.any_object |= obj;
            }
        }
    }

    /// Record a path's predicates; `Some` with its single steps when it is one step
    /// (an IRI, its inverse, or a choice of those), each as (IRI, reversed).
    fn path(&mut self, p: &PropertyPathExpression) -> Option<Vec<(String, bool)>> {
        use PropertyPathExpression as P;
        match p {
            P::NamedNode(n) => {
                self.read_pred(n.as_str());
                Some(vec![(n.as_str().to_string(), false)])
            }
            P::Reverse(inner) => self
                .path(inner)
                .map(|v| v.into_iter().map(|(n, r)| (n, !r)).collect()),
            P::Alternative(a, b) => {
                let a = self.path(a);
                let b = self.path(b);
                let mut a = a?;
                a.extend(b?);
                Some(a)
            }
            P::Distinct(inner) | P::Shortest(inner) => self.path(inner),
            P::Sequence(a, b) => {
                self.path(a);
                self.path(b);
                None
            }
            P::OneOrMore(inner) => {
                self.path(inner);
                None
            }
            P::ZeroOrMore(_) | P::ZeroOrOne(_) | P::Range { min: 0, .. } => {
                // a zero-length step matches every node of the graph, whatever its quads
                self.preds = None;
                None
            }
            P::Range { path, .. } => {
                self.path(path);
                None
            }
            P::NegatedPropertySet(_) | P::Multi(_) => {
                self.preds = None;
                None
            }
        }
    }

    fn pattern(&mut self, p: &GraphPattern, active: Active<'_>) -> Shape {
        use GraphPattern as GP;
        match p {
            GP::Bgp { patterns } => {
                if patterns.is_empty() {
                    return Shape::Free;
                }
                let mut shape = Shape::Local;
                for t in patterns {
                    if self.triple(t, active) != Shape::Local {
                        shape = Shape::Wide;
                    }
                }
                shape
            }
            GP::Path {
                subject,
                path,
                object,
            } => {
                if matches!(subject, TermPattern::Triple(_))
                    || matches!(object, TermPattern::Triple(_))
                {
                    self.opaque = true;
                    return Shape::Wide;
                }
                self.read_graph(active);
                let steps = self.path(path);
                let is_s =
                    |t: &TermPattern| matches!(t, TermPattern::Variable(v) if v.as_str() == S);
                let (sub, obj) = (is_s(subject), is_s(object));
                match steps {
                    Some(steps) if (sub || obj) && !matches!(active, Active::Var(S)) => {
                        for (n, reversed) in steps {
                            let (s, o) = if reversed { (obj, sub) } else { (sub, obj) };
                            self.at(Some(&n), s, o);
                        }
                        Shape::Local
                    }
                    _ => Shape::Wide,
                }
            }
            GP::Join { left, right } => {
                let (l, r) = (self.pattern(left, active), self.pattern(right, active));
                match (l, r) {
                    (Shape::Free, Shape::Free) => Shape::Free,
                    (Shape::Wide, _) | (_, Shape::Wide) => Shape::Wide,
                    _ => Shape::Local,
                }
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                let (l, r) = (self.pattern(left, active), self.pattern(right, active));
                let e = expression
                    .as_ref()
                    .map_or(Shape::Free, |e| self.expr(e, active));
                match (l, r) {
                    // a row that leaves ?s unbound could take it from any subject
                    (Shape::Free, Shape::Free) if e == Shape::Free => Shape::Free,
                    (Shape::Local, Shape::Local | Shape::Free) if e != Shape::Wide => Shape::Local,
                    _ => Shape::Wide,
                }
            }
            GP::Filter { expr, inner } => {
                let i = self.pattern(inner, active);
                let e = self.expr(expr, active);
                and(i, e)
            }
            GP::Union { left, right } => {
                let (l, r) = (self.pattern(left, active), self.pattern(right, active));
                if l == r { l } else { Shape::Wide }
            }
            GP::Graph { name, inner } => {
                if self.graph_var > 0 {
                    // the enclosing `GRAPH ?var` ranges over graphs this pattern does not
                    // read, so its solutions depend on which graphs exist
                    self.opaque = true;
                }
                let (inner_active, var) = match name {
                    NamedNodePattern::NamedNode(n) => (Active::Named(n.as_str()), false),
                    NamedNodePattern::Variable(v) => (Active::Var(v.as_str()), true),
                };
                self.graph_var += usize::from(var);
                let i = self.pattern(inner, inner_active);
                self.graph_var -= usize::from(var);
                if !reads_quad(inner) {
                    // `GRAPH ?g {}` and its kin list the graphs, which any quad can add or
                    // remove
                    self.opaque = true;
                    return Shape::Wide;
                }
                if self.nested > 0
                    || matches!(name, NamedNodePattern::Variable(v) if v.as_str() == S)
                {
                    // inside `EXISTS` or a subquery, `GRAPH ?g` binds its own `?g`
                    return Shape::Wide;
                }
                i
            }
            GP::Extend {
                inner,
                variable,
                expression,
            } => {
                let i = self.pattern(inner, active);
                let e = self.expr(expression, active);
                if variable.as_str() == G {
                    self.g_assigned = true;
                }
                if variable.as_str() == S {
                    return Shape::Wide;
                }
                and(i, e)
            }
            GP::Minus { left, right } => {
                // `MINUS` removes a row only when the two sides share a variable, and
                // binding `?s` to a subject can remove the only one they share
                let (l, r) = (self.pattern(left, active), self.pattern(right, active));
                match (l, r) {
                    (Shape::Free, Shape::Free) => Shape::Free,
                    _ => Shape::Wide,
                }
            }
            GP::Values { variables, .. } => {
                if variables.iter().any(|v| v.as_str() == G) {
                    self.g_assigned = true;
                }
                Shape::Free
            }
            GP::OrderBy { inner, expression } => {
                let i = self.pattern(inner, active);
                let e = self.orders(expression, active);
                and(i, e)
            }
            GP::Project { inner, variables } => {
                self.nested += 1;
                let i = self.pattern(inner, active);
                self.nested -= 1;
                let has = |n: &str| variables.iter().any(|v| v.as_str() == n);
                if !has(G) {
                    // the subquery's ?g, if any, is not the query's
                    self.in_graph_g = self.in_graph_g && i == Shape::Free;
                }
                match i {
                    Shape::Local if has(S) => Shape::Local,
                    Shape::Free => Shape::Free,
                    _ => Shape::Wide,
                }
            }
            GP::Distinct { inner } | GP::Reduced { inner } => self.pattern(inner, active),
            GP::Group {
                inner,
                variables,
                aggregates,
            } => {
                let i = self.pattern(inner, active);
                let mut e = Shape::Free;
                for (v, a) in aggregates {
                    if v.as_str() == G {
                        self.g_assigned = true;
                    }
                    e = worst(e, self.aggregate(a, active));
                }
                let by_s = variables.iter().any(|v| v.as_str() == S);
                if !variables.iter().any(|v| v.as_str() == G) {
                    self.in_graph_g = false;
                }
                // groups that keep each subject apart, each from its own rows
                if i == Shape::Local && by_s && e != Shape::Wide {
                    Shape::Local
                } else {
                    Shape::Wide
                }
            }
            GP::Slice { inner, .. } => {
                // which rows a slice keeps depends on every row
                self.pattern(inner, active);
                Shape::Wide
            }
            GP::Lateral { left, right }
            | GP::SemiJoin { left, right }
            | GP::AntiJoin { left, right } => {
                self.pattern(left, active);
                self.pattern(right, active);
                Shape::Wide
            }
            GP::Assign {
                inner,
                variable,
                expression,
            } => {
                self.pattern(inner, active);
                self.expr(expression, active);
                if variable.as_str() == G {
                    self.g_assigned = true;
                }
                Shape::Wide
            }
            GP::Unfold {
                inner,
                expression,
                variable,
                second,
            } => {
                self.pattern(inner, active);
                self.expr(expression, active);
                if variable.as_str() == G || second.as_ref().is_some_and(|v| v.as_str() == G) {
                    self.g_assigned = true;
                }
                Shape::Wide
            }
            GP::Service { .. } => {
                self.opaque = true;
                Shape::Wide
            }
        }
    }

    fn orders(&mut self, o: &[OrderExpression], active: Active<'_>) -> Shape {
        let mut e = Shape::Free;
        for x in o {
            let (OrderExpression::Asc(x) | OrderExpression::Desc(x)) = x;
            e = worst(e, self.expr(x, active));
        }
        e
    }

    fn aggregate(&mut self, a: &AggregateExpression, active: Active<'_>) -> Shape {
        match a {
            AggregateExpression::CountSolutions { .. } => Shape::Free,
            AggregateExpression::FunctionCall { name, expr, .. } => {
                if let AggregateFunction::Custom(n) = name
                    && !self.aggregates.iter().any(|f| f == n.as_str())
                {
                    self.opaque = true;
                }
                self.expr(expr, active)
            }
            AggregateExpression::Call { name, args, .. } => {
                if !self.aggregates.iter().any(|f| f == name.as_str()) {
                    self.opaque = true;
                }
                args.iter().fold(Shape::Free, |shape, arg| {
                    worst(shape, self.expr(arg, active))
                })
            }
            AggregateExpression::Fold {
                expr, value, order, ..
            } => {
                let mut e = self.expr(expr, active);
                if let Some(v) = value {
                    e = worst(e, self.expr(v, active));
                }
                worst(e, self.orders(order, active))
            }
        }
    }

    /// The shape of what an expression reads: `Free` without `EXISTS`, else the shape of
    /// its `EXISTS` patterns, which are evaluated with the row's `?s` substituted.
    fn expr(&mut self, e: &Expression, active: Active<'_>) -> Shape {
        use Expression as E;
        match e {
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => Shape::Free,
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
                let a = self.expr(a, active);
                worst(a, self.expr(b, active))
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => self.expr(a, active),
            E::In(a, list) => {
                let mut s = self.expr(a, active);
                for x in list {
                    s = worst(s, self.expr(x, active));
                }
                s
            }
            E::If(a, b, c) => {
                let a = self.expr(a, active);
                let b = self.expr(b, active);
                worst(worst(a, b), self.expr(c, active))
            }
            E::Coalesce(list) => {
                let mut s = Shape::Free;
                for x in list {
                    s = worst(s, self.expr(x, active));
                }
                s
            }
            E::FunctionCall(f, args) => {
                match f {
                    // a value that differs from call to call
                    Function::Now
                    | Function::Rand
                    | Function::Uuid
                    | Function::StrUuid
                    | Function::BNode => self.opaque = true,
                    Function::Custom(n) => {
                        let n = n.as_str();
                        // a function the catalog does not list may read the store
                        if volatile(n)
                            || (!n.starts_with(XSD) && !self.functions.iter().any(|x| x == n))
                        {
                            self.opaque = true;
                        }
                    }
                    _ => {}
                }
                let mut s = Shape::Free;
                for x in args {
                    s = worst(s, self.expr(x, active));
                }
                s
            }
            E::Exists(p) => {
                self.nested += 1;
                // a constant pattern, or one that only reads the row's own subject
                let shape = self.pattern(p, active);
                self.nested -= 1;
                shape
            }
        }
    }
}

/// The shape of a pattern filtered or extended by an expression of shape `e`. An
/// `EXISTS` that reads quads only stays local under a pattern that binds `?s`.
fn and(inner: Shape, e: Shape) -> Shape {
    match (inner, e) {
        (Shape::Wide, _) | (_, Shape::Wide) => Shape::Wide,
        (Shape::Free, Shape::Local) => Shape::Wide,
        (Shape::Free, Shape::Free) => Shape::Free,
        (Shape::Local, _) => Shape::Local,
    }
}

fn worst(a: Shape, b: Shape) -> Shape {
    match (a, b) {
        (Shape::Wide, _) | (_, Shape::Wide) => Shape::Wide,
        (Shape::Local, _) | (_, Shape::Local) => Shape::Local,
        _ => Shape::Free,
    }
}

/// Whether a call of the extension function `iri` can give another value on the same
/// input: the volatile ARQ functions, `fn:apply`, the service enhancer's `cacheRm` and
/// the `now` functions.
fn volatile(iri: &str) -> bool {
    iri.strip_prefix(AFN)
        .is_some_and(|l| VOLATILE_AFN.contains(&l))
        || iri.strip_prefix(XFN) == Some("apply")
        || iri == CACHE_RM
        || iri.ends_with("#now")
}

/// Whether a path can join a node to itself in zero steps, which matches nodes
/// without reading a quad.
fn zero_length(p: &PropertyPathExpression) -> bool {
    use PropertyPathExpression as P;
    match p {
        P::NamedNode(_) | P::NegatedPropertySet(_) => false,
        P::ZeroOrMore(_) | P::ZeroOrOne(_) | P::Range { min: 0, .. } => true,
        P::Reverse(a)
        | P::Distinct(a)
        | P::Shortest(a)
        | P::OneOrMore(a)
        | P::Range { path: a, .. } => zero_length(a),
        P::Sequence(a, b) => zero_length(a) && zero_length(b),
        P::Alternative(a, b) => zero_length(a) || zero_length(b),
        P::Multi(_) => true,
    }
}

/// Whether every solution of `p` matches a quad in its active graph. A nested `GRAPH`
/// reads another graph, so it does not count.
fn reads_quad(p: &GraphPattern) -> bool {
    use GraphPattern as GP;
    match p {
        GP::Bgp { patterns } => !patterns.is_empty(),
        GP::Path { path, .. } => !zero_length(path),
        GP::Join { left, right } | GP::Lateral { left, right } => {
            reads_quad(left) || reads_quad(right)
        }
        GP::LeftJoin { left, .. }
        | GP::Minus { left, .. }
        | GP::SemiJoin { left, .. }
        | GP::AntiJoin { left, .. } => reads_quad(left),
        GP::Union { left, right } => reads_quad(left) && reads_quad(right),
        GP::Filter { inner, .. }
        | GP::Extend { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. }
        | GP::Assign { inner, .. }
        | GP::Unfold { inner, .. } => reads_quad(inner),
        // without keys, a group of no rows is one solution
        GP::Group {
            inner, variables, ..
        } => !variables.is_empty() && reads_quad(inner),
        GP::Graph { .. } | GP::Values { .. } | GP::Service { .. } => false,
    }
}

/// How a pattern's variables get their values.
#[derive(Default)]
struct Binds {
    /// Bound in every solution, to a term of a stored quad.
    quad: BTreeSet<String>,
    /// Possibly bound to a term no stored quad holds: a constant, a computed value.
    unsafe_vars: BTreeSet<String>,
}

fn term_var(t: &TermPattern) -> Option<&str> {
    match t {
        TermPattern::Variable(v) => Some(v.as_str()),
        _ => None,
    }
}

/// How the variables of `p` get their values. A variable a join also binds from a
/// stored quad on the other side holds a stored term, since the two must be equal.
fn binds(p: &GraphPattern) -> Binds {
    use GraphPattern as GP;
    let minus = |a: &BTreeSet<String>, b: &BTreeSet<String>| -> BTreeSet<String> {
        a.difference(b).cloned().collect()
    };
    let keep = |a: BTreeSet<String>, vars: &[spargebra::term::Variable]| -> BTreeSet<String> {
        a.into_iter()
            .filter(|x| vars.iter().any(|v| v.as_str() == x))
            .collect()
    };
    match p {
        GP::Bgp { patterns } => {
            let mut b = Binds::default();
            for t in patterns {
                for v in [term_var(&t.subject), term_var(&t.object)]
                    .into_iter()
                    .flatten()
                {
                    b.quad.insert(v.to_string());
                }
                if let NamedNodePattern::Variable(v) = &t.predicate {
                    b.quad.insert(v.as_str().to_string());
                }
            }
            b
        }
        GP::Path {
            subject,
            path,
            object,
        } => {
            let mut b = Binds::default();
            let (s, o) = (term_var(subject), term_var(object));
            // a zero-length step from a constant binds the other end to that constant
            let constant_end = zero_length(path) && (s.is_none() || o.is_none());
            for v in [s, o].into_iter().flatten() {
                if constant_end {
                    b.unsafe_vars.insert(v.to_string());
                } else {
                    b.quad.insert(v.to_string());
                }
            }
            b
        }
        GP::Join { left, right } | GP::Lateral { left, right } => {
            let (l, r) = (binds(left), binds(right));
            let mut unsafe_vars = minus(&l.unsafe_vars, &r.quad);
            unsafe_vars.extend(minus(&r.unsafe_vars, &l.quad));
            let mut quad = l.quad;
            quad.extend(r.quad);
            Binds { quad, unsafe_vars }
        }
        GP::LeftJoin { left, right, .. } => {
            let (l, r) = (binds(left), binds(right));
            let mut unsafe_vars = l.unsafe_vars;
            unsafe_vars.extend(minus(&r.unsafe_vars, &l.quad));
            Binds {
                quad: l.quad,
                unsafe_vars,
            }
        }
        GP::Union { left, right } => {
            let (l, r) = (binds(left), binds(right));
            let mut unsafe_vars = l.unsafe_vars;
            unsafe_vars.extend(r.unsafe_vars);
            Binds {
                quad: l.quad.intersection(&r.quad).cloned().collect(),
                unsafe_vars,
            }
        }
        GP::Minus { left, .. } | GP::SemiJoin { left, .. } | GP::AntiJoin { left, .. } => {
            binds(left)
        }
        GP::Filter { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Distinct { inner }
        | GP::Reduced { inner }
        | GP::Slice { inner, .. } => binds(inner),
        GP::Graph { name, inner } => {
            let mut b = binds(inner);
            if let NamedNodePattern::Variable(v) = name {
                b.quad.insert(v.as_str().to_string());
            }
            b
        }
        GP::Extend {
            inner,
            variable,
            expression,
        } => {
            let mut b = binds(inner);
            match expression {
                Expression::Variable(x) if b.quad.contains(x.as_str()) => {
                    b.quad.insert(variable.as_str().to_string());
                }
                _ => {
                    b.unsafe_vars.insert(variable.as_str().to_string());
                }
            }
            b
        }
        GP::Values { variables, .. } => Binds {
            quad: BTreeSet::new(),
            unsafe_vars: variables.iter().map(|v| v.as_str().to_string()).collect(),
        },
        GP::Project { inner, variables } => {
            let b = binds(inner);
            Binds {
                quad: keep(b.quad, variables),
                unsafe_vars: keep(b.unsafe_vars, variables),
            }
        }
        GP::Group {
            inner,
            variables,
            aggregates,
        } => {
            let b = binds(inner);
            let mut unsafe_vars = keep(b.unsafe_vars, variables);
            unsafe_vars.extend(aggregates.iter().map(|(v, _)| v.as_str().to_string()));
            Binds {
                quad: keep(b.quad, variables),
                unsafe_vars,
            }
        }
        GP::Assign {
            inner, variable, ..
        } => {
            let mut b = binds(inner);
            b.quad.remove(variable.as_str());
            b.unsafe_vars.insert(variable.as_str().to_string());
            b
        }
        GP::Unfold {
            inner,
            variable,
            second,
            ..
        } => {
            let mut b = binds(inner);
            for v in std::iter::once(variable).chain(second) {
                b.quad.remove(v.as_str());
                b.unsafe_vars.insert(v.as_str().to_string());
            }
            b
        }
        // opaque anyway
        GP::Service { .. } => Binds {
            quad: BTreeSet::new(),
            unsafe_vars: [S, G].map(String::from).into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRE: &str = "PREFIX ex: <http://example.org/> ";

    fn scope(q: &str) -> Option<QueryScope> {
        QueryScope::of(&format!("{PRE}{q}"))
    }

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter()
            .map(|s| format!("http://example.org/{s}"))
            .collect()
    }

    #[test]
    fn star_shapes_are_local() {
        let s = scope(
            "SELECT ?s ?text WHERE { ?s ex:title ?t ; ex:year ?y \
             BIND(CONCAT(?t, STR(?y)) AS ?text) }",
        )
        .unwrap();
        assert_eq!(s.preds, Some(set(&["title", "year"])));
        assert_eq!(s.graphs, None);
        let l = s.local.unwrap();
        assert_eq!(l.subject_of, set(&["title", "year"]));
        assert!(l.object_of.is_empty() && !l.any_subject && !l.graph_scoped);

        // optional parts, filters on the subject's own quads, inverse steps, grouping
        let l = scope(
            "SELECT ?s (GROUP_CONCAT(?l) AS ?text) WHERE { ?s ex:label ?l \
             OPTIONAL { ?s ex:note ?n } FILTER NOT EXISTS { ?s ex:hidden true } \
             ?s ^ex:cites|ex:links ?o } GROUP BY ?s",
        )
        .unwrap()
        .local
        .unwrap();
        assert_eq!(l.subject_of, set(&["label", "note", "hidden", "links"]));
        assert_eq!(l.object_of, set(&["cites"]));

        // `?s ?p ?o` is local, but reads every predicate
        let s = scope("SELECT ?s ?text WHERE { ?s ?p ?text }").unwrap();
        assert_eq!(s.preds, None);
        assert!(s.local.unwrap().any_subject);
    }

    #[test]
    fn graphs() {
        let s = scope("SELECT ?s ?text WHERE { GRAPH ex:a { ?s ex:p ?text } }").unwrap();
        assert_eq!(s.graphs, Some(set(&["a"])));
        assert!(!s.local.as_ref().unwrap().graph_scoped);
        let s = scope("SELECT ?s ?text ?g WHERE { GRAPH ?g { ?s ex:p ?text } }").unwrap();
        assert_eq!(s.graphs, None);
        assert!(s.local.unwrap().graph_scoped);
        // ?g selected, but a pattern reads the default graph: no locality
        let s = scope("SELECT ?s ?text ?g WHERE { ?s a ex:C GRAPH ?g { ?s ex:p ?text } }").unwrap();
        assert!(s.local.is_none());
        let s = scope("SELECT ?s ?text ?g WHERE { GRAPH ?h { ?s ex:p ?text } BIND(?h AS ?g) }")
            .unwrap();
        assert!(s.local.is_none());
        // the special graphs stand for any graph
        let s = scope("SELECT ?s ?text WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ex:p ?text } }")
            .unwrap();
        assert_eq!(s.graphs, None);
    }

    #[test]
    fn wide_shapes_keep_the_footprint() {
        for q in [
            // a hop through another node
            "SELECT ?s ?text WHERE { ?s ex:author ?a . ?a ex:name ?text }",
            // a pattern without ?s
            "SELECT ?s ?text WHERE { ?s ex:p ?text . ex:x ex:q ?o }",
            // a row without ?s, then joined
            "SELECT ?s ?text WHERE { { VALUES ?t { \"x\" } OPTIONAL { ?s ex:p ?t } } ?s ex:q ?text }",
            "SELECT ?s ?text WHERE { ?s ex:p ?text FILTER NOT EXISTS { ?o ex:q ?text } }",
            "SELECT ?s ?text WHERE { ?s ex:p ?text } LIMIT 10",
            "SELECT ?s ?text WHERE { ?s ex:p+ ?text }",
            "SELECT ?s ?text WHERE { ?s ex:p/ex:q ?text }",
            "SELECT ?s (COUNT(*) AS ?text) WHERE { ?s ex:p ?o . ?o ex:q ?z } GROUP BY ?s",
            "SELECT ?s ?text WHERE { { SELECT ?text WHERE { ?s ex:p ?text } } ?s ex:q ?z }",
            // binding ?s would remove the variable MINUS shares
            "SELECT ?s ?text WHERE { ?s ex:title ?text MINUS { ?s ex:blocked true } }",
            // a GRAPH pattern inside EXISTS or a subquery binds a graph of its own
            "SELECT ?s ?text WHERE { ?s ex:title ?text FILTER EXISTS { GRAPH ex:x { ?s ex:flag true } } }",
            "SELECT ?s ?text ?g WHERE { GRAPH ?g { ?s ex:title ?text } \
             { SELECT ?s WHERE { GRAPH ?g { ?s ex:flag true } } } }",
        ] {
            let s = scope(q).unwrap_or_else(|| panic!("{q}"));
            assert!(s.local.is_none(), "{q}");
            assert!(s.preds.is_some(), "{q}");
        }
        // a zero-length or negated step matches any predicate
        for q in [
            "SELECT ?s ?text WHERE { ?s ex:p* ?text }",
            "SELECT ?s ?text WHERE { ?s !ex:p ?text }",
        ] {
            assert_eq!(scope(q).unwrap().preds, None, "{q}");
        }
    }

    #[test]
    fn opaque_shapes_have_no_footprint() {
        for q in [
            "SELECT ?s ?text WHERE { SERVICE <http://remote/> { ?s ex:p ?text } }",
            "SELECT ?s ?text WHERE { ?s <http://jena.apache.org/text#query> \"x\" ; ex:p ?text }",
            "SELECT ?s ?text WHERE { ?s ex:p ?text FILTER(<http://custom/fn>(?text)) }",
            "SELECT ?s ?text WHERE { GRAPH ?g { } ?s ex:p ?text }",
            "SELECT ?s ?text WHERE { ?s <http://www.w3.org/2000/01/rdf-schema#member> ?text }",
            "not a query",
            "ASK { ?s ex:p ?o }",
            // a GRAPH ?g whose body reads another graph, or no quad, in some solutions
            "SELECT ?s ?text ?g WHERE { GRAPH ?g { GRAPH ex:source { ?s ex:title ?text } } }",
            "SELECT ?s ?text WHERE { GRAPH ?g { ?s ex:title ?text GRAPH ex:b { ?s ex:q ?z } } }",
            "SELECT ?s ?text ?g WHERE { GRAPH ?g { ?s ex:title ?text \
             FILTER EXISTS { GRAPH ?g { ?s ex:flag true } } } }",
            "SELECT ?s ?text WHERE { GRAPH ?g { { ?s ex:title ?text } UNION { BIND(ex:a AS ?s) BIND(\"x\" AS ?text) } } }",
            "SELECT ?s ?text WHERE { GRAPH ex:a { VALUES (?s ?text) { (ex:b \"t\") } } }",
            "SELECT ?s ?text WHERE { GRAPH ?g { ?s ex:p* ex:o BIND(\"t\" AS ?text) } }",
            // ?s or ?g that need not come from a stored quad
            "SELECT ?s ?text WHERE { VALUES (?s ?text) { (ex:doc \"text\") } }",
            "SELECT ?s ?text WHERE { ?x ex:title ?text BIND(IRI(CONCAT(STR(?x), \"#doc\")) AS ?s) }",
            "SELECT ?s ?text WHERE { { ?s ex:title ?text } UNION { VALUES (?s ?text) { (ex:a \"t\") } } }",
            "SELECT ?s ?text ?g WHERE { ?s ex:title ?text VALUES ?g { ex:g } }",
            "SELECT ?s ?text WHERE { ?s ex:p* ex:o . ex:o ex:title ?text }",
            "SELECT ?s ?text WHERE { ?x ex:title ?text { SELECT (ex:a AS ?s) WHERE {} } }",
            // volatile functions
            "SELECT ?s ?text WHERE { ?s ex:title ?t BIND(CONCAT(?t, STR(NOW())) AS ?text) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?text FILTER(RAND() < 0.5) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?t BIND(CONCAT(?t, STRUUID()) AS ?text) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?t BIND(CONCAT(?t, STR(UUID())) AS ?text) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?text FILTER(isBlank(BNODE())) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?t \
             BIND(CONCAT(?t, STR(<http://jena.apache.org/ARQ/function#nowtz>())) AS ?text) }",
            "SELECT ?s ?text WHERE { ?s ex:title ?t \
             BIND(CONCAT(?t, <http://jena.apache.org/ARQ/function#system-timezone>()) AS ?text) }",
            // GeoSPARQL properties the planner may rewrite into spatial relations
            "SELECT ?s ?text WHERE { ?s <http://www.opengis.net/ont/geosparql#sfWithin> ex:area ; ex:title ?text }",
            "SELECT ?s ?text WHERE { ?s <http://www.opengis.net/ont/geosparql#ehMeet> ?o ; ex:title ?text }",
            "SELECT ?s ?text WHERE { ?s <http://www.opengis.net/ont/geosparql#rcc8ntpp> ?o ; ex:title ?text }",
            "SELECT ?s ?text WHERE { ?s <http://www.opengis.net/ont/geosparql#hasMetricArea> ?a ; ex:title ?text }",
        ] {
            assert_eq!(scope(q), None, "{q}");
        }
        // ?s from a stored quad, also when a join or BIND carries it
        for q in [
            "SELECT ?s ?text WHERE { VALUES ?s { ex:a ex:b } ?s ex:title ?text }",
            "SELECT ?s ?text WHERE { VALUES ?x { 1 } OPTIONAL { ?s ex:p ?x } ?s ex:title ?text }",
            "SELECT ?s ?text WHERE { ?x ex:title ?text BIND(?x AS ?s) }",
        ] {
            assert!(scope(q).is_some(), "{q}");
        }
        // an XSD cast is a built-in
        assert!(
            QueryScope::of(&format!(
                "{PRE}PREFIX xsd: <{XSD}> SELECT ?s ?text WHERE {{ ?s ex:p ?o BIND(xsd:string(?o) AS ?text) }}"
            ))
            .unwrap()
            .local
            .is_some()
        );
    }

    #[test]
    fn volatile_functions_match_the_query_caches() {
        use crate::sparql::expr::{Expr, Func};
        for l in VOLATILE_AFN {
            let iri = format!("{AFN}{l}");
            assert!(volatile(&iri), "{iri}");
            if !matches!(*l, "system-timezone" | "nowtz") {
                let e = Expr::Call(Func::Ext(iri.clone()), vec![]);
                assert!(!crate::sparql::cache::deterministic(&e), "{iri}");
            }
        }
        for iri in [format!("{XFN}apply"), CACHE_RM.into(), format!("{AFN}now")] {
            assert!(volatile(&iri), "{iri}");
            let e = Expr::Call(Func::Ext(iri.clone()), vec![]);
            assert!(!crate::sparql::cache::deterministic(&e), "{iri}");
        }
        for iri in [format!("{XFN}upper-case"), format!("{AFN}strlen")] {
            assert!(!volatile(&iri), "{iri}");
        }
    }
}
