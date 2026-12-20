//! SHACL Advanced Features rules (the W3C Working Group Note of 2017, §8): `sh:rule` with
//! `sh:TripleRule` and `sh:SPARQLRule`, `sh:condition`, `sh:order` and `sh:deactivated`.
//!
//! [`Shapes::rules`] gives the rules of a shapes graph in the order they run. A rule
//! belongs to a shape, and its focus nodes are the shape's target nodes that conform to
//! every shape of its `sh:condition`. A triple rule evaluates its subject, predicate and
//! object node expressions at each focus node and infers every combination whose subject
//! is an IRI or a blank node and whose predicate is an IRI, as TopBraid's engine does. A
//! SPARQL rule runs its CONSTRUCT query once per focus node with `$this` pre-bound.
//!
//! The iteration of the rules, and where the inferred triples go, belong to the caller.
//! [`RuleData`] evaluates one rule over the state of a snapshot, and the reasoner's
//! `shacl-af` profile adds the inferred triples to the snapshot it reads next, through an
//! overlay of the facts derived so far.

use crate::data::DataGraph;
use crate::nodeeval::Scope;
use crate::nodeexpr::ExprId;
use crate::shapes::{Parser, ShapeId, Shapes, as_subject, literal_bool};
use crate::validate::{Cx, Engine, ValidateOptions};
use crate::vocab::{rdf, sh};
use anyhow::{Context as _, Result, anyhow, bail};
use oxrdf::Term;
use spargebra::Query;
use spargebra::term::TermPattern;
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;
use std::sync::Arc;

/// A rule of a shapes graph.
#[derive(Clone, Debug)]
pub struct Rule {
    /// the rule's node in the shapes graph
    pub node: Term,
    /// the shape whose targets are the rule's focus nodes
    pub shape: ShapeId,
    /// the shape's `sh:order`, 0 when it has none
    pub shape_order: f64,
    /// the rule's `sh:order`, 0 when it has none
    pub order: f64,
    /// the shapes of `sh:condition`
    pub conditions: Vec<ShapeId>,
    pub kind: RuleKind,
}

/// What a rule infers.
#[derive(Clone, Debug)]
pub enum RuleKind {
    /// `sh:TripleRule`: the node expressions of `sh:subject`, `sh:predicate` and
    /// `sh:object`
    Triple {
        subject: ExprId,
        predicate: ExprId,
        object: ExprId,
    },
    /// `sh:SPARQLRule`: the CONSTRUCT query of `sh:construct`
    Sparql { text: String, query: Box<Query> },
}

impl Rule {
    /// The key that orders the rules: the shape's order, then the rule's. Rules with
    /// equal keys run together.
    pub fn key(&self) -> (f64, f64) {
        (self.shape_order, self.order)
    }
}

impl Shapes {
    /// Why a rule program cannot be replayed from changes to the selected
    /// input graphs. Check translated rules and compiled constraints and
    /// expressions, including nested shape references and function bodies.
    pub fn rule_replay_blocker(&self, graphs: &[String]) -> Option<String> {
        self.visit_rule_queries(|q| {
            if !crate::memo::query_is_replayable(q, graphs) {
                bail!(
                    "query reads outside the input graphs or uses a volatile or unknown function"
                );
            }
            Ok(())
        })
        .err()
        .map(|e| format!("{e:#}"))
    }

    /// Visit the compiled queries, including translated SPIN bodies and the
    /// conditions and expressions that the rules can evaluate.
    pub fn visit_rule_queries(&self, mut visit: impl FnMut(&Query) -> Result<()>) -> Result<()> {
        for rule in &self.rules {
            if let RuleKind::Sparql { query, .. } = &rule.kind {
                visit(query).with_context(|| format!("rule {}", rule.node))?;
            }
        }
        crate::sparql::check_compiled_queries(self, None, visit)
    }

    /// The shapes of the store graphs `graphs` (a graph that does not exist gives
    /// nothing) for their rules, with their SPIN rules translated to SPARQL rules
    /// ([`crate::spin`], whose queries get the declarations of `prefixes`). Blank nodes
    /// keep their store identity.
    pub fn for_rules(
        snap: &Snapshot,
        graphs: &[String],
        prefixes: &[(String, String)],
    ) -> Result<Shapes> {
        Self::for_rules_with_data(snap, graphs, &[], prefixes)
    }

    /// Like [`Shapes::for_rules`], also consulting `data_graphs` for `rdf:type` and
    /// `rdfs:subClassOf` when checking class-valued SPIN `spl:valueType` template arguments
    /// across separate shapes and data graphs.
    pub fn for_rules_with_data(
        snap: &Snapshot,
        graphs: &[String],
        data_graphs: &[String],
        prefixes: &[(String, String)],
    ) -> Result<Shapes> {
        Ok(Self::for_rules_schema(snap, graphs, data_graphs, prefixes)?.0)
    }

    /// [`Shapes::for_rules_with_data`], with what a maintained run of the rules needs to
    /// tell a change of the shapes from a change of the data ([`RuleSchema`]).
    pub fn for_rules_schema(
        snap: &Snapshot,
        graphs: &[String],
        data_graphs: &[String],
        prefixes: &[(String, String)],
    ) -> Result<(Shapes, RuleSchema)> {
        let mut g = oxrdf::Graph::new();
        for iri in graphs {
            if sparkles_core::validation::graph_id(snap, iri).is_none() {
                continue;
            }
            g.extend(crate::data::read_graph(snap, Some(iri))?.iter());
        }
        let schema = RuleSchema::of(&g);
        if schema.spin {
            let extra =
                (!data_graphs.is_empty()).then(|| crate::spin::ExtraTypes::new(snap, data_graphs));
            let spin = crate::spin::translate_with_extra_types(&g, extra.as_ref(), prefixes)?;
            g.extend(spin.iter());
        }
        let mut shapes = Parser::new(&g).parse(true)?;
        shapes.source_graph = graphs.first().cloned();
        Ok((shapes, schema))
    }

    /// An estimate of the heap the parsed shapes hold, for a caller that keeps them: the
    /// terms and their index, the shapes with their paths, targets, messages,
    /// non-validating characteristics and constraints, the node expressions, the custom
    /// functions, the property groups and the rules. A parsed SPARQL query counts as
    /// several times the size of its text, or as [`PARSED_QUERY`] bytes when its text is
    /// not kept, and a compiled `sh:pattern` as several times the size of its source.
    pub fn heap_bytes(&self) -> usize {
        use crate::nodeexpr::{Expr, FnKind};
        use sparkles_budget::sizes::table_bytes;
        use std::mem::size_of;
        let terms: usize = self.terms.iter().map(term_heap).sum();
        let mut n = self.terms.capacity() * size_of::<Term>()
            + terms
            + table_bytes(
                self.tindex.capacity(),
                size_of::<(Term, crate::shapes::Tid)>(),
            )
            + terms
            + self.shapes.capacity() * size_of::<crate::shapes::Shape>()
            + table_bytes(self.by_node.capacity(), size_of::<(Term, ShapeId)>())
            + self.by_node.keys().map(term_heap).sum::<usize>()
            + self.exprs.capacity() * size_of::<Expr>()
            + self.expr_nodes.capacity() * size_of::<Term>()
            + self.expr_nodes.iter().map(term_heap).sum::<usize>()
            + self.functions.capacity() * size_of::<crate::nodeexpr::CustomFn>()
            + table_bytes(
                self.groups.capacity(),
                size_of::<(Term, crate::shapes::GroupInfo)>(),
            )
            + self.source_graph.as_ref().map_or(0, String::capacity)
            + self.rule_error.as_ref().map_or(0, String::capacity)
            + self.rules.capacity() * size_of::<Rule>();
        // the SPARQL-based components the shapes declare, each counted once however many
        // constraints share it
        let mut components: rustc_hash::FxHashSet<*const crate::sparql::SparqlComponent> =
            Default::default();
        for sh in &self.shapes {
            n += term_heap(&sh.node)
                + sh.path.as_ref().map_or(0, path_heap)
                + sh.targets.capacity() * size_of::<crate::shapes::Target>()
                + sh.severity.as_str().len()
                + literals_heap(&sh.messages)
                + sh.constraints.capacity() * size_of::<crate::shapes::Constraint>()
                + sh.constraints
                    .iter()
                    .map(|c| constraint_heap(c, &mut components))
                    .sum::<usize>();
            if let Some(info) = &sh.info {
                n += size_of::<crate::shapes::ShapeInfo>()
                    + literals_heap(&info.names)
                    + literals_heap(&info.descriptions)
                    + info.group.as_ref().map_or(0, term_heap)
                    + info.default_value.as_ref().map_or(0, term_heap)
                    + info.editor.as_ref().map_or(0, |e| e.as_str().len())
                    + info.viewer.as_ref().map_or(0, |v| v.as_str().len());
            }
        }
        for e in &self.exprs {
            n += match e {
                Expr::Var(v) => v.capacity(),
                Expr::List(l) => l.capacity() * size_of::<crate::shapes::Tid>(),
                Expr::PathValues { path, .. } => path_heap(path),
                Expr::Intersection(v) | Expr::Concat(v) => v.capacity() * size_of::<ExprId>(),
                Expr::SparqlFn { name, args, .. } => {
                    name.capacity() + args.capacity() * size_of::<ExprId>() + PARSED_QUERY
                }
                Expr::Select(t) | Expr::SparqlExpr(t) => {
                    size_of::<crate::nodeexpr::SparqlText>()
                        + t.text.capacity()
                        + QUERY_FACTOR * t.text.len()
                }
                Expr::Custom { args, .. } => {
                    args.capacity() * size_of::<crate::nodeexpr::CallArg>()
                        + args
                            .iter()
                            .map(|a| match &a.key {
                                crate::nodeexpr::ArgKey::Param(p) => p.as_str().len(),
                                crate::nodeexpr::ArgKey::Index(_) => 0,
                            })
                            .sum::<usize>()
                }
                Expr::Arg(crate::nodeexpr::ArgKey::Param(p)) => p.as_str().len(),
                Expr::SparqlCall {
                    func, params, args, ..
                } => {
                    func.as_str().len()
                        + PARSED_QUERY
                        + params.capacity() * size_of::<(String, bool)>()
                        + params.iter().map(|(v, _)| v.capacity()).sum::<usize>()
                        + args.capacity() * size_of::<ExprId>()
                }
                _ => 0,
            };
        }
        for f in &self.functions {
            n += f.iri.as_str().len();
            if let FnKind::Named { params } = &f.kind {
                n += params.capacity() * size_of::<crate::nodeexpr::FnParam>()
                    + params.iter().map(|p| p.path.as_str().len()).sum::<usize>();
            }
        }
        for (k, g) in &self.groups {
            n += term_heap(k) + literals_heap(&g.labels);
        }
        for r in &self.rules {
            n += term_heap(&r.node) + r.conditions.capacity() * size_of::<ShapeId>();
            if let RuleKind::Sparql { text, .. } = &r.kind {
                n += text.capacity() + QUERY_FACTOR * text.len() + size_of::<Query>();
            }
        }
        n
    }

