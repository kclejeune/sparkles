//! Graph patterns that no data consistent with an ontology can match (roadmap item 1330).
//!
//! [`conflicts`] reads what a query's patterns require of each node: the classes that
//! `rdf:type` patterns name, and the domains and ranges of the properties in the others.
//! A node that has to be an instance of two disjoint classes, of a class without
//! instances, or a literal and a resource at once has no match, and neither has the
//! pattern around it. The check reads the query and the ontology and runs nothing.
//!
//! The check follows the scopes of SPARQL. What the group requires holds in its
//! `OPTIONAL`, `UNION` and `EXISTS` parts, and what those require does not hold in the
//! group. A subquery passes on only what it says of the variables it projects. Patterns
//! under `MINUS`, `NOT EXISTS` and `SERVICE` are left out, since a query may look for the
//! absence of a contradiction, and a remote dataset need not follow the ontology.
//!
//! The ontology is a [`Vocabulary`]. [`Terminology`] reads one from RDF.
//!
//! ```
//! use sparkles_fmt::{Language, terminology::{Terminology, conflicts}};
//! let t = Terminology::read(
//!     "@prefix : <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
//!      :Course owl:disjointWith :Person .",
//!     Language::Turtle,
//! ).unwrap();
//! let q = spargebra::SparqlParser::new().parse_query(
//!     "SELECT * { ?x a <http://ex.org/Course>, <http://ex.org/Person> }").unwrap();
//! let spargebra::Query::Select { pattern, .. } = &q else { unreachable!() };
//! let found = conflicts(pattern, &t, &|| false).unwrap();
//! assert_eq!(found[0].node, "?x");
//! ```

use crate::Language;
use oxrdf::{NamedOrBlankNode, Term, Variable};
use spargebra::algebra::{Expression, GraphPattern, PropertyPathExpression};
use spargebra::term::{NamedNodePattern, TermPattern};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SUB_CLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const RESOURCE: &str = "http://www.w3.org/2000/01/rdf-schema#Resource";
const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

/// The steps one check takes at most: the claims it reads, the classes and properties it
/// visits and each relation of theirs. A query or an ontology past it keeps what was found
/// until then.
const MAX_WORK: usize = 200_000;

/// What the values of a property are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Values {
    Literals,
    Resources,
}

/// The axioms of an ontology that a check reads. An implementation may answer a relation
/// from either end or from both. A relation calls `each` with one name at a time and
/// returns once `each` answers `false`, so that a check bounds the relations it reads.
pub trait Vocabulary {
    /// The named classes that `class` is a subclass of or equivalent to, as stated.
    fn superclasses(&self, class: &str, each: &mut dyn FnMut(&str) -> bool);
    fn disjoint(&self, class: &str, each: &mut dyn FnMut(&str) -> bool);
    fn superproperties(&self, property: &str, each: &mut dyn FnMut(&str) -> bool);
    fn inverses(&self, property: &str, each: &mut dyn FnMut(&str) -> bool);
    fn domains(&self, property: &str, each: &mut dyn FnMut(&str) -> bool);
    fn ranges(&self, property: &str, each: &mut dyn FnMut(&str) -> bool);
    /// What an object or data property's declaration says of its values.
    fn values(&self, property: &str) -> Option<Values>;
}

/// Why a node has to be what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Because {
    /// a pattern types it with the class
    Type(String),
    /// a pattern types it with a class below the class
    Subclass(String),
    /// it is a subject of the property
    Domain(String),
    /// it is a value of the property
    Range(String),
    /// it is a subject
    Subject,
    /// it is written as an IRI
    Iri,
    /// it is written as a literal
    Literal,
}

impl Because {
    /// The class or property of the query that says so.
    pub fn term(&self) -> Option<&str> {
        match self {
            Because::Type(t) | Because::Subclass(t) | Because::Domain(t) | Because::Range(t) => {
                Some(t)
            }
            Because::Subject | Because::Iri | Because::Literal => None,
        }
    }
}

/// What a node has to be, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Need {
    /// the class it has to be an instance of, or `None` for a literal or a resource
    pub class: Option<String>,
    pub because: Because,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// two classes without a common instance
    Disjoint,
    /// a class without instances
    Empty,
    /// a literal and a resource, in that order
    Literal,
}

/// A node of a query that nothing can match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// the node as the query writes it: `?x`, `<iri>`, a literal or a blank node
    pub node: String,
    pub kind: ConflictKind,
    pub first: Need,
    /// absent for [`ConflictKind::Empty`]
    pub second: Option<Need>,
    /// whether the whole query pattern matches nothing, or only an optional part, a
    /// branch of a union or the pattern of an `EXISTS`
    pub whole: bool,
}

