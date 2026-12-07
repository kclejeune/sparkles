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
//! that touches the footprint.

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
            functions: crate::sparql::catalog::extension_functions(),
            aggregates: crate::sparql::catalog::extension_aggregates(),
            property_functions: crate::sparql::catalog::property_functions(),
        };
        let (shape, projected) = w.top(&pattern);
        if w.opaque {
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
        if self.property_functions.iter().any(|f| f == p)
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
            P::Distinct(inner) => self.path(inner),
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
            P::NegatedPropertySet(_) | P::Multi(_) | P::Shortest(_) => {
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
                let inner_active = match name {
                    NamedNodePattern::NamedNode(n) => Active::Named(n.as_str()),
                    NamedNodePattern::Variable(v) => Active::Var(v.as_str()),
                };
                let i = self.pattern(inner, inner_active);
                if i == Shape::Free {
                    // `GRAPH ?g {}` lists the graphs, which any quad can add or remove
                    self.opaque = true;
                    return Shape::Wide;
                }
                if matches!(name, NamedNodePattern::Variable(v) if v.as_str() == S) {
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
                let (l, r) = (self.pattern(left, active), self.pattern(right, active));
                match (l, r) {
                    (Shape::Free, Shape::Free) => Shape::Free,
                    (Shape::Local, Shape::Local | Shape::Free) => Shape::Local,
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
                let i = self.pattern(inner, active);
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
                if let Function::Custom(n) = f
                    && !n.as_str().starts_with(XSD)
                    && !self.functions.iter().any(|x| x == n.as_str())
                {
                    // a function the catalog does not list may read the store
                    self.opaque = true;
                }
                let mut s = Shape::Free;
                for x in args {
                    s = worst(s, self.expr(x, active));
                }
                s
            }
            E::Exists(p) => match self.pattern(p, active) {
                // a constant pattern, or one that only reads the row's own subject
                Shape::Free => Shape::Free,
                Shape::Local => Shape::Local,
                Shape::Wide => Shape::Wide,
            },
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
             ?s ^ex:cites|ex:links ?o MINUS { ?s ex:draft ?d } } GROUP BY ?s",
        )
        .unwrap()
        .local
        .unwrap();
        assert_eq!(
            l.subject_of,
            set(&["label", "note", "hidden", "links", "draft"])
        );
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
        ] {
            assert_eq!(scope(q), None, "{q}");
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
}