    /// The active SHACL-AF rules of the shapes graph, ordered by [`Rule::key`] and then by
    /// their nodes. The rules of deactivated shapes and deactivated rules are left out.
    /// A rule the parser could not read fails here, and not when the shapes are read for
    /// validation.
    pub fn rules(&self) -> Result<&[Rule]> {
        match &self.rule_error {
            Some(e) => Err(anyhow!("{e}")),
            None => Ok(&self.rules),
        }
    }
}

/// The heap of a parsed SPARQL query whose text is not kept.
pub const PARSED_QUERY: usize = 4096;

/// The heap of a parsed SPARQL query, or of a compiled regular expression, per byte of its
/// text.
const QUERY_FACTOR: usize = 8;

/// The heap a term owns beyond its inline size. An RDF 1.2 triple term owns its boxed
/// triple and what the triple's subject, predicate and object own, at any depth.
fn term_heap(t: &Term) -> usize {
    match t {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => literal_heap(l),
        Term::Triple(tr) => {
            let subject = match &tr.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            };
            std::mem::size_of::<oxrdf::Triple>()
                + subject
                + tr.predicate.as_str().len()
                + term_heap(&tr.object)
        }
    }
}

fn literal_heap(l: &oxrdf::Literal) -> usize {
    l.value().len() + l.language().map_or(0, str::len) + l.datatype().as_str().len()
}

/// The heap of a vector of literals: its slots and their strings.
fn literals_heap(ls: &[oxrdf::Literal]) -> usize {
    std::mem::size_of_val(ls) + ls.iter().map(literal_heap).sum::<usize>()
}

/// The heap a property path owns beyond its inline size.
fn path_heap(p: &crate::path::PropertyPath) -> usize {
    use crate::path::PropertyPath as P;
    use std::mem::size_of;
    match p {
        P::Predicate(n) => n.as_str().len(),
        P::Inverse(a) | P::ZeroOrMore(a) | P::OneOrMore(a) | P::ZeroOrOne(a) => {
            size_of::<P>() + path_heap(a)
        }
        P::Sequence(v) | P::Alternative(v) => {
            v.capacity() * size_of::<P>() + v.iter().map(path_heap).sum::<usize>()
        }
    }
}

/// The heap a SPARQL-based component declaration owns, with its shared allocation: its
/// IRI, its parameters, its validators with their texts, prefixes and messages, and its
/// messages.
fn component_heap(c: &crate::sparql::SparqlComponent) -> usize {
    use std::mem::size_of;
    let validator = |v: &crate::sparql::Validator| {
        v.text.capacity()
            + v.prefixes.capacity() * size_of::<(String, String)>()
            + v.prefixes
                .iter()
                .map(|(p, n)| p.capacity() + n.capacity())
                .sum::<usize>()
            + literals_heap(&v.messages)
    };
    // the shared allocation holds the two reference counts beside the declaration
    2 * size_of::<usize>()
        + size_of::<crate::sparql::SparqlComponent>()
        + c.iri.as_str().len()
        + c.params.capacity() * size_of::<crate::sparql::Parameter>()
        + c.params
            .iter()
            .map(|p| p.path.as_str().len() + p.var.capacity())
            .sum::<usize>()
        + [&c.validator, &c.node_validator, &c.property_validator]
            .into_iter()
            .flatten()
            .map(validator)
            .sum::<usize>()
        + literals_heap(&c.messages)
}

/// The heap a constraint owns beyond its inline size. A SPARQL-based component that
/// several constraints share is counted with the first of them, which `components`
/// records.
fn constraint_heap(
    c: &crate::shapes::Constraint,
    components: &mut rustc_hash::FxHashSet<*const crate::sparql::SparqlComponent>,
) -> usize {
    use crate::shapes::{Constraint as C, Tid};
    use std::mem::size_of;
    match c {
        C::Datatype(n) => n.as_str().len(),
        // the value's own heap is at most the term's
        C::MinExclusive(t, _)
        | C::MinInclusive(t, _)
        | C::MaxExclusive(t, _)
        | C::MaxInclusive(t, _) => 2 * term_heap(t),
        C::Pattern(p) => {
            size_of::<crate::shapes::Pattern>()
                + p.pattern.capacity()
                + p.flags.as_ref().map_or(0, String::capacity)
                + QUERY_FACTOR * p.pattern.len()
                + 1024
        }
        C::LanguageIn(v) => {
            v.capacity() * size_of::<String>() + v.iter().map(String::capacity).sum::<usize>()
        }
        C::And(v) | C::Or(v) | C::Xone(v) => v.capacity() * size_of::<ShapeId>(),
        C::QualifiedMin(q) | C::QualifiedMax(q) => {
            size_of::<crate::shapes::Qualified>() + q.siblings.capacity() * size_of::<ShapeId>()
        }
        C::Closed { allowed, ignored } => {
            allowed.capacity() * size_of::<Tid>()
                + ignored.capacity() * size_of::<Term>()
                + ignored.iter().map(term_heap).sum::<usize>()
        }
        C::In(v) => v.capacity() * size_of::<Tid>(),
        C::Sparql(q) => {
            size_of::<crate::sparql::SparqlConstraint>()
                + term_heap(&q.node)
                + q.query.capacity()
                + QUERY_FACTOR * q.query.len()
                + literals_heap(&q.messages)
        }
        C::Component(c) => {
            // the component is shared by its instances, and counted once, and each
            // instance parses its own query from the component's validator, whose AST
            // owns every IRI the validator's prefixes expand
            let declared = if components.insert(std::sync::Arc::as_ptr(&c.component)) {
                component_heap(&c.component)
            } else {
                0
            };
            let text = [
                &c.component.validator,
                &c.component.node_validator,
                &c.component.property_validator,
            ]
            .into_iter()
            .flatten()
            .map(|v| v.text.len())
            .max()
            .unwrap_or(0)
            .max(written_len(&c.parsed));
            size_of::<crate::sparql::ComponentConstraint>()
                + c.bindings.capacity() * size_of::<(String, Term)>()
                + c.bindings
                    .iter()
                    .map(|(v, t)| v.capacity() + term_heap(t))
                    .sum::<usize>()
                + (QUERY_FACTOR * text).max(PARSED_QUERY)
                + literals_heap(&c.messages)
                + declared
        }
        _ => 0,
    }
}

/// The length of `q` written out, counted without building the text. A parsed query's
/// written form holds each of its IRIs in full, so this bounds the strings its AST owns.
fn written_len(q: &impl std::fmt::Display) -> usize {
    struct Count(usize);
    impl std::fmt::Write for Count {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 += s.len();
            Ok(())
        }
    }
    let mut n = Count(0);
    // counting never fails, and a `Display` that does only shortens the estimate's text
    let _ = std::fmt::write(&mut n, format_args!("{q}"));
    n.0
}

/// What a shapes graph holds besides its shapes, for a maintained run of its rules.
#[derive(Clone, Debug, Default)]
pub struct RuleSchema {
    /// the graph has SPIN rules, which are translated with the types of the data
    pub spin: bool,
    /// the nodes that describe shapes, rules, paths, node expressions and their lists:
    /// the subjects of SHACL predicates and SHACL types, and the blank nodes and the
    /// cells of RDF lists, named or not, that their triples reach. This includes every
    /// resource reachable from a SPIN rule, including named calls. When the shapes are
    /// read from the data graph, a triple with one of these subjects, a SHACL predicate,
    /// a SHACL type or `rdfs:subPropertyOf` changes the shapes.
    pub nodes: Vec<Term>,
    /// the properties declared subproperties of `spin:rule`, used or not. When the shapes
    /// are read from the data graph, a triple with one of these predicates attaches a SPIN
    /// rule and so changes the shapes.
    pub rule_properties: Vec<oxrdf::NamedNode>,
}

impl RuleSchema {
    fn of(g: &oxrdf::Graph) -> RuleSchema {
        let spin = crate::spin::has_rules(g);
        let mut seen: rustc_hash::FxHashSet<Term> = Default::default();
        let mut stack: Vec<Term> = Vec::new();
        let rule_properties = crate::spin::rule_property_aliases(g);
        // A template call may use arbitrary argument predicates on a named
        // resource. Follow the entire rule description, including aliases,
        // before the narrower walk from SHACL subjects can mark it visited.
        if spin {
            for p in &rule_properties {
                for t in g.triples_for_predicate(p) {
                    stack.push(t.object.into_owned());
                }
            }
            while let Some(n) = stack.pop() {
                if let Some(s) = as_subject(&n)
                    && !seen.contains(&n)
                {
                    stack.extend(g.triples_for_subject(s).map(|t| t.object.into_owned()));
                    seen.insert(n);
                }
            }
        }
        for t in g.iter() {
            if Self::schema_triple(t.predicate.as_str(), &t.object.into_owned()) {
                let s: Term = t.subject.into_owned().into();
                if seen.insert(s.clone()) {
                    stack.push(s);
                }
            }
        }
        // a cell of an RDF list, which the parser reads whatever its kind of node
        let first = rdf::FIRST;
        let rest = rdf::REST;
        let cell = |o: &Term| match o {
            Term::NamedNode(n) => {
                n.as_ref() != rdf::NIL
                    && (g.object_for_subject_predicate(n.as_ref(), first).is_some()
                        || g.object_for_subject_predicate(n.as_ref(), rest).is_some())
            }
            _ => false,
        };
        while let Some(n) = stack.pop() {
            let Some(s) = as_subject(&n) else { continue };
            for t in g.triples_for_subject(s) {
                let o: Term = t.object.into_owned();
                if (matches!(o, Term::BlankNode(_)) || cell(&o)) && seen.insert(o.clone()) {
                    stack.push(o);
                }
            }
        }
        let mut nodes: Vec<Term> = seen.into_iter().collect();
        nodes.sort_by_cached_key(|t| t.to_string());
        RuleSchema {
            spin,
            nodes,
            rule_properties,
        }
    }