impl Conflict {
    /// The class or property to point at: that of the last requirement that has one.
    pub fn term(&self) -> Option<&str> {
        self.second
            .iter()
            .chain([&self.first])
            .find_map(|n| n.because.term())
    }

    /// One sentence, with IRIs written by `name`.
    pub fn message(&self, name: &mut dyn FnMut(&str) -> String) -> String {
        let mut role = |n: &Need| -> String {
            match &n.because {
                Because::Type(_) | Because::Subclass(_) => "by its type".to_string(),
                Because::Domain(p) => format!("as a subject of {}", name(p)),
                Because::Range(p) => format!("as a value of {}", name(p)),
                Because::Subject => "as a subject".to_string(),
                Because::Iri => "as an IRI".to_string(),
                Because::Literal => "as it is written".to_string(),
            }
        };
        let (first, second) = (role(&self.first), self.second.as_ref().map(&mut role));
        let mut class = |n: &Need| n.class.as_deref().map_or_else(String::new, &mut *name);
        let node = &self.node;
        let why = match (self.kind, &self.second, second) {
            (ConflictKind::Disjoint, Some(b), Some(second)) => format!(
                "{node} has to be a {} {first} and a {} {second}, and those classes are disjoint",
                class(&self.first),
                class(b)
            ),
            (ConflictKind::Literal, _, Some(second)) => {
                format!("{node} has to be a literal {first} and a resource {second}")
            }
            _ => format!(
                "{node} has to be a {} {first}, and that class has no instances",
                class(&self.first)
            ),
        };
        let part = if self.whole {
            "the pattern"
        } else {
            "this part of the query"
        };
        format!("{why}; {part} matches nothing in data that agrees with the ontology")
    }
}

/// The caller's `stop` ended a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped;