    /// Whether a triple with this predicate and object belongs to the shapes, whatever
    /// its subject: a SHACL or SPIN predicate, a SHACL type, or `rdfs:subPropertyOf`,
    /// through which a property becomes a SPIN rule property.
    pub fn schema_triple(predicate: &str, object: &Term) -> bool {
        Self::schema_predicate(predicate)
            || (predicate == rdf::TYPE.as_str()
                && matches!(object, Term::NamedNode(o) if Self::schema_class(o.as_str())))
    }

    /// Whether a triple with this predicate belongs to the shapes whatever its subject
    /// and object: a SHACL or SPIN predicate, or `rdfs:subPropertyOf`. An `rdf:type`
    /// triple belongs to them when its class is one [`schema_class`](Self::schema_class)
    /// accepts.
    pub fn schema_predicate(predicate: &str) -> bool {
        Self::schema_class(predicate) || predicate == oxrdf::vocab::rdfs::SUB_PROPERTY_OF.as_str()
    }

    /// Whether `iri` is in the SHACL or SPIN namespaces, so that an `rdf:type` triple
    /// naming it as the class belongs to the shapes.
    pub fn schema_class(iri: &str) -> bool {
        const SPIN: [&str; 3] = [
            "http://spinrdf.org/spin#",
            "http://spinrdf.org/sp#",
            "http://spinrdf.org/spl#",
        ];
        iri.starts_with(crate::vocab::SH_NS) || SPIN.iter().any(|n| iri.starts_with(n))
    }
}

fn number(t: &Term, what: &str) -> Result<f64> {
    match t {
        Term::Literal(l) => l
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| anyhow!("{what} {t} is not a number")),
        _ => bail!("{what} {t} is not a number"),
    }
}

impl Parser<'_> {
    /// Read every `sh:rule` of the shapes graph into [`Shapes::rules`].
    pub(crate) fn parse_rules(&mut self) -> Result<()> {
        let mut pairs = Vec::new();
        for t in self.g.g.triples_for_predicate(sh::RULE) {
            self.check_deadline()?;
            pairs.push((Term::from(t.subject.into_owned()), t.object.into_owned()));
        }
        pairs.sort_by_cached_key(|(s, r)| (s.to_string(), r.to_string()));
        self.check_deadline()?;
        for (s, r) in pairs {
            let shape = self
                .shape(&s)
                .with_context(|| format!("the shape {s} of a rule"))?;
            if self.out.shapes[shape].deactivated {
                continue;
            }
            if let Some(rule) = self
                .rule(shape, &r)
                .with_context(|| format!("the rule {r}"))?
            {
                self.out.rules.push(rule);
            }
        }
        self.out.rules.sort_by(|a, b| {
            let (x, y) = (a.key(), b.key());
            x.0.total_cmp(&y.0)
                .then(x.1.total_cmp(&y.1))
                .then_with(|| a.node.to_string().cmp(&b.node.to_string()))
        });
        Ok(())
    }

    fn rule(&mut self, shape: ShapeId, r: &Term) -> Result<Option<Rule>> {
        if as_subject(r).is_none() {
            bail!("a rule must be an IRI or a blank node");
        }
        if self
            .g
            .objects(r, sh::DEACTIVATED)
            .iter()
            .any(|t| literal_bool(t) == Some(true))
        {
            return Ok(None);
        }
        let s_node = self.out.shapes[shape].node.clone();
        let shape_order = match self.g.object(&s_node, sh::ORDER) {
            Some(t) => number(&t, "sh:order")?,
            None => 0.0,
        };
        let order = match self.g.objects(r, sh::ORDER).as_slice() {
            [] => 0.0,
            [t] => number(t, "sh:order")?,
            _ => bail!("sh:order has more than one value"),
        };
        let mut conditions = Vec::new();
        for c in self.g.objects(r, sh::CONDITION) {
            conditions.push(self.shape(&c).context("sh:condition")?);
        }
        let triple = self.g.is_instance(r, sh::TRIPLE_RULE);
        let sparql = self.g.is_instance(r, sh::SPARQL_RULE);
        let kind = match (triple, sparql) {
            (true, false) => {
                let mut part = |p| -> Result<ExprId> {
                    match self.g.objects(r, p).as_slice() {
                        [t] => self.af_expr(t).with_context(|| p.as_str().to_string()),
                        [] => bail!("a triple rule needs one {}", p.as_str()),
                        _ => bail!("{} has more than one value", p.as_str()),
                    }
                };
                RuleKind::Triple {
                    subject: part(sh::SUBJECT)?,
                    predicate: part(sh::PREDICATE)?,
                    object: part(sh::OBJECT)?,
                }
            }
            (false, true) => {
                let text = match self.g.objects(r, sh::CONSTRUCT).as_slice() {
                    [Term::Literal(l)] => l.value().to_string(),
                    [_] => bail!("sh:construct is not a string"),
                    [] => bail!("a SPARQL rule needs sh:construct"),
                    _ => bail!("sh:construct has more than one value"),
                };
                let prefixes = crate::sparql::prefixes(&self.g, r, self.deadline)?;
                let query = crate::sparql::parse(&text, &prefixes, &["this".to_string()])?;
                if !matches!(query, Query::Construct { .. }) {
                    bail!("sh:construct is not a CONSTRUCT query");
                }
                RuleKind::Sparql {
                    text,
                    query: Box::new(query),
                }
            }
            (true, true) => bail!("a rule is both a triple rule and a SPARQL rule"),
            (false, false) => {
                let types = self.g.objects(r, rdf::TYPE);
                bail!(
                    "unsupported rule type{}",
                    match types.first() {
                        Some(t) => format!(" {t}"),
                        None => " (the rule has no rdf:type)".into(),
                    }
                )
            }
        };
        Ok(Some(Rule {
            node: r.clone(),
            shape,
            shape_order,
            order,
            conditions,
            kind,
        }))
    }
}

/// What a rule reads and writes, when its maintenance is local ([`Rule::maintenance`]).
///
/// A rule is local when what it infers at a focus node, and whether the node is a focus
/// node, depend only on the triples whose subject or object is that node, the shapes
/// and the class hierarchy. A change of the data then changes the inferences of the
/// nodes it touches and no others, so a maintained run evaluates the rule again at
/// those nodes alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Maintenance {
    /// the predicates of the edges the rule reads at a focus node, `None` for any
    pub reads: Option<std::collections::BTreeSet<oxrdf::NamedNode>>,
    /// the predicates of the triples the rule infers, `None` for any
    pub writes: Option<std::collections::BTreeSet<oxrdf::NamedNode>>,
    /// whether a node gains no focus node status, condition or value it had when the
    /// data gains triples, so that the rule infers at least what it did before
    pub monotone: bool,
    /// whether the rule reads the class hierarchy (`rdfs:subClassOf`), through class
    /// targets or `sh:class` at the focus node
    pub classes: bool,
}

impl Maintenance {
    fn read(&mut self, p: &oxrdf::NamedNode) {
        if let Some(r) = &mut self.reads {
            r.insert(p.clone());
        }
    }

    fn write(&mut self, p: &oxrdf::NamedNode) {
        if let Some(w) = &mut self.writes {
            w.insert(p.clone());
        }
    }

    /// Whether the rule can infer `rdfs:subClassOf` triples, which change the class
    /// hierarchy that class targets and `sh:class` read at every node.
    pub fn writes_class_hierarchy(&self) -> bool {
        self.writes.as_ref().is_none_or(|w| {
            w.iter()
                .any(|p| p.as_ref() == oxrdf::vocab::rdfs::SUB_CLASS_OF)
        })
    }

    /// Whether a triple one rule infers can be an edge another rule reads.
    pub fn feeds(writes: &Maintenance, reads: &Maintenance) -> bool {
        match (&writes.writes, &reads.reads) {
            (Some(w), Some(r)) => w.iter().any(|p| r.contains(p)),
            (Some(w), None) => !w.is_empty(),
            (None, Some(r)) => !r.is_empty(),
            (None, None) => true,
        }
    }
}

/// The most nested shapes [`Rule::maintenance`] follows.
const MAX_MAINTENANCE_DEPTH: usize = 32;

impl Rule {
    /// Whether the rule's inferences can be maintained by evaluating it again at the
    /// nodes a change touches, and what it reads and writes. `Err` says why not: a
    /// target, condition, node expression or query that reads beyond the edges of the
    /// focus node, or that does not give the same result on every evaluation.
    ///
    /// The fragment is the triple rules whose node expressions are constants, the focus
    /// node, the values of a path of one step (a predicate, its inverse, an alternative
    /// of these or an optional one), and their unions, intersections, differences and
    /// filters by shapes that test the node alone, and the SPARQL rules whose `WHERE`
    /// clause is a basic graph pattern whose every triple pattern has `$this` as subject
    /// or object, with `FILTER` and `BIND` expressions that hold no `EXISTS`, no
    /// extension function and no function whose value changes between evaluations. A
    /// focus node's shape takes its targets from `sh:targetNode` with constants,
    /// `sh:targetClass` (or an implicit class target), `sh:targetSubjectsOf` and
    /// `sh:targetObjectsOf`, and each condition tests the focus node and the values of
    /// one-step paths with constraints that read nothing else.
    pub fn maintenance(&self, shapes: &Shapes) -> std::result::Result<Maintenance, String> {
        let mut m = Maintenance {
            reads: Some(Default::default()),
            writes: Some(Default::default()),
            monotone: true,
            classes: false,
        };
        let shape = &shapes.shapes[self.shape];
        if shape.deactivated_expr.is_some() {
            return Err("the shape of the rule is deactivated by a node expression".into());
        }
        if shape.targets.is_empty() {
            return Err("the shape of the rule has no target".into());
        }
        for t in &shape.targets {
            use crate::shapes::Target;
            match t {
                Target::Node(_) => {}
                Target::Class(_) => {
                    m.read(&oxrdf::vocab::rdf::TYPE.into_owned());
                    m.classes = true;
                }
                Target::SubjectsOf(p) | Target::ObjectsOf(p) => match shapes.term(*p) {
                    Term::NamedNode(n) => m.read(&n.clone()),
                    _ => return Err("a target predicate is not an IRI".into()),
                },
                Target::Expr(_) => return Err("a target is a node expression".into()),
                Target::Where(_) => return Err("a target is sh:targetWhere".into()),
            }
        }
        for &c in &self.conditions {
            let mut stack = Vec::new();
            focus_shape(shapes, c, &mut m, &mut stack)
                .map_err(|e| format!("the condition {}: {e}", shapes.shapes[c].node))?;
        }
        match &self.kind {
            RuleKind::Triple {
                subject,
                predicate,
                object,
            } => {
                for (what, e) in [
                    ("subject", subject),
                    ("predicate", predicate),
                    ("object", object),
                ] {
                    local_expr(shapes, *e, &mut m, 0).map_err(|err| format!("sh:{what}: {err}"))?;
                }
                match constant_iris(shapes, *predicate) {
                    Some(ps) => {
                        for p in ps {
                            m.write(&p);
                        }
                    }
                    None => m.writes = None,
                }
            }
            RuleKind::Sparql { query, .. } => {
                let Query::Construct {
                    template,
                    graph_templates,
                    dataset,
                    pattern,
                    ..
                } = query.as_ref()
                else {
                    return Err("the rule's query is not a CONSTRUCT query".into());
                };
                if dataset.is_some() {
                    return Err("the rule's query has a dataset clause".into());
                }
                if !graph_templates.is_empty() {
                    return Err("the rule's template has GRAPH blocks".into());
                }
                // the parser projects the WHERE clause on its variables
                let pattern = match pattern {
                    spargebra::algebra::GraphPattern::Project { inner, .. } => inner.as_ref(),
                    p => p,
                };
                local_where(pattern, &mut m)?;
                for t in template {
                    match &t.predicate {
                        spargebra::term::NamedNodePattern::NamedNode(n) => m.write(n),
                        spargebra::term::NamedNodePattern::Variable(_) => m.writes = None,
                    }
                    for tp in [&t.subject, &t.object] {
                        if matches!(tp, TermPattern::Triple(_)) {
                            return Err("the rule's template has a triple term".into());
                        }
                    }
                }
            }
        }
        Ok(m)
    }
}

/// The IRIs a node expression of constants evaluates to, or `None` when it is not one.
fn constant_iris(shapes: &Shapes, e: ExprId) -> Option<Vec<oxrdf::NamedNode>> {
    use crate::nodeexpr::Expr;
    let iri = |t: &crate::shapes::Tid| match shapes.term(*t) {
        Term::NamedNode(n) => Some(n.clone()),
        _ => None,
    };
    match &shapes.exprs[e] {
        Expr::Const(t) => Some(iri(t).into_iter().collect()),
        Expr::List(ts) => Some(ts.iter().filter_map(iri).collect()),
        Expr::Empty => Some(Vec::new()),
        _ => None,
    }
}

/// The predicates of a path of one step from the focus node, or `Err` for a longer
/// path.
fn one_step(p: &crate::path::PropertyPath, m: &mut Maintenance) -> std::result::Result<(), String> {
    use crate::path::PropertyPath as P;
    match p {
        P::Predicate(n) => {
            m.read(n);
            Ok(())
        }
        P::Inverse(i) => match i.as_ref() {
            P::Predicate(n) => {
                m.read(n);
                Ok(())
            }
            _ => Err(format!(
                "the path {p:?} reads beyond the edges of the focus node"
            )),
        },
        P::Alternative(ps) => ps.iter().try_for_each(|p| one_step(p, m)),
        P::ZeroOrOne(i) => one_step(i, m),
        _ => Err(format!(
            "the path {p:?} reads beyond the edges of the focus node"
        )),
    }
}

/// Check that a node expression of a triple rule reads only the edges of the focus node.
fn local_expr(
    shapes: &Shapes,
    e: ExprId,
    m: &mut Maintenance,
    depth: usize,
) -> std::result::Result<(), String> {
    use crate::nodeexpr::Expr;
    if depth > MAX_MAINTENANCE_DEPTH {
        return Err("the node expression is nested too deep".into());
    }
    match &shapes.exprs[e] {
        Expr::Const(_) | Expr::Empty | Expr::List(_) => Ok(()),
        Expr::Var(v) if v == "focusNode" => Ok(()),
        Expr::PathValues { path, focus: None } => one_step(path, m),
        Expr::Distinct(x) => local_expr(shapes, *x, m, depth + 1),
        Expr::Intersection(xs) | Expr::Concat(xs) => xs
            .iter()
            .try_for_each(|x| local_expr(shapes, *x, m, depth + 1)),
        Expr::Remove { nodes, remove } => {
            m.monotone = false;
            local_expr(shapes, *nodes, m, depth + 1)?;
            local_expr(shapes, *remove, m, depth + 1)
        }
        Expr::FilterShape { nodes, shape } => {
            local_expr(shapes, *nodes, m, depth + 1)?;
            term_shape(shapes, *shape, &mut Vec::new())
        }
        other => Err(format!(
            "the node expression {} is outside the maintained fragment ({})",
            shapes.expr_nodes[e],
            expr_kind(other)
        )),
    }
}

fn expr_kind(e: &crate::nodeexpr::Expr) -> &'static str {
    use crate::nodeexpr::Expr;
    match e {
        Expr::Var(_) => "a variable",
        Expr::PathValues { .. } => "the values of a path from another node",
        Expr::FlatMap { .. } => "a path from other nodes",
        Expr::Count(_) | Expr::Min(_) | Expr::Max(_) | Expr::Sum(_) => "an aggregate",
        Expr::SparqlFn { .. } | Expr::Select(_) | Expr::SparqlExpr(_) | Expr::SparqlCall { .. } => {
            "a SPARQL expression"
        }
        Expr::InstancesOf(_) | Expr::NodesMatching(_) => "a scan of the data graph",
        _ => "an expression that may read beyond the edges of the focus node",
    }
}

/// Enter shape `si` once along the current chain of references.
fn enter(stack: &mut Vec<ShapeId>, si: ShapeId) -> std::result::Result<(), String> {
    if stack.contains(&si) {
        return Err("the shapes refer to each other in a cycle".into());
    }
    if stack.len() >= MAX_MAINTENANCE_DEPTH {
        return Err("the shapes are nested too deep".into());
    }
    stack.push(si);
    Ok(())
}

/// Check that conformance to shape `si` at a node reads only the node's edges.
fn focus_shape(
    shapes: &Shapes,
    si: ShapeId,
    m: &mut Maintenance,
    stack: &mut Vec<ShapeId>,
) -> std::result::Result<(), String> {
    use crate::shapes::Constraint as C;
    enter(stack, si)?;
    let shape = &shapes.shapes[si];
    if shape.deactivated {
        stack.pop();
        return Ok(());
    }
    if shape.deactivated_expr.is_some() || shape.values.is_some() || shape.default_value.is_some() {
        return Err("a shape computes its values or its deactivation".into());
    }
    match &shape.path {
        None => {
            for c in &shape.constraints {
                match c {
                    c if term_constraint(c) => {}
                    C::Class(_) => {
                        m.read(&oxrdf::vocab::rdf::TYPE.into_owned());
                        m.classes = true;
                    }
                    C::Equals(p) | C::Disjoint(p) | C::LessThan(p) | C::LessThanOrEquals(p) => {
                        read_tid(shapes, *p, m)?;
                        m.monotone = false;
                    }
                    C::And(xs) | C::Or(xs) => {
                        for &x in xs {
                            focus_shape(shapes, x, m, stack)?;
                        }
                    }
                    C::Node(x) | C::Property(x) => focus_shape(shapes, *x, m, stack)?,
                    C::Not(x) => {
                        focus_shape(shapes, *x, m, stack)?;
                        m.monotone = false;
                    }
                    C::Xone(xs) => {
                        for &x in xs {
                            focus_shape(shapes, x, m, stack)?;
                        }
                        m.monotone = false;
                    }
                    C::Closed { .. } => {
                        m.reads = None;
                        m.monotone = false;
                    }
                    other => return Err(constraint_reason(other)),
                }
            }
        }
        Some(path) => {
            one_step(path, m)?;
            for c in &shape.constraints {
                match c {
                    C::MinCount(_) | C::HasValue(_) => {}
                    C::MaxCount(_) => m.monotone = false,
                    c if term_constraint(c) => m.monotone = false,
                    C::Equals(p) | C::Disjoint(p) | C::LessThan(p) | C::LessThanOrEquals(p) => {
                        read_tid(shapes, *p, m)?;
                        m.monotone = false;
                    }
                    C::Not(x) | C::Node(x) => {
                        term_shape(shapes, *x, stack)?;
                        m.monotone = false;
                    }
                    C::And(xs) | C::Or(xs) | C::Xone(xs) => {
                        for &x in xs {
                            term_shape(shapes, x, stack)?;
                        }
                        m.monotone = false;
                    }
                    other => return Err(constraint_reason(other)),
                }
            }
        }
    }
    stack.pop();
    Ok(())
}

/// Check that conformance to shape `si` at a node reads nothing but the node itself.
fn term_shape(
    shapes: &Shapes,
    si: ShapeId,
    stack: &mut Vec<ShapeId>,
) -> std::result::Result<(), String> {
    use crate::shapes::Constraint as C;
    enter(stack, si)?;
    let shape = &shapes.shapes[si];
    if shape.deactivated {
        stack.pop();
        return Ok(());
    }
    if shape.path.is_some()
        || shape.deactivated_expr.is_some()
        || shape.values.is_some()
        || shape.default_value.is_some()
    {
        return Err("a shape applied to the values of a path reads beyond them".into());
    }
    for c in &shape.constraints {
        match c {
            c if term_constraint(c) => {}
            C::Not(x) | C::Node(x) => term_shape(shapes, *x, stack)?,
            C::And(xs) | C::Or(xs) | C::Xone(xs) => {
                for &x in xs {
                    term_shape(shapes, x, stack)?;
                }
            }
            other => return Err(constraint_reason(other)),
        }
    }
    stack.pop();
    Ok(())
}