/// The nodes of `pattern` that nothing can match under `vocabulary`, at most one conflict
/// for each node of a scope. `stop` is asked at intervals, and a true answer ends the
/// check.
pub fn conflicts(
    pattern: &GraphPattern,
    vocabulary: &dyn Vocabulary,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Conflict>, Stopped> {
    if stop() {
        return Err(Stopped);
    }
    let mut w = Walk {
        vocabulary,
        stop,
        facts: Vec::new(),
        found: Vec::new(),
        work: 0,
    };
    match w.scope(pattern, 0, true) {
        Ok(()) | Err(Halt::Enough) => Ok(w.found),
        Err(Halt::Stopped) => Err(Stopped),
    }
}

enum Halt {
    Stopped,
    /// the check passed [`MAX_WORK`]
    Enough,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Node<'q> {
    Variable(&'q str),
    Blank(&'q str),
    Iri(&'q str),
    Literal(&'q oxrdf::Literal),
}

impl std::fmt::Display for Node<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Node::Variable(v) => write!(f, "?{v}"),
            Node::Blank(_) => f.write_str("a blank node"),
            Node::Iri(i) => write!(f, "<{i}>"),
            Node::Literal(l) => write!(f, "{l}"),
        }
    }
}

fn node(t: &TermPattern) -> Option<Node<'_>> {
    match t {
        TermPattern::Variable(v) => Some(Node::Variable(v.as_str())),
        TermPattern::BlankNode(b) => Some(Node::Blank(b.as_str())),
        TermPattern::NamedNode(n) => Some(Node::Iri(n.as_str())),
        TermPattern::Literal(l) => Some(Node::Literal(l)),
        _ => None,
    }
}

/// What one pattern says of a node.
#[derive(Clone, Copy)]
enum Claim<'q> {
    /// an instance of the class
    Class(&'q str),
    /// an instance of a class below the class
    Under(&'q str),
    /// an instance of the class that the node stands for
    TypeOf(Node<'q>),
    /// the class, or one below it
    Below(&'q str),
    Domain(&'q str),
    Range(&'q str),
    Subject,
}

/// Which end of a path a property is at.
#[derive(Clone, Copy)]
enum End {
    Start,
    Stop,
}

/// The claim about the node at `end` of `path`, when every match of the path makes it.
fn at_end(path: &PropertyPathExpression, end: End) -> Option<Claim<'_>> {
    use PropertyPathExpression as P;
    match (path, end) {
        (P::NamedNode(p), End::Start) => Some(Claim::Domain(p.as_str())),
        (P::NamedNode(p), End::Stop) => Some(Claim::Range(p.as_str())),
        (P::Reverse(p), End::Start) => at_end(p, End::Stop),
        (P::Reverse(p), End::Stop) => at_end(p, End::Start),
        (P::Sequence(a, _), End::Start) => at_end(a, end),
        (P::Sequence(_, b), End::Stop) => at_end(b, end),
        (P::OneOrMore(p) | P::Distinct(p) | P::Multi(p) | P::Shortest(p), _) => at_end(p, end),
        _ => None,
    }
}

/// Whether `path` leads from a class to a superclass or itself.
fn up(path: &PropertyPathExpression) -> bool {
    use PropertyPathExpression as P;
    match path {
        P::NamedNode(p) => p.as_str() == SUB_CLASS_OF,
        P::ZeroOrMore(p) | P::OneOrMore(p) | P::ZeroOrOne(p) => up(p),
        _ => false,
    }
}

/// Properties of the RDF, RDFS and OWL vocabularies, whose domains say nothing about the
/// data a query asks for.
fn builtin(property: &str) -> bool {
    [RDF, RDFS, OWL].iter().any(|ns| property.starts_with(ns))
}

/// Whether the instances of `class` are literals.
fn datatype(class: &str) -> bool {
    class.starts_with(XSD)
        || class.strip_prefix(RDFS) == Some("Literal")
        || matches!(
            class.strip_prefix(RDF),
            Some("langString" | "dirLangString" | "PlainLiteral" | "XMLLiteral" | "HTML" | "JSON")
        )
}

/// A pattern whose match is not needed for a match of the scope around it.
type Part<'q> = &'q GraphPattern;

struct Walk<'v, 'q> {
    vocabulary: &'v dyn Vocabulary,
    stop: &'v dyn Fn() -> bool,
    /// the claims of the scopes around the pattern at hand, outermost first
    facts: Vec<(Node<'q>, Claim<'q>)>,
    found: Vec<Conflict>,
    work: usize,
}

impl<'q> Walk<'_, 'q> {
    fn step(&mut self) -> Result<(), Halt> {
        self.work += 1;
        if self.work & 255 == 0 && (self.stop)() {
            return Err(Halt::Stopped);
        }
        if self.work > MAX_WORK {
            return Err(Halt::Enough);
        }
        Ok(())
    }

    /// Pass the names that `relation` reads from the vocabulary to `each` until one of them
    /// answers `false`, each name a step.
    fn visit(
        &mut self,
        relation: impl FnOnce(&dyn Vocabulary, &mut dyn FnMut(&str) -> bool),
        mut each: impl FnMut(&str) -> bool,
    ) -> Result<(), Halt> {
        let vocabulary = self.vocabulary;
        let mut halt = None;
        relation(vocabulary, &mut |name| match self.step() {
            Ok(()) => each(name),
            Err(h) => {
                halt = Some(h);
                false
            }
        });
        halt.map_or(Ok(()), Err)
    }

    fn claim(&mut self, t: &'q TermPattern, claim: Claim<'q>) -> Result<(), Halt> {
        self.step()?;
        if let Some(n) = node(t) {
            self.facts.push((n, claim));
        }
        Ok(())
    }

    /// Check `p` as a scope that also has the claims from `base` on, leaving its own
    /// claims behind them.
    fn scope(&mut self, p: &'q GraphPattern, base: usize, whole: bool) -> Result<(), Halt> {
        let mark = self.facts.len();
        let mut parts = Vec::new();
        self.gather(p, whole, &mut parts)?;
        let before = self.found.len();
        self.check(base, mark, whole)?;
        if self.found.len() > before {
            return Ok(());
        }
        for part in parts {
            let end = self.facts.len();
            self.scope(part, base, false)?;
            self.facts.truncate(end);
        }
        Ok(())
    }

    /// Push the claims that every solution of `p` meets, and collect the parts to check on
    /// their own.
    fn gather(
        &mut self,
        p: &'q GraphPattern,
        whole: bool,
        parts: &mut Vec<Part<'q>>,
    ) -> Result<(), Halt> {
        use GraphPattern as G;
        self.step()?;
        match p {
            G::Bgp { patterns } => {
                for t in patterns {
                    match &t.predicate {
                        NamedNodePattern::NamedNode(p) => {
                            self.triple(&t.subject, p.as_str(), &t.object)?;
                        }
                        NamedNodePattern::Variable(_) => self.claim(&t.subject, Claim::Subject)?,
                    }
                }
                Ok(())
            }
            G::Path {
                subject,
                path,
                object,
            } => self.path(subject, path, object),
            G::Join { left, right } | G::Lateral { left, right } => {
                self.gather(left, whole, parts)?;
                self.gather(right, whole, parts)
            }
            G::LeftJoin { left, right, .. } | G::SemiJoin { left, right } => {
                parts.push(right);
                self.gather(left, whole, parts)
            }
            G::Union { left, right } => {
                parts.push(left);
                parts.push(right);
                Ok(())
            }
            G::Minus { left, .. } | G::AntiJoin { left, .. } => self.gather(left, whole, parts),
            G::Filter { expr, inner } => {
                exists(expr, parts);
                self.gather(inner, whole, parts)
            }
            G::Graph { inner, .. }
            | G::Extend { inner, .. }
            | G::Assign { inner, .. }
            | G::Unfold { inner, .. }
            | G::OrderBy { inner, .. }
            | G::Distinct { inner }
            | G::Reduced { inner }
            | G::Slice { inner, .. } => self.gather(inner, whole, parts),
            G::Project { inner, variables } => self.projected(inner, variables, whole),
            // the one group of an aggregate without `GROUP BY` has a row even when nothing
            // matches, so what its pattern requires holds nowhere else
            G::Group {
                inner, variables, ..
            } if variables.is_empty() => {
                let base = self.facts.len();
                self.scope(inner, base, false)?;
                self.facts.truncate(base);
                Ok(())
            }
            G::Group {
                inner, variables, ..
            } => self.projected(inner, variables, whole),
            _ => Ok(()),
        }
    }

    /// The variables inside a projection are its own, so it is a scope of its own, and it
    /// passes on what it claims of `variables` and of constants.
    fn projected(
        &mut self,
        inner: &'q GraphPattern,
        variables: &[Variable],
        whole: bool,
    ) -> Result<(), Halt> {
        let base = self.facts.len();
        let before = self.found.len();
        self.scope(inner, base, whole)?;
        if self.found.len() > before {
            self.facts.truncate(base);
            return Ok(());
        }
        let names: HashSet<&str> = variables.iter().map(Variable::as_str).collect();
        let shown = |n: &Node<'_>| match n {
            Node::Variable(v) => names.contains(v),
            Node::Blank(_) => false,
            Node::Iri(_) | Node::Literal(_) => true,
        };
        let own = self.facts.split_off(base);
        self.facts.extend(own.into_iter().filter(|(n, c)| {
            shown(n)
                && match c {
                    Claim::TypeOf(k) => shown(k),
                    _ => true,
                }
        }));
        Ok(())
    }

    fn triple(
        &mut self,
        subject: &'q TermPattern,
        property: &'q str,
        object: &'q TermPattern,
    ) -> Result<(), Halt> {
        match (property, node(object)) {
            (TYPE, Some(Node::Iri(c))) => self.claim(subject, Claim::Class(c)),
            (TYPE, Some(k)) => self.claim(subject, Claim::TypeOf(k)),
            (SUB_CLASS_OF, Some(Node::Iri(c))) => self.claim(subject, Claim::Below(c)),
            (p, _) if builtin(p) => self.claim(subject, Claim::Subject),
            (p, _) => {
                self.claim(subject, Claim::Domain(p))?;
                self.claim(object, Claim::Range(p))
            }
        }
    }

    fn path(
        &mut self,
        subject: &'q TermPattern,
        path: &'q PropertyPathExpression,
        object: &'q TermPattern,
    ) -> Result<(), Halt> {
        use PropertyPathExpression as P;
        if let P::NamedNode(p) = path {
            return self.triple(subject, p.as_str(), object);
        }
        if let Some(Node::Iri(c)) = node(object) {
            if up(path) {
                return self.claim(subject, Claim::Below(c));
            }
            if let P::Sequence(a, b) = path
                && matches!(a.as_ref(), P::NamedNode(p) if p.as_str() == TYPE)
                && up(b)
            {
                return self.claim(subject, Claim::Under(c));
            }
        }
        for (t, end) in [(subject, End::Start), (object, End::Stop)] {
            if let Some(c @ (Claim::Domain(p) | Claim::Range(p))) = at_end(path, end)
                && !builtin(p)
            {
                self.claim(t, c)?;
            }
        }
        Ok(())
    }

    /// Look for a conflict at each node that a claim from `mark` on is about, under every
    /// claim from `base` on.
    fn check(&mut self, base: usize, mark: usize, whole: bool) -> Result<(), Halt> {
        let mut claims: HashMap<Node<'q>, Vec<Claim<'q>>> = HashMap::new();
        for i in base..self.facts.len() {
            self.step()?;
            let (n, c) = self.facts[i];
            claims.entry(n).or_default().push(c);
        }
        let mut seen = HashSet::new();
        for i in mark..self.facts.len() {
            let n = self.facts[i].0;
            if seen.insert(n)
                && let Some((kind, first, second)) = self.conflict(n, &claims)?
            {
                self.found.push(Conflict {
                    node: n.to_string(),
                    kind,
                    first,
                    second,
                    whole,
                });
            }
        }
        Ok(())
    }

    /// The properties that a pair of `property` is also a pair of, with whether the pair
    /// is the other way around.
    fn properties(&mut self, property: &str) -> Result<Vec<(String, bool)>, Halt> {
        let mut out = vec![(property.to_string(), false)];
        let mut seen: HashSet<(String, bool)> = out.iter().cloned().collect();
        let mut at = 0;
        while at < out.len() {
            self.step()?;
            let (p, turned) = out[at].clone();
            at += 1;
            let mut add = |q: &str, turned: bool| {
                let q = (q.to_string(), turned);
                if seen.insert(q.clone()) {
                    out.push(q);
                }
                true
            };
            self.visit(|v, each| v.superproperties(&p, each), |q| add(q, turned))?;
            self.visit(|v, each| v.inverses(&p, each), |q| add(q, !turned))?;
        }
        Ok(out)
    }

    #[allow(clippy::type_complexity)]
    fn conflict(
        &mut self,
        n: Node<'q>,
        claims: &HashMap<Node<'q>, Vec<Claim<'q>>>,
    ) -> Result<Option<(ConflictKind, Need, Option<Need>)>, Halt> {
        let mut needs: Vec<Need> = Vec::new();
        let (mut literal, mut resource) = match n {
            Node::Iri(_) => (None, Some(Because::Iri)),
            Node::Literal(_) => (Some(Because::Literal), None),
            Node::Variable(_) | Node::Blank(_) => (None, None),
        };
        for claim in claims.get(&n).into_iter().flatten() {
            self.step()?;
            let (property, mut start) = match *claim {
                Claim::Class(c) => {
                    needs.push(Need {
                        class: Some(c.to_string()),
                        because: Because::Type(c.to_string()),
                    });
                    resource.get_or_insert_with(|| Because::Type(c.to_string()));
                    continue;
                }
                Claim::Under(c) => {
                    needs.push(Need {
                        class: Some(c.to_string()),
                        because: Because::Subclass(c.to_string()),
                    });
                    resource.get_or_insert(Because::Subject);
                    continue;
                }
                Claim::TypeOf(k) => {
                    resource.get_or_insert(Because::Subject);
                    for claim in claims.get(&k).into_iter().flatten() {
                        self.step()?;
                        if let Claim::Below(c) = claim {
                            needs.push(Need {
                                class: Some(c.to_string()),
                                because: Because::Subclass(c.to_string()),
                            });
                        }
                    }
                    continue;
                }
                Claim::Below(_) => continue,
                Claim::Subject => {
                    resource.get_or_insert(Because::Subject);
                    continue;
                }
                Claim::Domain(p) => (p, true),
                Claim::Range(p) => (p, false),
            };
            let because = if start {
                resource.get_or_insert_with(|| Because::Domain(property.to_string()));
                Because::Domain(property.to_string())
            } else {
                Because::Range(property.to_string())
            };
            let own = start;
            for (p, turned) in self.properties(property)? {
                start = own != turned;
                let mut classes = Vec::new();
                let add = |c: &str| {
                    classes.push(c.to_string());
                    true
                };
                if start {
                    self.visit(|v, each| v.domains(&p, each), add)?;
                } else {
                    self.visit(|v, each| v.ranges(&p, each), add)?;
                    match self.vocabulary.values(&p) {
                        Some(Values::Literals) => {
                            literal.get_or_insert_with(|| because.clone());
                        }
                        Some(Values::Resources) => {
                            resource.get_or_insert_with(|| because.clone());
                        }
                        None => {}
                    }
                }
                for c in classes {
                    if datatype(&c) {
                        if !start {
                            literal.get_or_insert_with(|| because.clone());
                        }
                    } else if c != RESOURCE {
                        resource.get_or_insert_with(|| because.clone());
                        needs.push(Need {
                            class: Some(c),
                            because: because.clone(),
                        });
                    }
                }
            }
        }
        // a property declared both ways says nothing
        if let (Some(a), Some(b)) = (literal, resource)
            && a != b
        {
            let need = |because| Need {
                class: None,
                because,
            };
            return Ok(Some((ConflictKind::Literal, need(a), Some(need(b)))));
        }
        self.disjoint(needs)
    }

    /// Two of `needs` whose classes have disjoint superclasses, or one without instances.
    #[allow(clippy::type_complexity)]
    fn disjoint(
        &mut self,
        needs: Vec<Need>,
    ) -> Result<Option<(ConflictKind, Need, Option<Need>)>, Halt> {
        // every superclass, with the first need it follows from
        let mut order: Vec<(String, usize)> = Vec::new();
        let mut from: HashMap<String, usize> = HashMap::new();
        for (i, n) in needs.iter().enumerate() {
            if let Some(c) = &n.class
                && let Entry::Vacant(e) = from.entry(c.clone())
            {
                e.insert(i);
                order.push((c.clone(), i));
            }
        }
        let mut at = 0;
        while at < order.len() {
            self.step()?;
            let (class, need) = order[at].clone();
            at += 1;
            if class == NOTHING {
                return Ok(Some((ConflictKind::Empty, needs[need].clone(), None)));
            }
            self.visit(
                |v, each| v.superclasses(&class, each),
                |c| {
                    if let Entry::Vacant(e) = from.entry(c.to_string()) {
                        e.insert(need);
                        order.push((c.to_string(), need));
                    }
                    true
                },
            )?;
        }
        for (class, need) in &order {
            self.step()?;
            let mut other = None;
            self.visit(
                |v, each| v.disjoint(class, each),
                |c| {
                    other = from.get(c).copied();
                    other.is_none()
                },
            )?;
            if let Some(other) = other {
                let (a, b) = (*need.min(&other), *need.max(&other));
                return Ok(Some(if a == b {
                    (ConflictKind::Empty, needs[a].clone(), None)
                } else {
                    (
                        ConflictKind::Disjoint,
                        needs[a].clone(),
                        Some(needs[b].clone()),
                    )
                }));
            }
        }
        Ok(None)
    }
}

/// The patterns that `EXISTS` conditions of a filter need a match of.
fn exists<'q>(e: &'q Expression, parts: &mut Vec<Part<'q>>) {
    match e {
        Expression::And(a, b) => {
            exists(a, parts);
            exists(b, parts);
        }
        Expression::Exists(p) => parts.push(p),
        _ => {}
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Property {
    above: BTreeSet<String>,
    inverse: BTreeSet<String>,
    domains: BTreeSet<String>,
    ranges: BTreeSet<String>,
    literals: bool,
    resources: bool,
}

/// The class and property axioms of an ontology in RDF: `rdfs:subClassOf`,
/// `owl:equivalentClass`, disjointness in each of its forms, domains, ranges,
/// `rdfs:subPropertyOf`, `owl:equivalentProperty`, `owl:inverseOf` and the declarations of
/// object and data properties. Of a class expression it takes the named classes of an
/// intersection and the complement of a named class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Terminology {
    above: BTreeMap<String, BTreeSet<String>>,
    disjoint: BTreeMap<String, BTreeSet<String>>,
    /// classes that are pairwise disjoint, and the groups of each class
    groups: Vec<BTreeSet<String>>,
    group_of: BTreeMap<String, Vec<usize>>,
    properties: BTreeMap<String, Property>,
}

impl Terminology {
    /// The terminology of an RDF document. Imports are not followed.
    pub fn read(text: &str, language: Language) -> Result<Terminology, String> {
        let mut t = Terminology::default();
        t.add(text, language)?;
        Ok(t)
    }

    /// Add the axioms of another document.
    pub fn add(&mut self, text: &str, language: Language) -> Result<(), String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut graph = Graph::default();
        match language {
            Language::Turtle => {
                for t in oxttl::TurtleParser::new().for_slice(text) {
                    let t = t.map_err(|e| e.to_string())?;
                    graph.add(t.subject, t.predicate.as_str(), t.object);
                }
            }
            Language::NTriples => {
                for t in oxttl::NTriplesParser::new().for_slice(text) {
                    let t = t.map_err(|e| e.to_string())?;
                    graph.add(t.subject, t.predicate.as_str(), t.object);
                }
            }
            Language::TriG => {
                for q in oxttl::TriGParser::new().for_slice(text) {
                    let q = q.map_err(|e| e.to_string())?;
                    graph.add(q.subject, q.predicate.as_str(), q.object);
                }
            }
            Language::NQuads => {
                for q in oxttl::NQuadsParser::new().for_slice(text) {
                    let q = q.map_err(|e| e.to_string())?;
                    graph.add(q.subject, q.predicate.as_str(), q.object);
                }
            }
            Language::JsonLd => {
                for q in oxjsonld::JsonLdParser::new().for_slice(text) {
                    let q = q.map_err(|e| e.to_string())?;
                    graph.add(q.subject, q.predicate.as_str(), q.object);
                }
            }
            Language::Sparql | Language::Shaclc => {
                return Err(format!(
                    "an ontology is read from Turtle, TriG, N-Triples, N-Quads or JSON-LD, not {}",
                    language.display_name()
                ));
            }
        }
        graph.axioms(self);
        Ok(())
    }

    fn superclass(&mut self, class: &str, above: &str) {
        if class != above {
            self.above
                .entry(class.to_string())
                .or_default()
                .insert(above.to_string());
        }
    }

    fn property(&mut self, iri: &str) -> &mut Property {
        self.properties.entry(iri.to_string()).or_default()
    }

    fn group(&mut self, classes: Vec<String>) {
        let mut group = BTreeSet::new();
        for c in classes {
            // a class listed twice is disjoint with itself
            if group.contains(&c) {
                self.disjoint
                    .entry(c.clone())
                    .or_default()
                    .insert(c.clone());
                continue;
            }
            group.insert(c);
        }
        // a class alone in its group is disjoint with no other
        if group.len() < 2 {
            return;
        }
        let id = self.groups.len();
        for c in &group {
            self.group_of.entry(c.clone()).or_default().push(id);
        }
        self.groups.push(group);
    }
}

/// Call `each` with every name of `set` until it answers `false`, and answer whether it
/// never did.
fn each_of(set: Option<&BTreeSet<String>>, each: &mut dyn FnMut(&str) -> bool) -> bool {
    set.into_iter().flatten().all(|s| each(s))
}

impl Vocabulary for Terminology {
    fn superclasses(&self, class: &str, each: &mut dyn FnMut(&str) -> bool) {
        each_of(self.above.get(class), each);
    }

    fn disjoint(&self, class: &str, each: &mut dyn FnMut(&str) -> bool) {
        if !each_of(self.disjoint.get(class), each) {
            return;
        }
        for g in self.group_of.get(class).into_iter().flatten() {
            for c in &self.groups[*g] {
                if c != class && !each(c) {
                    return;
                }
            }
        }
    }

    fn superproperties(&self, property: &str, each: &mut dyn FnMut(&str) -> bool) {
        each_of(self.properties.get(property).map(|p| &p.above), each);
    }

    fn inverses(&self, property: &str, each: &mut dyn FnMut(&str) -> bool) {
        each_of(self.properties.get(property).map(|p| &p.inverse), each);
    }

    fn domains(&self, property: &str, each: &mut dyn FnMut(&str) -> bool) {
        each_of(self.properties.get(property).map(|p| &p.domains), each);
    }

    fn ranges(&self, property: &str, each: &mut dyn FnMut(&str) -> bool) {
        each_of(self.properties.get(property).map(|p| &p.ranges), each);
    }

    fn values(&self, property: &str) -> Option<Values> {
        match self.properties.get(property)? {
            p if p.literals && !p.resources => Some(Values::Literals),
            p if p.resources && !p.literals => Some(Values::Resources),
            _ => None,
        }
    }
}

/// The triples of one document that state axioms, before its lists are read.
#[derive(Default)]
struct Graph {
    triples: Vec<(NamedOrBlankNode, &'static str, Term)>,
    first: HashMap<NamedOrBlankNode, Term>,
    rest: HashMap<NamedOrBlankNode, Term>,
    /// what the blank nodes of class expressions say, as positions in `triples`
    about: HashMap<NamedOrBlankNode, Vec<usize>>,
}

/// The predicates that state axioms, without `rdf:type`.
const AXIOMS: [&str; 12] = [
    SUB_CLASS_OF,
    "http://www.w3.org/2002/07/owl#equivalentClass",
    "http://www.w3.org/2002/07/owl#disjointWith",
    "http://www.w3.org/2002/07/owl#disjointUnionOf",
    "http://www.w3.org/2002/07/owl#complementOf",
    "http://www.w3.org/2002/07/owl#intersectionOf",
    "http://www.w3.org/2002/07/owl#members",
    "http://www.w3.org/2000/01/rdf-schema#domain",
    "http://www.w3.org/2000/01/rdf-schema#range",
    "http://www.w3.org/2000/01/rdf-schema#subPropertyOf",
    "http://www.w3.org/2002/07/owl#equivalentProperty",
    "http://www.w3.org/2002/07/owl#inverseOf",
];

fn as_node(t: &Term) -> Option<NamedOrBlankNode> {
    match t {
        Term::NamedNode(n) => Some(n.clone().into()),
        Term::BlankNode(b) => Some(b.clone().into()),
        _ => None,
    }
}

impl Graph {
    fn add(&mut self, s: NamedOrBlankNode, p: &str, o: Term) {
        match p.strip_prefix(RDF) {
            Some("first") => {
                self.first.insert(s, o);
                return;
            }
            Some("rest") => {
                self.rest.insert(s, o);
                return;
            }
            _ => {}
        }
        let p = if p == TYPE {
            TYPE
        } else if let Some(p) = AXIOMS.into_iter().find(|a| *a == p) {
            p
        } else {
            return;
        };
        if s.is_blank_node() {
            self.about
                .entry(s.clone())
                .or_default()
                .push(self.triples.len());
        }
        self.triples.push((s, p, o));
    }

    /// The named members of a list.
    fn list(&self, head: &Term) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut at = as_node(head);
        while let Some(n) = at.filter(|n| seen.insert(n.clone())) {
            if let Some(Term::NamedNode(m)) = self.first.get(&n) {
                out.push(m.as_str().to_string());
            }
            at = self.rest.get(&n).and_then(as_node);
        }
        out
    }

    /// The named classes that an instance of `class` is in, and those it is not in.
    fn conjuncts(&self, class: &Term) -> (Vec<String>, Vec<String>) {
        let (mut within, mut without) = (Vec::new(), Vec::new());
        match class {
            Term::NamedNode(c) => within.push(c.as_str().to_string()),
            Term::BlankNode(b) => {
                let node = NamedOrBlankNode::from(b.clone());
                for i in self.about.get(&node).into_iter().flatten() {
                    let (_, p, o) = &self.triples[*i];
                    match (p.strip_prefix(OWL), o) {
                        (Some("intersectionOf"), o) => within.extend(self.list(o)),
                        (Some("complementOf"), Term::NamedNode(c)) => {
                            without.push(c.as_str().to_string());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        (within, without)
    }

    fn subclass(&self, t: &mut Terminology, class: &str, above: &Term) {
        let (within, without) = self.conjuncts(above);
        for c in within {
            t.superclass(class, &c);
        }
        for c in without {
            t.disjoint.entry(class.to_string()).or_default().insert(c);
        }
    }

    fn axioms(&self, t: &mut Terminology) {
        for (s, p, o) in &self.triples {
            let s = match s {
                NamedOrBlankNode::NamedNode(s) => s.as_str(),
                NamedOrBlankNode::BlankNode(b) => {
                    match (p.strip_prefix(OWL), o) {
                        // an axiom of n classes is a node of its own
                        (Some("members"), o) if self.is_disjointness(b) => t.group(self.list(o)),
                        // `[ … ] owl:equivalentClass :A` defines the same class
                        (Some("equivalentClass"), Term::NamedNode(c)) => {
                            self.subclass(t, c.as_str(), &Term::BlankNode(b.clone()));
                        }
                        _ => {}
                    }
                    continue;
                }
            };
            let iri = match o {
                Term::NamedNode(o) => Some(o.as_str()),
                _ => None,
            };
            match (p.strip_prefix(RDFS), p.strip_prefix(OWL), iri) {
                (Some("subClassOf"), ..) => self.subclass(t, s, o),
                (Some("domain"), ..) => {
                    let (within, _) = self.conjuncts(o);
                    t.property(s).domains.extend(within);
                }
                (Some("range"), ..) => {
                    let (within, _) = self.conjuncts(o);
                    t.property(s).ranges.extend(within);
                }
                (Some("subPropertyOf"), _, Some(q)) => {
                    t.property(s).above.insert(q.to_string());
                }
                (_, Some("equivalentClass"), iri) => {
                    self.subclass(t, s, o);
                    if let Some(c) = iri {
                        t.superclass(c, s);
                    }
                }
                (_, Some("intersectionOf"), _) => {
                    for c in self.list(o) {
                        t.superclass(s, &c);
                    }
                }
                (_, Some("disjointWith" | "complementOf"), Some(c)) => {
                    t.disjoint
                        .entry(s.to_string())
                        .or_default()
                        .insert(c.to_string());
                }
                (_, Some("disjointUnionOf"), _) => {
                    let members = self.list(o);
                    for c in &members {
                        t.superclass(c, s);
                    }
                    t.group(members);
                }
                (_, Some("equivalentProperty"), Some(q)) => {
                    t.property(s).above.insert(q.to_string());
                    t.property(q).above.insert(s.to_string());
                }
                (_, Some("inverseOf"), Some(q)) => {
                    t.property(s).inverse.insert(q.to_string());
                    t.property(q).inverse.insert(s.to_string());
                }
                _ if *p == TYPE => match iri.and_then(|c| c.strip_prefix(OWL)) {
                    Some("ObjectProperty") => t.property(s).resources = true,
                    Some("DatatypeProperty") => t.property(s).literals = true,
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// Whether the node is an `owl:AllDisjointClasses`, since the members of other axioms
    /// are properties or individuals.
    fn is_disjointness(&self, b: &oxrdf::BlankNode) -> bool {
        let node = NamedOrBlankNode::from(b.clone());
        self.about.get(&node).into_iter().flatten().any(|i| {
            let (_, p, o) = &self.triples[*i];
            *p == TYPE
                && matches!(o, Term::NamedNode(c)
                    if c.as_str().strip_prefix(OWL) == Some("AllDisjointClasses"))
        })
    }
}

#[cfg(test)]
mod tests;