/// Whether a constraint of a node shape tests the node alone.
fn term_constraint(c: &crate::shapes::Constraint) -> bool {
    use crate::shapes::Constraint as C;
    matches!(
        c,
        C::Datatype(_)
            | C::NodeKind(_)
            | C::MinCount(_)
            | C::MaxCount(_)
            | C::MinExclusive(..)
            | C::MinInclusive(..)
            | C::MaxExclusive(..)
            | C::MaxInclusive(..)
            | C::MinLength(_)
            | C::MaxLength(_)
            | C::Pattern(_)
            | C::LanguageIn(_)
            | C::UniqueLang
            | C::HasValue(_)
            | C::In(_)
    )
}

fn read_tid(
    shapes: &Shapes,
    t: crate::shapes::Tid,
    m: &mut Maintenance,
) -> std::result::Result<(), String> {
    match shapes.term(t) {
        Term::NamedNode(n) => {
            m.read(&n.clone());
            Ok(())
        }
        other => Err(format!("{other} is not a predicate")),
    }
}

fn constraint_reason(c: &crate::shapes::Constraint) -> String {
    format!(
        "the constraint component {} reads beyond the edges of the focus node",
        c.component()
    )
}

/// Check that a rule's `WHERE` clause is a basic graph pattern anchored at `$this`, with
/// filters and bindings that read nothing else.
fn local_where(
    p: &spargebra::algebra::GraphPattern,
    m: &mut Maintenance,
) -> std::result::Result<(), String> {
    use spargebra::algebra::GraphPattern as G;
    match p {
        G::Bgp { patterns } => {
            // a property function computes its answers from triples beyond the edges of
            // the focus node, such as the cells of a list
            if !crate::memo::bgp_is_plain(patterns) {
                return Err(
                    "the rule's query calls a property function, which reads beyond the edges \
                     of the focus node"
                        .into(),
                );
            }
            for tp in patterns {
                let this =
                    |t: &TermPattern| matches!(t, TermPattern::Variable(v) if v.as_str() == "this");
                if !this(&tp.subject) && !this(&tp.object) {
                    return Err(format!(
                        "the triple pattern {tp} does not have $this as its subject or object"
                    ));
                }
                if matches!(tp.subject, TermPattern::Triple(_))
                    || matches!(tp.object, TermPattern::Triple(_))
                {
                    return Err("the rule's query matches triple terms".into());
                }
                match &tp.predicate {
                    spargebra::term::NamedNodePattern::NamedNode(n) => m.read(n),
                    spargebra::term::NamedNodePattern::Variable(_) => m.reads = None,
                }
            }
            Ok(())
        }
        G::Join { left, right } => {
            local_where(left, m)?;
            local_where(right, m)
        }
        G::Filter { expr, inner } => {
            local_expression(expr)?;
            local_where(inner, m)
        }
        G::Extend {
            inner, expression, ..
        } => {
            local_expression(expression)?;
            local_where(inner, m)
        }
        other => Err(format!(
            "the rule's query is not a basic graph pattern with filters and bindings ({})",
            pattern_kind(other)
        )),
    }
}

fn pattern_kind(p: &spargebra::algebra::GraphPattern) -> &'static str {
    use spargebra::algebra::GraphPattern as G;
    match p {
        G::Path { .. } => "a property path",
        G::LeftJoin { .. } => "OPTIONAL",
        G::Union { .. } => "UNION",
        G::Graph { .. } => "GRAPH",
        G::Minus { .. } | G::AntiJoin { .. } => "MINUS",
        G::Values { .. } => "VALUES",
        G::Group { .. } => "an aggregate",
        G::Service { .. } => "SERVICE",
        G::Project { .. } | G::Distinct { .. } | G::Reduced { .. } | G::Slice { .. } => {
            "a subquery"
        }
        G::OrderBy { .. } => "ORDER BY",
        _ => "an operator outside the fragment",
    }
}

/// Check that an expression reads only its solution and gives the same value on every
/// evaluation.
fn local_expression(e: &spargebra::algebra::Expression) -> std::result::Result<(), String> {
    use spargebra::algebra::{Expression as E, Function as F};
    match e {
        E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => Ok(()),
        E::Exists(_) => Err("the rule's query has EXISTS or NOT EXISTS".into()),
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
            local_expression(a)?;
            local_expression(b)
        }
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => local_expression(a),
        E::In(a, bs) => {
            local_expression(a)?;
            bs.iter().try_for_each(local_expression)
        }
        E::If(a, b, c) => {
            local_expression(a)?;
            local_expression(b)?;
            local_expression(c)
        }
        E::Coalesce(xs) => xs.iter().try_for_each(local_expression),
        E::FunctionCall(f, args) => {
            match f {
                F::BNode | F::Rand | F::Now | F::Uuid | F::StrUuid => {
                    return Err(format!(
                        "the rule's query calls {f}, whose value changes between evaluations"
                    ));
                }
                F::Custom(n) => {
                    return Err(format!("the rule's query calls the extension function {n}"));
                }
                _ => {}
            }
            args.iter().try_for_each(local_expression)
        }
    }
}

/// A node a rule inferred.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    /// a term of the store
    Id(Id),
    /// a term the rule computed, which the store does not have
    Term(Term),
    /// a blank node of a CONSTRUCT template, named by the template's label and the
    /// solution's values of the query's variables, `None` where one is unbound: the same
    /// solution gives the same node, so that a rule with blank nodes reaches a fixed point
    Blank {
        label: String,
        solution: Vec<Option<Node>>,
    },
}

/// The data graph rules read: a snapshot and the graphs that make up the data graph.
pub struct RuleData {
    data: DataGraph,
    ids: Vec<Id>,
    opts: ValidateOptions,
    /// the CONSTRUCT queries run so far, which name the new blank nodes of each apart
    executions: std::sync::atomic::AtomicU64,
}

impl RuleData {
    /// The data graph of `snap` for the rules of `shapes`: the graph `data_graph` (see
    /// [`ValidateOptions::data_graph`]) with the graphs `extra`. Validation of the
    /// conditions runs on the caller's thread.
    pub fn new(
        snap: Arc<Snapshot>,
        shapes: &Shapes,
        data_graph: Option<&str>,
        extra: &[String],
        opts: &ValidateOptions,
    ) -> Result<RuleData> {
        let (data, ids) = DataGraph::new(snap, data_graph, extra, &[], shapes)?;
        let opts = ValidateOptions {
            parallel: false,
            ..opts.clone()
        };
        Ok(RuleData {
            data,
            ids,
            opts,
            executions: Default::default(),
        })
    }

    fn node(&self, id: Id) -> Result<Node> {
        if id.tag() == sparkles_core::id::Tag::Local {
            match self.data.term(id) {
                Some(t) => Ok(Node::Term(t)),
                None => bail!("cannot decode id {id:?}"),
            }
        } else {
            Ok(Node::Id(id))
        }
    }

    fn term_of(&self, id: Id) -> Result<Term> {
        self.data
            .term(id)
            .ok_or_else(|| anyhow!("cannot decode id {id:?}"))
    }
}

/// A reusable rule evaluation session over a [`RuleData`] snapshot, sharing compiled
/// paths, path suffix caches, and condition conformance memoization across all rules
/// evaluated in one round.
pub struct RuleSession<'a> {
    data: &'a RuleData,
    engine: Engine<'a>,
}

impl RuleSession<'_> {
    /// Evaluate `rule` over the session's data graph and pass each triple it infers to
    /// `emit`. Focus-separable SPARQL rules execute in bounded `$this` batches; all other
    /// rules fall back cleanly to per-focus execution.
    pub fn run(&self, rule: &Rule, emit: &mut dyn FnMut([Node; 3]) -> Result<()>) -> Result<()> {
        self.run_inner(rule, true, &mut |_, t| emit(t))
    }

    /// [`RuleSession::run`], passing each triple with the focus node that inferred it.
    /// The triples of one focus node are what the rule infers from the edges of that
    /// node when the rule is maintainable ([`Rule::maintenance`]).
    pub fn run_focused(
        &self,
        rule: &Rule,
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        self.run_inner(rule, true, emit)
    }

    /// Evaluate `rule` at those of the nodes `candidates` that are its focus nodes: the
    /// targets of its shape that conform to its conditions. Each triple is passed with
    /// the focus node that inferred it. Candidates that are not focus nodes infer
    /// nothing.
    pub fn run_at(
        &self,
        rule: &Rule,
        candidates: &[Id],
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let mut cx = Cx::default();
        for (i, &f) in candidates.iter().enumerate() {
            if i % 64 == 0 {
                self.engine.check_limits()?;
            }
            if !self.engine.is_target(rule.shape, f)? {
                continue;
            }
            if !self.eligible(rule, f, &mut cx)? {
                continue;
            }
            match &rule.kind {
                RuleKind::Triple {
                    subject,
                    predicate,
                    object,
                } => self.triple_at(f, [*subject, *predicate, *object], &mut cx, emit)?,
                RuleKind::Sparql { query, .. } => {
                    self.data
                        .construct(&self.engine, query, f, &mut |t| emit(f, t))?
                }
            }
        }
        Ok(())
    }

    /// Whether the focus node `f` conforms to every condition of `rule`.
    fn eligible(&self, rule: &Rule, f: Id, cx: &mut Cx) -> Result<bool> {
        for &c in &rule.conditions {
            if !self.engine.conforms(c, f, cx)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn run_per_focus(
        &self,
        rule: &Rule,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        self.run_inner(rule, false, &mut |_, t| emit(t))
    }

    fn run_inner(
        &self,
        rule: &Rule,
        allow_batch: bool,
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let mut cx = Cx::default();
        let focus = self.engine.focus_nodes(rule.shape)?;
        match &rule.kind {
            RuleKind::Triple {
                subject,
                predicate,
                object,
            } => {
                for (i, f) in focus.into_iter().enumerate() {
                    if i % 64 == 0 {
                        self.engine.check_limits()?;
                    }
                    if !self.eligible(rule, f, &mut cx)? {
                        continue;
                    }
                    self.triple_at(f, [*subject, *predicate, *object], &mut cx, emit)?;
                }
            }
            RuleKind::Sparql { query, .. } => {
                // Evaluate per-focus `sh:condition` filters before any batched execution.
                let mut eligible = Vec::new();
                for (i, f) in focus.into_iter().enumerate() {
                    if i % 64 == 0 {
                        self.engine.check_limits()?;
                    }
                    if self.eligible(rule, f, &mut cx)? {
                        eligible.push(f);
                    }
                }
                if eligible.is_empty() {
                    return Ok(());
                }
                if allow_batch
                    && eligible.len() >= 2
                    && crate::sparql::prepare_batched_construct(query).is_some()
                    && self.engine.sparql_batch_chunk().is_some()
                {
                    eligible.sort_unstable();
                    eligible.dedup();
                    self.data
                        .construct_batch(&self.engine, query, &eligible, emit)?;
                } else {
                    for (i, f) in eligible.into_iter().enumerate() {
                        if i % 64 == 0 {
                            self.engine.check_limits()?;
                        }
                        self.data
                            .construct(&self.engine, query, f, &mut |t| emit(f, t))?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The triples a triple rule with the node expressions `[subject, predicate, object]`
    /// infers at the focus node `f`.
    fn triple_at(
        &self,
        f: Id,
        [subject, predicate, object]: [ExprId; 3],
        cx: &mut Cx,
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let scope = Scope::default();
        let os = self.engine.eval(object, f, &scope, cx)?;
        if os.is_empty() {
            return Ok(());
        }
        // the subjects that are not literals and the predicates that are IRIs, each
        // once, so that every combination is a new triple
        let mut ss = self.engine.eval(subject, f, &scope, cx)?;
        ss.sort_unstable();
        ss.dedup();
        let mut keep = Vec::with_capacity(ss.len());
        for s in ss {
            if !matches!(self.data.term_of(s)?, Term::Literal(_)) {
                keep.push(s);
            }
        }
        let ss = keep;
        let mut ps = self.engine.eval(predicate, f, &scope, cx)?;
        ps.sort_unstable();
        ps.dedup();
        let mut keep = Vec::with_capacity(ps.len());
        for p in ps {
            if matches!(self.data.term_of(p)?, Term::NamedNode(_)) {
                keep.push(p);
            }
        }
        let ps = keep;
        let mut os = os;
        os.sort_unstable();
        os.dedup();
        let mut n = 0u32;
        for s in &ss {
            for p in &ps {
                for o in &os {
                    n = n.wrapping_add(1);
                    if n.is_multiple_of(4096) {
                        self.engine.check_limits()?;
                    }
                    emit(
                        f,
                        [
                            self.data.node(*s)?,
                            self.data.node(*p)?,
                            self.data.node(*o)?,
                        ],
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl RuleData {
    /// Start a reusable evaluation session over this snapshot for `shapes`.
    pub fn session<'a>(&'a self, shapes: &'a Shapes) -> Result<RuleSession<'a>> {
        let engine = Engine::new(shapes, &self.data, self.ids.clone(), &self.opts)?;
        Ok(RuleSession { data: self, engine })
    }

    /// Evaluate `rule` over the data graph and pass each triple it infers to `emit`. A
    /// triple rule passes each triple once per focus node, a SPARQL rule once per solution
    /// and template triple, and the caller removes the duplicates, within its budget.
    pub fn run(
        &self,
        shapes: &Shapes,
        rule: &Rule,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        self.session(shapes)?.run(rule, emit)
    }

    /// Evaluate a focus-separable CONSTRUCT rule in bounded sorted-`Id` chunks, falling
    /// back to per-focus [`Self::construct`] from any chunk that hits a recoverable query
    /// budget.
    fn construct_batch(
        &self,
        engine: &Engine<'_>,
        query: &Query,
        sorted_focus: &[Id],
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let Query::Construct { template, .. } = query else {
            bail!("not a CONSTRUCT query");
        };
        let outcome =
            engine.run_construct_batch(query, sorted_focus, |table, ctx, local_map| {
                self.emit_construct_table_batch(engine, template, table, ctx, local_map, emit)
            })?;
        if let crate::sparql::ConstructBatchOutcome::FallbackFrom(start) = outcome {
            for (i, &f) in sorted_focus[start..].iter().enumerate() {
                if i % 64 == 0 {
                    engine.check_limits()?;
                }
                self.construct(engine, query, f, &mut |t| emit(f, t))?;
            }
        }
        Ok(())
    }

    fn emit_construct_table_batch(
        &self,
        engine: &Engine<'_>,
        template: &[spargebra::term::TriplePattern],
        table: &sparkles_core::sparql::table::Table,
        ctx: &sparkles_core::sparql::Ctx,
        local_map: Option<&rustc_hash::FxHashMap<Id, Id>>,
        emit: &mut dyn FnMut(Id, [Node; 3]) -> Result<()>,
    ) -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        let c_this = table
            .col_of(ctx.var("this"))
            .ok_or_else(|| anyhow!("batched SHACL-AF rule result missing $this column"))?;
        let exec = self
            .executions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Every named variable other than `$this`, sorted by name, matching per-focus
        // `table_vars` where `$this` is substituted out and prepended at `solution[0]`.
        let other_vars: Vec<(String, usize)> = table_vars(table, ctx)
            .into_iter()
            .filter(|(n, _)| n != "this")
            .collect();
        for row in 0..table.len() {
            if row % 4096 == 4095 {
                engine.check_limits()?;
            }
            let raw_this = table.get(row, c_this);
            if raw_this.is_undef() {
                bail!("batched SHACL-AF rule result had unbound $this");
            }
            let focus = local_map
                .and_then(|m| m.get(&raw_this).copied())
                .unwrap_or(raw_this);
            let focus_node = self.node(focus)?;
            let tag = format!("e{exec}f{}", focus.0);
            let value = |name: &str| -> Result<Option<Node>> {
                if name == "this" {
                    return Ok(Some(focus_node.clone()));
                }
                let Some(&(_, col)) = other_vars.iter().find(|(n, _)| n == name) else {
                    return Ok(None);
                };
                match Engine::fresh_result_term(ctx, table.get(row, col), &tag)? {
                    Some(t) => Ok(Some(self.node(self.data.resolve_shared(&t, true))?)),
                    None => Ok(None),
                }
            };
            let mut solution: Option<Vec<Option<Node>>> = None;
            let mut node = |tp: &TermPattern| -> Result<Option<Node>> {
                Ok(match tp {
                    TermPattern::Variable(v) => value(v.as_str())?,
                    TermPattern::NamedNode(n) => Some(
                        self.node(self.data.resolve_shared(&Term::NamedNode(n.clone()), true))?,
                    ),
                    TermPattern::Literal(l) => {
                        Some(self.node(self.data.resolve_shared(&Term::Literal(l.clone()), true))?)
                    }
                    TermPattern::BlankNode(b) => {
                        if solution.is_none() {
                            let mut s = Vec::with_capacity(1 + other_vars.len());
                            s.push(Some(focus_node.clone()));
                            for (n, _) in &other_vars {
                                s.push(value(n)?);
                            }
                            solution = Some(s);
                        }
                        Some(Node::Blank {
                            label: b.as_str().to_string(),
                            solution: solution.clone().unwrap_or_default(),
                        })
                    }
                    TermPattern::Triple(_) => bail!("triple terms in a rule's template"),
                })
            };
            for t in template {
                let Some(s) = node(&t.subject)? else { continue };
                let p = match &t.predicate {
                    spargebra::term::NamedNodePattern::NamedNode(n) => {
                        node(&TermPattern::NamedNode(n.clone()))?
                    }
                    spargebra::term::NamedNodePattern::Variable(v) => {
                        node(&TermPattern::Variable(v.clone()))?
                    }
                };
                let Some(p) = p else { continue };
                let Some(o) = node(&t.object)? else { continue };
                if !self.valid_subject(&s)? || !self.valid_predicate(&p)? {
                    continue;
                }
                emit(focus, [s, p, o])?;
            }
        }
        Ok(())
    }

    /// The triples of a CONSTRUCT query with `$this` pre-bound to `focus`.
    fn construct(
        &self,
        engine: &Engine<'_>,
        query: &Query,
        focus: Id,
        emit: &mut dyn FnMut([Node; 3]) -> Result<()>,
    ) -> Result<()> {
        let Query::Construct { template, .. } = query else {
            bail!("not a CONSTRUCT query");
        };
        let this = self.term_of(focus)?;
        let (table, ctx) = engine.run_query(query, &[("this", this)])?;
        let exec = self
            .executions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // a blank node the query made is new in each execution: its label is kept apart
        // from those of the other executions of the rule
        let tag = format!("e{exec}");
        // a blank node is named by every variable of the solution (with `$this` always
        // placed first at `solution[0]`), so that solutions differing only in a variable
        // the template does not use still differ and batched/per-focus keys match exactly
        let all: Vec<(String, usize)> = table_vars(&table, &ctx)
            .into_iter()
            .filter(|(n, _)| n != "this")
            .collect();
        let focus_node = self.node(focus)?;
        for row in 0..table.len() {
            if row % 4096 == 4095 {
                engine.check_limits()?;
            }
            let value = |name: &str| -> Result<Option<Node>> {
                if name == "this" {
                    return Ok(Some(focus_node.clone()));
                }
                let Some(&(_, col)) = all.iter().find(|(n, _)| n == name) else {
                    return Ok(None);
                };
                match Engine::fresh_result_term(&ctx, table.get(row, col), &tag)? {
                    Some(t) => Ok(Some(self.node(self.data.resolve_shared(&t, true))?)),
                    None => Ok(None),
                }
            };
            let mut solution: Option<Vec<Option<Node>>> = None;
            let mut node = |tp: &TermPattern| -> Result<Option<Node>> {
                Ok(match tp {
                    TermPattern::Variable(v) => value(v.as_str())?,
                    TermPattern::NamedNode(n) => Some(
                        self.node(self.data.resolve_shared(&Term::NamedNode(n.clone()), true))?,
                    ),
                    TermPattern::Literal(l) => {
                        Some(self.node(self.data.resolve_shared(&Term::Literal(l.clone()), true))?)
                    }
                    TermPattern::BlankNode(b) => {
                        if solution.is_none() {
                            let mut s = vec![Some(focus_node.clone())];
                            for (n, _) in &all {
                                s.push(value(n)?);
                            }
                            solution = Some(s);
                        }
                        Some(Node::Blank {
                            label: b.as_str().to_string(),
                            solution: solution.clone().unwrap_or_default(),
                        })
                    }
                    TermPattern::Triple(_) => bail!("triple terms in a rule's template"),
                })
            };
            for t in template {
                let Some(s) = node(&t.subject)? else { continue };
                let p = match &t.predicate {
                    spargebra::term::NamedNodePattern::NamedNode(n) => {
                        node(&TermPattern::NamedNode(n.clone()))?
                    }
                    spargebra::term::NamedNodePattern::Variable(v) => {
                        node(&TermPattern::Variable(v.clone()))?
                    }
                };
                let Some(p) = p else { continue };
                let Some(o) = node(&t.object)? else { continue };
                if !self.valid_subject(&s)? || !self.valid_predicate(&p)? {
                    continue;
                }
                emit([s, p, o])?;
            }
        }
        Ok(())
    }

    fn valid_subject(&self, n: &Node) -> Result<bool> {
        Ok(match n {
            Node::Id(id) => !matches!(self.term_of(*id)?, Term::Literal(_)),
            Node::Term(t) => !matches!(t, Term::Literal(_)),
            Node::Blank { .. } => true,
        })
    }

    fn valid_predicate(&self, n: &Node) -> Result<bool> {
        Ok(match n {
            Node::Id(id) => matches!(self.term_of(*id)?, Term::NamedNode(_)),
            Node::Term(t) => matches!(t, Term::NamedNode(_)),
            Node::Blank { .. } => false,
        })
    }
}

/// The variables of a query's result table that the query names, with their columns,
/// sorted by name. The engine's own variables start with a space.
fn table_vars(
    table: &sparkles_core::sparql::table::Table,
    ctx: &sparkles_core::sparql::Ctx,
) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = (0..table.width())
        .map(|c| (ctx.var_name(table.vars[c]), c))
        .filter(|(n, _)| !n.starts_with(' ') && !n.is_empty())
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use crate::vocab::SH_NS;
    use rustc_hash::FxHashSet;
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn load_ttl(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store
    }

    fn collect_rule(
        session: &RuleSession<'_>,
        rule: &Rule,
        per_focus: bool,
    ) -> FxHashSet<[Node; 3]> {
        let mut out = FxHashSet::default();
        let mut emit = |triple: [Node; 3]| {
            out.insert(triple);
            Ok(())
        };
        if per_focus {
            session.run_per_focus(rule, &mut emit).unwrap();
        } else {
            session.run(rule, &mut emit).unwrap();
        }
        out
    }

    #[test]
    fn focus_separable_sparql_rule_batches_with_conditions_and_fresh_blanks_per_focus() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..80 {
            writeln!(ttl, "ex:p{i} a ex:Person ; ex:city \"Paris\" .").unwrap();
            if i % 2 == 0 {
                writeln!(ttl, "ex:p{i} ex:active true .").unwrap();
            }
            if i % 4 == 0 {
                writeln!(ttl, "ex:p{i} ex:nick \"nick_{i}\" .").unwrap();
            }
            if i % 8 == 0 {
                writeln!(ttl, "ex:p{i} ex:city \"Lyon\" .").unwrap();
            }
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:ActiveCond a sh:NodeShape ;
                     sh:property [ sh:path ex:active ; sh:hasValue true ] .
                 ex:PersonShape a sh:NodeShape ;
                     sh:targetClass ex:Person ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:condition ex:ActiveCond ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{
                                 $this ex:address _:addr .
                                 _:addr ex:city ?c .
                                 _:addr ex:label ?lbl .
                             }}
                             WHERE {{
                                 $this ex:city ?c .
                                 OPTIONAL {{ $this ex:nick ?n }}
                                 BIND(COALESCE(?n, ?c) AS ?lbl)
                                 FILTER NOT EXISTS {{ $this ex:blocked true }}
                             }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [rule] = shapes.rules().unwrap() else {
            panic!("expected one rule");
        };
        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();

        crate::sparql::take_embedded_plans();
        let batched = collect_rule(&session, rule, false);
        let batched_plans = crate::sparql::take_embedded_plans();
        assert_eq!(
            batched_plans, 1,
            "focus-separable SPARQL rule should compile once across all 40 eligible focuses"
        );

        crate::sparql::take_embedded_plans();
        let scalar = collect_rule(&session, rule, true);
        let scalar_plans = crate::sparql::take_embedded_plans();
        assert_eq!(scalar_plans, 40, "40 of 80 persons pass sh:condition");

        assert_eq!(batched, scalar);

        // Verify distinct focus nodes sharing identical ?c ("Paris") and ?lbl ("Paris")
        // receive DISTINCT Node::Blank identities (never merged across focuses).
        let addr_pred = Node::Term(Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/address",
        )));
        let addr_blanks: FxHashSet<&Node> = batched
            .iter()
            .filter(|t| t[1] == addr_pred)
            .map(|t| &t[2])
            .collect();
        // 40 active focuses * 1 "Paris" + 10 focuses (i % 8 == 0) * 1 "Lyon" = 50 distinct blanks.
        assert_eq!(addr_blanks.len(), 50);
    }

    #[test]
    fn non_separable_sparql_rules_fall_back_to_per_focus_execution() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..20 {
            writeln!(ttl, "ex:n{i} a ex:Item ; ex:score {} , {} .", i, i + 100).unwrap();
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let queries = [
            // ORDER BY + LIMIT
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:top ?s } WHERE { $this ex:score ?s } ORDER BY DESC(?s) LIMIT 1",
            // GROUP BY / aggregate
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:cnt ?c } WHERE { SELECT $this (COUNT(?s) AS ?c) WHERE { $this ex:score ?s } GROUP BY $this }",
            // Subquery
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:sub ?s } WHERE { { SELECT $this ?s WHERE { $this ex:score ?s } } }",
            // Volatile function BNODE()
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:gen ?b } WHERE { $this ex:score ?s . BIND(BNODE() AS ?b) }",
            // Volatile function RAND()
            "PREFIX ex: <http://ex.org/> CONSTRUCT { $this ex:r ?r } WHERE { $this ex:score ?s . BIND(RAND() AS ?r) FILTER(?r >= 0) }",
        ];

        for (qi, q_text) in queries.iter().enumerate() {
            let shapes = Shapes::parse(
                &format!(
                    "@prefix sh: <{SH_NS}> .
                     @prefix ex: <http://ex.org/> .
                     ex:S a sh:NodeShape ;
                         sh:targetClass ex:Item ;
                         sh:rule [ a sh:SPARQLRule ; sh:construct '''{q_text}''' ] ."
                ),
                RdfFormat::Turtle,
                None,
            )
            .unwrap();
            let [rule] = shapes.rules().unwrap() else {
                panic!("expected one rule");
            };
            let RuleKind::Sparql { query, .. } = &rule.kind else {
                panic!("expected SPARQL rule");
            };
            assert!(
                crate::sparql::prepare_batched_construct(query).is_none(),
                "query #{qi} must not be classified as focus-separable: {q_text}"
            );

            let rd = RuleData::new(
                snap.clone(),
                &shapes,
                None,
                &[],
                &ValidateOptions::default(),
            )
            .unwrap();
            let session = rd.session(&shapes).unwrap();
            crate::sparql::take_embedded_plans();
            let actual = collect_rule(&session, rule, false);
            let plans = crate::sparql::take_embedded_plans();
            assert_eq!(plans, 20, "query #{qi} must run per-focus (20 plans)");
            // Deterministic non-separable queries (0, 1, 2) must match run_per_focus exactly.
            if qi <= 2 {
                let expected = collect_rule(&session, rule, true);
                assert_eq!(actual, expected, "query #{qi} output mismatch");
            } else {
                assert!(!actual.is_empty());
            }
        }
    }

    #[test]
    fn local_focus_zero_length_path_and_empty_where_batch_match_per_focus() {
        let store = load_ttl(
            "@prefix ex: <http://ex.org/> .
             ex:stored1 ex:p ex:mid .
             ex:mid ex:p ex:end .
             ex:stored2 a ex:Thing .",
        );
        let snap = store.snapshot();

        // Includes ex:ghost1 and ex:ghost2 which are NOT in the store (Tag::Local).
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetNode ex:stored1 , ex:stored2 , ex:ghost1 , ex:ghost2 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 1 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:marked \"yes\" }}
                             WHERE {{ }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 2 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:stepReach ?x }}
                             WHERE {{ $this ex:p/ex:p* ?x }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 3 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:reach ?x . $this ex:tag _:t . _:t ex:of ?x }}
                             WHERE {{ $this ex:p* ?x }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let rules = shapes.rules().unwrap();
        assert_eq!(rules.len(), 3);

        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();
        let expected_plans = [1usize, 1usize, 4usize];
        for (idx, (rule, want_plans)) in rules.iter().zip(expected_plans).enumerate() {
            crate::sparql::take_embedded_plans();
            let batched = collect_rule(&session, rule, false);
            assert_eq!(
                crate::sparql::take_embedded_plans(),
                want_plans,
                "rule #{idx} unexpected plan count"
            );
            let scalar = collect_rule(&session, rule, true);
            assert_eq!(
                batched, scalar,
                "rule #{idx} mismatch on local/path/empty focus"
            );
        }
    }

    #[test]
    fn nullable_positive_bounded_range_on_absent_focus_falls_back_and_matches_per_focus() {
        let store = load_ttl(
            "@prefix ex: <http://ex.org/> .
             ex:s1 ex:p ex:m1 .
             ex:m1 ex:p ex:m2 .
             ex:s2 ex:q ex:m3 .",
        );
        let snap = store.snapshot();

        // Includes absent focus nodes ex:ghost1, ex:ghost2 on both sides of a nullable
        // positive bounded range `((ex:p?){1}|ex:q)` plus a non-nullable positive range
        // `(ex:p{1,2})` which should still batch in 1 plan.
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetNode ex:s1 , ex:s2 , ex:ghost1 , ex:ghost2 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 1 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:fwd ?x }}
                             WHERE {{ $this ((ex:p?){{1}}|ex:q) ?x }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 2 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:rev ?x }}
                             WHERE {{ ?x ((ex:p?){{1}}|ex:q) $this }}
                         ''' ;
                     ] ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:order 3 ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:pos ?x }}
                             WHERE {{ $this ex:p{{1,2}} ?x }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let rules = shapes.rules().unwrap();
        assert_eq!(rules.len(), 3);

        let rd = RuleData::new(snap, &shapes, None, &[], &ValidateOptions::default()).unwrap();
        let session = rd.session(&shapes).unwrap();
        let expected_plans = [4usize, 4usize, 1usize];
        for (idx, (rule, want_plans)) in rules.iter().zip(expected_plans).enumerate() {
            crate::sparql::take_embedded_plans();
            let actual = collect_rule(&session, rule, false);
            assert_eq!(
                crate::sparql::take_embedded_plans(),
                want_plans,
                "rule #{idx} unexpected plan count"
            );
            let scalar = collect_rule(&session, rule, true);
            assert_eq!(actual, scalar, "rule #{idx} scalar-vs-batched mismatch");
        }
    }

    #[test]
    fn construct_batch_falls_back_cleanly_on_later_chunk_parent_refusal_without_leaking() {
        // With query_memory = 512 KiB, chunk_size = 512.
        // Chunk 0 (512 focuses `a000..a511`, 1 row each) succeeds in batched mode.
        // Chunk 1 (32 focuses `z000..z031`, 500 rows each = 16,000 rows) fits within
        // `query_memory` when parent is unbounded, but exceeds `tight_limit`, forcing
        // later-chunk fallback after releasing 100% of batch parent reservations.
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..512 {
            writeln!(
                ttl,
                "ex:a{i:03} a ex:Item , ex:Chunk0 ; ex:v \"small_{i}\" ."
            )
            .unwrap();
        }
        for i in 0..32 {
            writeln!(ttl, "ex:z{i:03} a ex:Item .").unwrap();
            for j in 0..500 {
                writeln!(ttl, "ex:z{i:03} ex:v \"big_{i}_{j}\" .").unwrap();
            }
        }
        let store = load_ttl(&ttl);
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetClass ex:Item ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:copy ?v }}
                             WHERE {{ $this ex:v ?v }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [rule] = shapes.rules().unwrap() else {
            panic!("expected one rule");
        };

        let make_parent = |limit: u64| {
            let live = Arc::new(AtomicU64::new(0));
            let peak = Arc::new(AtomicU64::new(0));
            let refusals = Arc::new(AtomicU64::new(0));
            let live_after_refusal = Arc::new(AtomicU64::new(u64::MAX));
            let live_r = Arc::clone(&live);
            let peak_r = Arc::clone(&peak);
            let refusals_r = Arc::clone(&refusals);
            let first_after_r = Arc::clone(&live_after_refusal);
            let live_f = Arc::clone(&live);
            let domain = sparkles_budget::MemoryDomain::new();
            let handle = domain.parent(
                move |bytes| {
                    let had_refusal = refusals_r.load(Ordering::Relaxed) > 0;
                    let mut cur = live_r.load(Ordering::Relaxed);
                    loop {
                        let next = cur
                            .checked_add(bytes)
                            .ok_or(sparkles_budget::ParentRefused::Overflow)?;
                        if next > limit {
                            refusals_r.fetch_add(1, Ordering::Relaxed);
                            first_after_r.store(u64::MAX, Ordering::Relaxed);
                            return Err(sparkles_budget::ParentRefused::Limit {
                                limit,
                                requested: bytes,
                                scope: sparkles_budget::Scope::Work,
                            });
                        }
                        match live_r.compare_exchange_weak(
                            cur,
                            next,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        ) {
                            Ok(_) => {
                                if had_refusal {
                                    let _ = first_after_r.compare_exchange(
                                        u64::MAX,
                                        cur,
                                        Ordering::Relaxed,
                                        Ordering::Relaxed,
                                    );
                                }
                                peak_r.fetch_max(next, Ordering::Relaxed);
                                return Ok(());
                            }
                            Err(actual) => cur = actual,
                        }
                    }
                },
                move |bytes| {
                    live_f.fetch_sub(bytes, Ordering::Relaxed);
                },
            );
            (handle, live, peak, refusals, live_after_refusal)
        };

        let query_mem = Some(512 * 1024u64);
        // 1. Measure single-focus scalar peak, chunk-0 peak, and full batched peak.
        let (p_scalar, _, scalar_peak, _, _) = make_parent(u64::MAX);
        let rd_scalar = RuleData::new(
            snap.clone(),
            &shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_scalar),
                ..Default::default()
            },
        )
        .unwrap();
        let expected = collect_rule(&rd_scalar.session(&shapes).unwrap(), rule, true);
        assert_eq!(expected.len(), 512 + 32 * 500);

        let c0_shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 ex:S0 a sh:NodeShape ;
                     sh:targetClass ex:Chunk0 ;
                     sh:rule [
                         a sh:SPARQLRule ;
                         sh:construct '''
                             PREFIX ex: <http://ex.org/>
                             CONSTRUCT {{ $this ex:copy ?v }}
                             WHERE {{ $this ex:v ?v }}
                         ''' ;
                     ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let [c0_rule] = c0_shapes.rules().unwrap() else {
            panic!("expected one rule");
        };
        let (p_c0, _, c0_peak, _, _) = make_parent(u64::MAX);
        let rd_c0 = RuleData::new(
            snap.clone(),
            &c0_shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_c0),
                ..Default::default()
            },
        )
        .unwrap();
        let _ = collect_rule(&rd_c0.session(&c0_shapes).unwrap(), c0_rule, false);

        let (p_full, _, full_peak, _, _) = make_parent(u64::MAX);
        let rd_full = RuleData::new(
            snap.clone(),
            &shapes,
            None,
            &[],
            &ValidateOptions {
                query_memory: query_mem,
                query_memory_parent: Some(p_full),
                ..Default::default()
            },
        )
        .unwrap();
        let _ = collect_rule(&rd_full.session(&shapes).unwrap(), rule, false);

        let min_ok = scalar_peak
            .load(Ordering::Relaxed)
            .max(c0_peak.load(Ordering::Relaxed));
        let full_p = full_peak.load(Ordering::Relaxed);
        assert!(
            full_p > min_ok + 4096,
            "expected chunk-1 batched peak ({full_p}) > chunk-0/scalar peak ({min_ok})"
        );
        let tight_limit = min_ok + (full_p - min_ok) / 3;

        // 2. Run under tight_limit: chunk 0 succeeds in batched mode, chunk 1 hits parent
        //    refusal, batch context releases all parent reservations, and only chunk 1
        //    retries in scalar mode without re-emitting chunk 0.
        let (parent, live, peak, refusals, live_after_refusal) = make_parent(tight_limit);
        let opts = ValidateOptions {
            query_memory: query_mem,
            query_memory_parent: Some(parent),
            ..Default::default()
        };
        let rd = RuleData::new(snap.clone(), &shapes, None, &[], &opts).unwrap();
        let session = rd.session(&shapes).unwrap();
        crate::sparql::take_embedded_plans();
        let mut emitted_vec: Vec<[Node; 3]> = Vec::new();
        session
            .run(rule, &mut |triple| {
                emitted_vec.push(triple);
                Ok(())
            })
            .unwrap();
        let plans = crate::sparql::take_embedded_plans();
        drop(session);
        drop(rd);

        assert!(
            refusals.load(Ordering::Relaxed) >= 1,
            "expected chunk-1 parent refusal under tight_limit={tight_limit}"
        );
        assert_eq!(
            live_after_refusal.load(Ordering::Relaxed),
            0,
            "failed chunk-1 batch must release all parent reservations before scalar retry"
        );
        assert_eq!(
            plans,
            1 + 32,
            "expected 1 batched plan (chunk 0) + 32 scalar retry plans (chunk 1)"
        );
        assert!(peak.load(Ordering::Relaxed) <= tight_limit);
        assert_eq!(
            live.load(Ordering::Relaxed),
            0,
            "all parent memory reservations must be released"
        );
        // No duplicate emissions from chunk 0 and exact parity with scalar oracle.
        assert_eq!(emitted_vec.len(), expected.len());
        let got: FxHashSet<[Node; 3]> = emitted_vec.into_iter().collect();
        assert_eq!(got, expected);
    }
}

#[cfg(test)]
mod heap_tests {
    use super::*;
    use crate::vocab::SH_NS;
    use sparkles_core::io::RdfFormat;

    /// A retained RDF 1.2 triple term charges what its subject, predicate and object
    /// own, at any depth, and not a flat size.
    #[test]
    fn triple_terms_charge_their_contents() {
        let big = "x".repeat(1 << 16);
        let inner = oxrdf::Triple::new(
            oxrdf::NamedNode::new_unchecked("http://ex.org/s"),
            oxrdf::NamedNode::new_unchecked("http://ex.org/p"),
            oxrdf::Literal::new_simple_literal(&big),
        );
        let outer = Term::Triple(Box::new(oxrdf::Triple::new(
            oxrdf::BlankNode::new_unchecked("b1"),
            oxrdf::NamedNode::new_unchecked("http://ex.org/q"),
            Term::Triple(Box::new(inner)),
        )));
        assert!(term_heap(&outer) >= big.len() + 2 * size_of::<oxrdf::Triple>());
    }

    /// A SPARQL-based component that several shapes use is charged once with its
    /// declaration, its validator's prefixes included, and each use charges its own
    /// parsed query, with the IRIs the validator's prefixes expand in it.
    #[test]
    fn shared_components_are_charged_once() {
        let ns = format!("http://ex.org/{}#", "n".repeat(1 << 16));
        let shapes = crate::Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> .
                 @prefix ex: <http://ex.org/> .
                 @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
                 ex:Prefixes sh:declare [ sh:prefix \"long\" ;
                     sh:namespace \"{ns}\"^^xsd:anyURI ] .
                 ex:Comp a sh:ConstraintComponent ;
                     sh:parameter [ sh:path ex:min ] ;
                     sh:validator [ sh:prefixes ex:Prefixes ;
                         sh:ask \"ASK {{ FILTER ($value >= $min && $this != long:item) }}\" ] .
                 ex:A a sh:NodeShape ; sh:targetNode ex:a ; ex:min 1 .
                 ex:B a sh:NodeShape ; sh:targetNode ex:b ; ex:min 2 ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let uses: Vec<&crate::shapes::Constraint> = shapes
            .shapes
            .iter()
            .flat_map(|s| &s.constraints)
            .filter(|c| matches!(c, crate::shapes::Constraint::Component(_)))
            .collect();
        let [a, b] = uses[..] else {
            panic!("two uses of the component: {uses:?}");
        };
        let mut seen = rustc_hash::FxHashSet::default();
        let first = constraint_heap(a, &mut seen);
        let second = constraint_heap(b, &mut seen);
        assert!(first >= second + ns.len(), "{first} against {second}");
        assert!(second >= PARSED_QUERY, "each use charges its parsed query");
        // each use's parsed query owns the expanded `long:item`, which its short
        // validator text does not show
        assert!(
            second >= QUERY_FACTOR * ns.len(),
            "each use charges its expanded IRIs: {second}"
        );
    }
}
