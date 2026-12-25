//! The reverse mapping: triples to axioms, as the OWL 2 Mapping to RDF Graphs §3
//! defines it.
//!
//! The reader follows the mapping's order. It reads the ontology headers, applies the
//! OWL 1 compatibility rewrites of Tables 5 and 6, collects the declarations of
//! Table 7, parses annotations (Table 10), then axioms with annotations (Table 17 and
//! the blank-node axioms), then the remaining axioms of Tables 16 and 18, and finally
//! the annotation assertions. Class expressions, property expressions and data ranges
//! (Tables 11–15) are parsed when an axiom reaches them. Every triple a mapped axiom
//! uses is consumed, and the triples left over are the unmapped triples.
//!
//! In [`Mode::Lenient`], an undeclared IRI is typed from its use where the use decides
//! it, a blank-node structure used more than once is parsed once and shared, and the
//! typing triples that OWL 2 requires on expression nodes may be missing. Each repair is
//! a warning that names the triples involved. In [`Mode::Strict`], none of these repairs
//! is made, so such triples stay unmapped, and each unmapped triple is an error.

use crate::model::*;
use crate::vocab as v;
use oxrdf::{
    BlankNode, BlankNodeRef, NamedOrBlankNode, NamedOrBlankNodeRef, Term, TermRef, Triple,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

/// How strictly the reverse mapping is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Repair undeclared entities and shared structures, with a warning for each.
    #[default]
    Lenient,
    /// Map only what the mapping defines, as an OWL 2 DL parser does.
    Strict,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "lenient" => Some(Mode::Lenient),
            "strict" => Some(Mode::Strict),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Lenient => "lenient",
            Mode::Strict => "strict",
        }
    }
}

/// Which axioms a read maps.
///
/// Ordinary reads select every axiom. A terminology check accounts separately
/// for each logical root and the support that completes its mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    /// Every axiom the mapping defines.
    #[default]
    All,
    /// The axioms of the terminology, accounted for one by one, for a reader that must
    /// not lose an axiom (a required check of the terminology).
    ///
    /// A triple whose [`Role`] makes it the main triple of a terminology axiom is a root.
    /// Each root must map to a logical axiom that is not an assertion, or to an axiom
    /// about annotation properties, or else the read reports an `unmapped` error: a list
    /// that is not well formed, a cyclic or missing structure, a definition that
    /// collapses to fewer operands than its axiom needs, and a root predicate typed as an
    /// annotation property all fail the read rather than vanish. A root that only marks
    /// its triple used, such as one read as an annotation, does not count. A structural
    /// triple that a root reaches through blank nodes and that no axiom reads, such as an
    /// `owl:intersectionOf` beside a restriction's property, is an error too, since the
    /// axiom read would not be the one the graph states. Duplicate operands merge, as in
    /// the structural specification's sets, and only a set left with fewer operands than
    /// its axiom needs is refused.
    ///
    /// Assertions are not read: no class assertion has its class expression parsed and
    /// no assertion is an axiom of the result, so an assertion can neither fail the read
    /// nor be part of it. Lenient typing of undeclared entities reads only the roots and
    /// the structures they reach through blank nodes, so a structure that only an
    /// assertion uses (orphan support, which is not a root) does not change how the
    /// terminology maps. Exact duplicates of a triple, such as a graph and its copy, are
    /// read once.
    ///
    /// It composes with [`ReadOptions::terminology_only`], which says what the input
    /// holds, and with either [`Mode`]: a strict read also reports the unmapped triples of
    /// the structures the roots reach.
    Terminology,
}

/// What a triple is to a read of the terminology, from its predicate or, for an
/// `rdf:type` triple, its object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// the main triple of a terminology axiom, whatever its subject
    Root,
    /// the main triple of a terminology axiom when its subject is an IRI (an OWL 1 class
    /// definition, inverse properties, or a structure on a named node, which maps to no
    /// axiom and so fails the read), and part of a structure when it is a blank node
    RootIfNamed,
    /// a declaration of an IRI, or the type of a structure on a blank node
    Declaration,
    /// the ontology header
    Header,
    /// part of an assertion, which a terminology read leaves out
    Assertion,
}

/// The [`Role`] of a triple with predicate `p` (not `rdf:type`), for each predicate of
/// [`STRUCTURAL_PREDICATES`](v::STRUCTURAL_PREDICATES) and [`FACETS`](v::FACETS); `None`
/// for another predicate, whose triples are assertions or annotations.
pub(crate) fn predicate_role(p: &str) -> Option<Role> {
    use Role::*;
    Some(match p {
        v::RDFS_SUB_CLASS_OF
        | v::RDFS_SUB_PROPERTY_OF
        | v::RDFS_DOMAIN
        | v::RDFS_RANGE
        | v::OWL_EQUIVALENT_CLASS
        | v::OWL_DISJOINT_WITH
        | v::OWL_DISJOINT_UNION_OF
        | v::OWL_PROPERTY_CHAIN_AXIOM
        | v::OWL_EQUIVALENT_PROPERTY
        | v::OWL_PROPERTY_DISJOINT_WITH
        | v::OWL_HAS_KEY => Root,
        v::OWL_INTERSECTION_OF
        | v::OWL_UNION_OF
        | v::OWL_COMPLEMENT_OF
        | v::OWL_ONE_OF
        | v::OWL_INVERSE_OF
        | v::RDF_FIRST
        | v::RDF_REST
        | v::OWL_DATATYPE_COMPLEMENT_OF
        | v::OWL_ON_DATATYPE
        | v::OWL_WITH_RESTRICTIONS
        | v::OWL_ON_PROPERTY
        | v::OWL_ON_PROPERTIES
        | v::OWL_SOME_VALUES_FROM
        | v::OWL_ALL_VALUES_FROM
        | v::OWL_HAS_VALUE
        | v::OWL_HAS_SELF
        | v::OWL_MIN_CARDINALITY
        | v::OWL_MAX_CARDINALITY
        | v::OWL_CARDINALITY
        | v::OWL_MIN_QUALIFIED_CARDINALITY
        | v::OWL_MAX_QUALIFIED_CARDINALITY
        | v::OWL_QUALIFIED_CARDINALITY
        | v::OWL_ON_CLASS
        | v::OWL_ON_DATA_RANGE
        | v::OWL_MEMBERS
        | v::OWL_ANNOTATED_SOURCE
        | v::OWL_ANNOTATED_PROPERTY
        | v::OWL_ANNOTATED_TARGET => RootIfNamed,
        p if v::FACETS.contains(&p) => RootIfNamed,
        v::OWL_IMPORTS | v::OWL_VERSION_IRI => Header,
        v::OWL_DISTINCT_MEMBERS
        | v::OWL_SOURCE_INDIVIDUAL
        | v::OWL_ASSERTION_PROPERTY
        | v::OWL_TARGET_INDIVIDUAL
        | v::OWL_TARGET_VALUE => Assertion,
        _ => return None,
    })
}

/// The [`Role`] of an `rdf:type` triple with the class `ty`, for each class of
/// [`STRUCTURAL_TYPES`](v::STRUCTURAL_TYPES); `None` for another class, whose triples are
/// class assertions.
pub(crate) fn type_role(ty: &str) -> Option<Role> {
    use Role::*;
    Some(match ty {
        v::OWL_ALL_DISJOINT_CLASSES
        | v::OWL_ALL_DISJOINT_PROPERTIES
        | v::OWL_FUNCTIONAL_PROPERTY
        | v::OWL_INVERSE_FUNCTIONAL_PROPERTY
        | v::OWL_REFLEXIVE_PROPERTY
        | v::OWL_IRREFLEXIVE_PROPERTY
        | v::OWL_SYMMETRIC_PROPERTY
        | v::OWL_ASYMMETRIC_PROPERTY
        | v::OWL_TRANSITIVE_PROPERTY => Root,
        v::OWL_RESTRICTION | v::OWL_AXIOM | v::OWL_ANNOTATION => RootIfNamed,
        v::OWL_CLASS
        | v::RDFS_DATATYPE
        | v::OWL_OBJECT_PROPERTY
        | v::OWL_DATATYPE_PROPERTY
        | v::OWL_ANNOTATION_PROPERTY
        | v::OWL_NAMED_INDIVIDUAL
        | v::OWL_ONTOLOGY_PROPERTY
        | v::OWL_DATA_RANGE
        | v::OWL_DEPRECATED_CLASS
        | v::OWL_DEPRECATED_PROPERTY
        | v::RDFS_CLASS
        | v::RDF_PROPERTY
        // the type of a list cell, or of `rdf:nil`; a named cell's `rdf:first` is a root
        | v::RDF_LIST => Declaration,
        v::OWL_ONTOLOGY => Header,
        v::OWL_ALL_DIFFERENT | v::OWL_NEGATIVE_PROPERTY_ASSERTION => Assertion,
        _ => return None,
    })
}

/// The [`Role`] of a triple: [`type_role`] for an `rdf:type` triple with an IRI object,
/// [`predicate_role`] for another.
fn role_of(t: &Triple) -> Option<Role> {
    if t.predicate.as_str() == v::RDF_TYPE {
        match &t.object {
            Term::NamedNode(o) => type_role(o.as_str()),
            _ => None,
        }
    } else {
        predicate_role(t.predicate.as_str())
    }
}

/// Whether `t` is a root of a terminology read (see [`Scope::Terminology`]).
pub(crate) fn is_terminology_root(t: &Triple) -> bool {
    match role_of(t) {
        Some(Role::Root) => true,
        Some(Role::RootIfNamed) => matches!(t.subject, NamedOrBlankNode::NamedNode(_)),
        _ => false,
    }
}

/// Whether committing `kind` from a root accounts for it in a terminology read: a
/// logical axiom that is not an assertion, with the operands its axiom needs, or an axiom
/// about annotation properties.
fn accounts_for_root(kind: &AxiomKind) -> bool {
    if kind.axiom_type().is_assertion() {
        return false;
    }
    match kind {
        AxiomKind::Declaration(_) | AxiomKind::AnnotationAssertion(..) => false,
        AxiomKind::DisjointClasses(s) => s.len() >= 2,
        AxiomKind::DisjointUnion(_, s) => s.len() >= 2,
        AxiomKind::DisjointObjectProperties(s) => s.len() >= 2,
        AxiomKind::DisjointDataProperties(s) => s.len() >= 2,
        _ => true,
    }
}

/// The options of a read.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOptions {
    pub mode: Mode,
    /// The input holds only the terminological triples (see
    /// [`is_terminological`](crate::is_terminological)); assertions are mapped later, one
    /// triple at a time, with [`Ontology::map_assertion`].
    pub terminology_only: bool,
    /// The most diagnostics kept; later ones are counted only (0: 1,000).
    pub max_diagnostics: usize,
}

/// A repair or warning from a lenient read, or an error from a strict read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    /// what the note is about: `undeclared` (an entity typed from its use), `shared` (a
    /// structure used more than once), `untyped` (an expression node without its
    /// `rdf:type`), `header` (several ontology nodes), `missing-main` (an `owl:Axiom`
    /// node whose triple is absent) or `unmapped` (an unmapped triple or n-ary axiom).
    pub code: &'static str,
    pub message: String,
    /// indices of the triples involved, into [`Ontology::triples`]
    pub triples: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// Where an axiom was read from: its graph and the triples that encode it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub graph: u32,
    /// indices into [`Ontology::triples`]; empty for a declaration that the mapping
    /// implies (Table 6) and for the built-in declarations
    pub triples: Vec<usize>,
    /// the axiom's main triple, among `triples`, for an axiom that has one (Tables 16
    /// to 18): the triple that belongs to the axiom even when its subject is an
    /// expression another axiom shares
    pub main: Option<usize>,
}

/// The two grammars of blank node expressions, each with its own memo and depths.
#[derive(Clone, Copy)]
enum Grammar {
    Class = 0,
    Data = 1,
}

/// The deepest nesting of class expressions and data ranges a read follows.
pub use sparkles_ontology::MAX_NESTING;

/// The entity kinds an IRI is declared with or was typed with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kinds(u8);

impl Kinds {
    fn bit(k: EntityKind) -> u8 {
        1 << (k as u8)
    }
    pub fn has(self, k: EntityKind) -> bool {
        self.0 & Self::bit(k) != 0
    }
    fn add(&mut self, k: EntityKind) {
        self.0 |= Self::bit(k);
    }
    pub fn kinds(self) -> impl Iterator<Item = EntityKind> {
        EntityKind::ALL.into_iter().filter(move |k| self.has(*k))
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    fn property(self) -> Option<EntityKind> {
        [
            EntityKind::ObjectProperty,
            EntityKind::DataProperty,
            EntityKind::AnnotationProperty,
        ]
        .into_iter()
        .find(|k| self.has(*k))
    }
}

/// The typing of the IRIs of a read: what the declarations say (with the built-in
/// declarations and those the imports closure holds), and what lenient mode inferred.
#[derive(Clone, Debug, Default)]
pub struct Typing {
    pub declared: FxHashMap<String, Kinds>,
    pub inferred: FxHashMap<String, Kinds>,
    pub mode: Mode,
}

impl Typing {
    /// Whether `iri` is declared, built in or (lenient) typed as `k`.
    pub fn is(&self, iri: &str, k: EntityKind) -> bool {
        self.is_declared(iri, k)
            || (self.mode == Mode::Lenient && self.inferred.get(iri).is_some_and(|x| x.has(k)))
    }

    /// Whether `iri` is declared or built in as `k`.
    pub fn is_declared(&self, iri: &str, k: EntityKind) -> bool {
        builtin_kind(iri) == Some(k) || self.declared.get(iri).is_some_and(|x| x.has(k))
    }

    /// The kinds `iri` is declared, built in or (lenient) typed as.
    pub fn kinds(&self, iri: &str) -> Kinds {
        let mut out = self.declared.get(iri).copied().unwrap_or_default();
        if let Some(b) = builtin_kind(iri) {
            out.add(b);
        }
        if self.mode == Mode::Lenient
            && let Some(i) = self.inferred.get(iri)
        {
            out.0 |= i.0;
        }
        out
    }

    fn can_infer_property(&self, iri: &str) -> bool {
        !v::is_reserved(iri) && self.kinds(iri).property().is_none()
    }

    /// Infer `k` for `iri` unless it already has a conflicting kind; true if it changed.
    fn infer(&mut self, iri: &str, k: EntityKind) -> bool {
        if self.mode == Mode::Strict || v::is_reserved(iri) && builtin_kind(iri).is_none() {
            return false;
        }
        let have = self.kinds(iri);
        if have.has(k) {
            return false;
        }
        let property = matches!(
            k,
            EntityKind::ObjectProperty | EntityKind::DataProperty | EntityKind::AnnotationProperty
        );
        if property && have.property().is_some() {
            return false;
        }
        if k == EntityKind::Class && have.has(EntityKind::Datatype)
            || k == EntityKind::Datatype && have.has(EntityKind::Class)
        {
            return false;
        }
        self.inferred.entry(iri.to_string()).or_default().add(k);
        true
    }
}

/// The kind of a built-in entity (§5.8 Table 5).
pub fn builtin_kind(iri: &str) -> Option<EntityKind> {
    if iri == v::OWL_THING || iri == v::OWL_NOTHING {
        Some(EntityKind::Class)
    } else if iri == v::OWL_TOP_OBJECT_PROPERTY || iri == v::OWL_BOTTOM_OBJECT_PROPERTY {
        Some(EntityKind::ObjectProperty)
    } else if iri == v::OWL_TOP_DATA_PROPERTY || iri == v::OWL_BOTTOM_DATA_PROPERTY {
        Some(EntityKind::DataProperty)
    } else if v::is_builtin_datatype(iri) {
        Some(EntityKind::Datatype)
    } else if v::is_builtin_annotation_property(iri) {
        Some(EntityKind::AnnotationProperty)
    } else {
        None
    }
}

/// An ontology read from triples.
#[derive(Clone, Debug, Default)]
pub struct Ontology {
    /// the header of the first ontology node of the primary graphs (or an anonymous
    /// ontology)
    pub header: Header,
    /// the graph of the header's node
    pub header_graph: Option<u32>,
    /// the headers of the other ontology nodes, such as those of imported ontologies
    pub other_headers: Vec<(u32, Header)>,
    /// every axiom, with each place it was read from
    pub axioms: BTreeMap<Axiom, Vec<Origin>>,
    /// the triples read, and the graph of each
    pub triples: Vec<Triple>,
    pub graph_of: Vec<u32>,
    /// indices of the triples that map to no axiom
    pub unmapped: Vec<usize>,
    pub diagnostics: Vec<Diagnostic>,
    /// diagnostics past the limit, counted
    pub diagnostics_dropped: usize,
    /// the error diagnostics of the read, counted before the limit applies, so that an
    /// error past the limit is still known
    pub error_count: usize,
    pub typing: Typing,
    pub mode: Mode,
    pub terminology_only: bool,
    /// the blank nodes of axioms, annotations and negative assertions (RIND), and the
    /// ontology nodes, which are never anonymous individuals
    pub reification_nodes: FxHashSet<BlankNode>,
    pub ontology_nodes: FxHashSet<NamedOrBlankNode>,
}

impl Ontology {
    /// Estimate the backing that survives parsing, without visiting parser indexes
    /// and memo copies. This is used when handing off the admission for a read.
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        use crate::classify::{axiom_copy_bytes, btree_map_bytes};
        use sparkles_budget::sizes::table_bytes_for;

        fn annotation_bytes(set: &BTreeSet<Annotation>) -> usize {
            crate::classify::btree_set_bytes::<Annotation>(set.len())
                + set
                    .iter()
                    .map(|a| {
                        let value = match &a.value {
                            AnnotationValue::Iri(i) => i.as_str().len(),
                            AnnotationValue::Literal(l) => literal_payload(&l.0),
                            AnnotationValue::Anonymous(b) => b.0.capacity(),
                        };
                        a.property.as_str().len() + value + annotation_bytes(&a.annotations)
                    })
                    .sum::<usize>()
        }

        fn header_bytes(header: &Header) -> usize {
            header
                .iri
                .iter()
                .chain(&header.version_iri)
                .chain(&header.imports)
                .map(|iri| iri.as_str().len())
                .sum::<usize>()
                + crate::classify::btree_set_bytes::<Iri>(header.imports.len())
                + annotation_bytes(&header.annotations)
        }

        fn typing_bytes(typing: &FxHashMap<String, Kinds>) -> usize {
            table_bytes_for::<(String, Kinds)>(typing.capacity())
                + typing.keys().map(String::capacity).sum::<usize>()
        }

        size_of::<Self>()
            + header_bytes(&self.header)
            + self.other_headers.capacity() * size_of::<(u32, Header)>()
            + self
                .other_headers
                .iter()
                .map(|(_, h)| header_bytes(h))
                .sum::<usize>()
            + btree_map_bytes::<Axiom, Vec<Origin>>(self.axioms.len())
            + self
                .axioms
                .iter()
                .map(|(axiom, origins)| {
                    axiom_copy_bytes(&axiom.kind) - size_of::<Axiom>()
                        + annotation_bytes(&axiom.annotations)
                        + origins.capacity() * size_of::<Origin>()
                        + origins
                            .iter()
                            .map(|o| o.triples.capacity() * size_of::<usize>())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.triples.capacity() * size_of::<Triple>()
            + self.triples.iter().map(triple_payload).sum::<usize>()
            + self.graph_of.capacity() * size_of::<u32>()
            + self.unmapped.capacity() * size_of::<usize>()
            + self.diagnostics.capacity() * size_of::<Diagnostic>()
            + self
                .diagnostics
                .iter()
                .map(|d| d.message.capacity() + d.triples.capacity() * size_of::<usize>())
                .sum::<usize>()
            + typing_bytes(&self.typing.declared)
            + typing_bytes(&self.typing.inferred)
            + table_bytes_for::<BlankNode>(self.reification_nodes.capacity())
            + self
                .reification_nodes
                .iter()
                .map(|b| b.as_str().len())
                .sum::<usize>()
            + table_bytes_for::<Key>(self.ontology_nodes.capacity())
            + self.ontology_nodes.iter().map(key_payload).sum::<usize>()
    }

    /// The ontology of axioms that a structural syntax gives, as the functional-style
    /// syntax does, read as one graph: the header in graph 0, each axiom once with an
    /// origin that names no triple, and the declared typing. A read of the same axioms
    /// as triples adds the declaration of an object property that Table 6 implies for a
    /// transitive, symmetric or inverse-functional property, so this does too. Each use
    /// of an entity names its kind, so no kind is inferred from the uses.
    pub fn from_axioms(
        header: Header,
        axioms: impl IntoIterator<Item = Axiom>,
        mode: Mode,
    ) -> Ontology {
        let origin = || Origin {
            graph: 0,
            triples: Vec::new(),
            main: None,
        };
        let mut typing = Typing {
            mode,
            ..Typing::default()
        };
        let mut implied: Vec<ObjectProperty> = Vec::new();
        let mut all = Vec::new();
        for ax in axioms {
            match &ax.kind {
                AxiomKind::Declaration(e) => typing
                    .declared
                    .entry(e.iri().as_str().to_string())
                    .or_default()
                    .add(e.kind()),
                AxiomKind::TransitiveObjectProperty(ObjectPropertyExpression::Property(p))
                | AxiomKind::SymmetricObjectProperty(ObjectPropertyExpression::Property(p))
                | AxiomKind::InverseFunctionalObjectProperty(ObjectPropertyExpression::Property(
                    p,
                )) => implied.push(p.clone()),
                _ => {}
            }
            all.push((ax, vec![origin()]));
        }
        // a bulk build, which sorts the axioms once and keeps one of each
        let mut map: BTreeMap<Axiom, Vec<Origin>> = all.into_iter().collect();
        for p in implied {
            let declared = typing
                .declared
                .get(p.as_str())
                .is_some_and(|k| k.has(EntityKind::ObjectProperty));
            if !declared {
                typing
                    .declared
                    .entry(p.as_str().to_string())
                    .or_default()
                    .add(EntityKind::ObjectProperty);
                map.entry(Axiom::declaration(Entity::ObjectProperty(p)))
                    .or_insert_with(|| vec![origin()]);
            }
        }
        Ontology {
            header,
            header_graph: Some(0),
            axioms: map,
            typing,
            mode,
            terminology_only: true,
            ..Ontology::default()
        }
    }

    /// The axioms, in order.
    pub fn axiom_set(&self) -> impl Iterator<Item = &Axiom> {
        self.axioms.keys()
    }

    pub fn len(&self) -> usize {
        self.axioms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.axioms.is_empty()
    }

    pub fn contains(&self, ax: &Axiom) -> bool {
        self.axioms.contains_key(ax)
    }

    /// The warnings and errors that make a strict read differ from this one, or that a
    /// strict read reported: what keeps the ontology from being read as OWL 2 DL.
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter()
    }

    /// The axiom that a triple outside the terminology encodes, for a store ontology
    /// whose assertions are read one triple at a time: a class assertion with a class, an
    /// individual equality or inequality, or a property assertion. `None` for a triple
    /// that maps to nothing.
    pub fn map_assertion(&self, t: &Triple) -> Option<Axiom> {
        let p = t.predicate.as_str();
        let subject_individual = || individual_of(&t.subject);
        let kind = match p {
            v::RDF_TYPE => {
                let Term::NamedNode(c) = &t.object else {
                    return None;
                };
                if !self.typing.is(c.as_str(), EntityKind::Class)
                    && !(self.mode == Mode::Lenient && !v::is_reserved(c.as_str()))
                {
                    return None;
                }
                AxiomKind::ClassAssertion(
                    ClassExpression::Class(Class(c.clone())),
                    subject_individual(),
                )
            }
            v::OWL_SAME_AS | v::OWL_DIFFERENT_FROM => {
                let o = term_individual(t.object.as_ref())?;
                let s = subject_individual();
                if p == v::OWL_SAME_AS {
                    AxiomKind::SameIndividual([s, o].into_iter().collect())
                } else {
                    AxiomKind::DifferentIndividuals([s, o].into())
                }
            }
            p if v::is_reserved(p) && builtin_kind(p).is_none() => return None,
            p => {
                let kinds = self.typing.kinds(p);
                let infer_property = self.mode == Mode::Lenient
                    && inferable_predicate(p)
                    && kinds.property().is_none();
                if kinds.has(EntityKind::AnnotationProperty)
                    || infer_property && self.annotation_like(&t.subject)
                {
                    let s = match &t.subject {
                        NamedOrBlankNode::NamedNode(n) => AnnotationSubject::Iri(n.clone()),
                        NamedOrBlankNode::BlankNode(b) => {
                            AnnotationSubject::Anonymous(AnonymousIndividual::new(b.as_str()))
                        }
                    };
                    AxiomKind::AnnotationAssertion(
                        AnnotationProperty(iri(p)),
                        s,
                        annotation_value(t.object.as_ref())?,
                    )
                } else if matches!(&t.object, Term::Literal(_))
                    && (kinds.has(EntityKind::DataProperty) || infer_property)
                {
                    let Term::Literal(l) = &t.object else {
                        unreachable!()
                    };
                    AxiomKind::DataPropertyAssertion(
                        DataProperty(iri(p)),
                        subject_individual(),
                        Literal(l.clone()),
                    )
                } else if !matches!(&t.object, Term::Literal(_))
                    && (kinds.has(EntityKind::ObjectProperty) || infer_property)
                {
                    AxiomKind::ObjectPropertyAssertion(
                        ObjectPropertyExpression::Property(ObjectProperty(iri(p))),
                        subject_individual(),
                        term_individual(t.object.as_ref())?,
                    )
                } else {
                    return None;
                }
            }
        };
        Some(kind.into())
    }

    /// Whether a subject is an entity other than an individual, or an ontology node:
    /// lenient mode reads a triple about it with an undeclared predicate as an
    /// annotation.
    fn annotation_like(&self, s: &NamedOrBlankNode) -> bool {
        if self.ontology_nodes.contains(s) {
            return true;
        }
        match s {
            NamedOrBlankNode::NamedNode(n) => {
                let k = self.typing.kinds(n.as_str());
                k.has(EntityKind::Class) || k.has(EntityKind::Datatype) || k.property().is_some()
            }
            NamedOrBlankNode::BlankNode(b) => self.reification_nodes.contains(b),
        }
    }
}

fn individual_of(s: &NamedOrBlankNode) -> Individual {
    match s {
        NamedOrBlankNode::NamedNode(n) => Individual::Named(NamedIndividual(n.clone())),
        NamedOrBlankNode::BlankNode(b) => {
            Individual::Anonymous(AnonymousIndividual::new(b.as_str()))
        }
    }
}

fn term_individual(t: TermRef<'_>) -> Option<Individual> {
    match t {
        TermRef::NamedNode(n) => Some(Individual::Named(NamedIndividual(n.into_owned()))),
        TermRef::BlankNode(b) => Some(Individual::Anonymous(AnonymousIndividual::new(b.as_str()))),
        _ => None,
    }
}

fn annotation_value(t: TermRef<'_>) -> Option<AnnotationValue> {
    match t {
        TermRef::NamedNode(n) => Some(AnnotationValue::Iri(n.into_owned())),
        TermRef::BlankNode(b) => Some(AnnotationValue::Anonymous(AnonymousIndividual::new(
            b.as_str(),
        ))),
        TermRef::Literal(l) => Some(AnnotationValue::Literal(Literal(l.into_owned()))),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// Whether a triple belongs to the terminology that a store ontology reads eagerly:
/// structural predicates, facets, `rdf:type` with a structural type, and the
/// predicates in `annotation_properties`. Its complement is what
/// [`Ontology::map_assertion`] maps.
pub fn is_terminological(t: &Triple, annotation_properties: &dyn Fn(&str) -> bool) -> bool {
    let p = t.predicate.as_str();
    if p == v::RDF_TYPE {
        return match &t.object {
            Term::NamedNode(o) => v::STRUCTURAL_TYPES.contains(&o.as_str()),
            // a class assertion with a class expression
            Term::BlankNode(_) => true,
            _ => false,
        };
    }
    v::STRUCTURAL_PREDICATES.contains(&p)
        || v::FACETS.contains(&p)
        || v::is_builtin_annotation_property(p)
        || annotation_properties(p)
}

/// Read an ontology from triples. `graph_of[i]` is the graph of `triples[i]`, and the
/// header is taken from the graphs in `primary` first.
pub fn read(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
) -> Ontology {
    read_scoped(triples, graph_of, primary, opts, Scope::All)
}

/// [`read`] with the axioms that `scope` selects.
pub(crate) fn read_scoped(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    scope: Scope,
) -> Ontology {
    read_inner(triples, graph_of, primary, opts, scope, false, None).expect("unlimited read")
}

/// Read RDF with an admission callback for parser allocations. The caller
/// accounts for the input vectors and their owned terms. A false return
/// stops allocation and discards the partial parse.
pub fn read_admitted(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    admit: &dyn Fn(usize) -> bool,
) -> Option<Ontology> {
    read_inner(
        triples,
        graph_of,
        primary,
        opts,
        Scope::All,
        false,
        Some(admit),
    )
}

/// [`read_admitted`] with a triple and its copies in other graphs read as one statement of
/// the first graph, as [`read_terminology_admitted`] reads them.
pub fn read_distinct_admitted(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    admit: &dyn Fn(usize) -> bool,
) -> Option<Ontology> {
    read_inner(
        triples,
        graph_of,
        primary,
        opts,
        Scope::All,
        true,
        Some(admit),
    )
}

/// Read just the terminology under the caller's admission. Each structural
/// root must be accounted for. Callers must reject a nonzero error count.
/// Repeated operands in a union or intersection reduce to the single
/// remaining operand. Disjoint properties require two distinct members.
pub fn read_terminology_admitted(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    admit: &dyn Fn(usize) -> bool,
) -> Option<Ontology> {
    read_inner(
        triples,
        graph_of,
        primary,
        opts,
        Scope::Terminology,
        true,
        Some(admit),
    )
}

/// Bound each structural list before copying any atoms. A repeated call
/// can share one long argument list across every position in a rule.
/// Leave malformed lists, including cycles, to the usual reader diagnostics.
fn swrl_list_too_long<'a>(
    idx: &Index<'a>,
    mut head: TermRef<'a>,
    limit: usize,
    admit: &dyn Fn(usize) -> bool,
) -> Option<bool> {
    // Keep the indices of the rest arcs on the stack. If the list goes
    // past the limit, one comparison with the prefix detects a cycle.
    let mut prefix = [0; 256];
    let mut arcs = prefix[..limit].iter_mut();
    loop {
        if !admit(0) {
            return None;
        }
        if matches!(head, TermRef::NamedNode(n) if n.as_str() == v::RDF_NIL) {
            return Some(false);
        }
        let Some((ri, rest)) = key_ref_of(head).and_then(|k| idx.one(k, v::RDF_REST)) else {
            return Some(false);
        };
        let Some(slot) = arcs.next() else {
            return Some(!prefix[..limit].contains(&ri));
        };
        *slot = ri;
        head = rest.as_ref();
    }
}

/// Read the rule subgraph selected by a forward reasoner. Its atom types
/// determine the kinds of named predicates even without OWL declarations.
/// Keep the same list, argument and DL-safety checks as a full ontology read.
/// The caller retains the input and the admission until it drops the rules.
/// A refusal returns no partial program.
#[doc(hidden)]
pub fn swrl_admitted(
    triples: &[Triple],
    admit: &dyn Fn(usize) -> bool,
) -> Option<Result<Vec<DlSafeRule>, &'static str>> {
    for t in triples {
        if !admit(triple_payload(t).checked_mul(8)?.checked_add(1024)?) {
            return None;
        }
    }
    let graphs = vec![0; triples.len()];
    let mut p = Parser::new(
        triples,
        &graphs,
        ReadOptions::default(),
        Scope::All,
        Some(admit),
    );
    for t in triples {
        if !p.admit(0) {
            return None;
        }
        let limit = match t.predicate.as_str() {
            v::SWRL_BODY | v::SWRL_HEAD => Some(256),
            v::SWRL_ARGUMENTS => Some(128),
            _ => None,
        };
        if let Some(limit) = limit
            && swrl_list_too_long(&p.idx, t.object.as_ref(), limit, admit)?
        {
            return Some(Err("SWRL rule exceeds the forward engine limit"));
        }
        let Term::NamedNode(n) = &t.object else {
            continue;
        };
        let kind = match t.predicate.as_str() {
            v::SWRL_CLASS_PREDICATE => EntityKind::Class,
            v::SWRL_DATA_RANGE => EntityKind::Datatype,
            v::OWL_INVERSE_OF => EntityKind::ObjectProperty,
            v::SWRL_PROPERTY_PREDICATE => {
                if p.idx
                    .has_type(t.subject.as_ref(), v::SWRL_DATAVALUED_PROPERTY_ATOM)
                    .is_some()
                {
                    EntityKind::DataProperty
                } else {
                    EntityKind::ObjectProperty
                }
            }
            _ => continue,
        };
        p.typing.infer(n.as_str(), kind);
    }
    p.swrl_rules();
    if !p.admit(0) {
        return None;
    }
    if p.dropped != 0 || p.diags.iter().any(|d| d.code == "malformed-swrl-rule") {
        return Some(Err("malformed or unsupported SWRL rule"));
    }
    if p.diags.iter().any(|d| d.code == "unsafe-rule") {
        return Some(Err("SWRL rule is not DL-safe"));
    }
    let mut rules = Vec::new();
    for ax in p.axioms.into_keys() {
        if !admit(0) {
            return None;
        }
        if let AxiomKind::DlSafeRule(rule) = ax.kind {
            rules.push(rule);
        }
    }
    Some(Ok(rules))
}

// Minimum hash tables and the reusable annotation vector for a nonempty read.
const PARSER_START: usize = 2048;

/// Reserve the borrowed postings and the first owned copy of flat terms.
/// The caller already owns the input. A subject posting (table growth and
/// a contiguous index range), shared predicate postings and flags fit in 256
/// bytes per row. Allow for a second key for typing or annotation subjects.
/// Keep the full structural allowance for lists, quoted terms, complex
/// expressions and diagnostics that can render a whole escaped RDF triple.
fn flat_bytes(t: &Triple, mode: Mode, scope: Scope) -> usize {
    let payload = triple_payload(t);
    let structural = || 1024usize.saturating_add(payload.saturating_mul(8));
    if mode == Mode::Strict || scope == Scope::Terminology || matches!(t.object, Term::Triple(_)) {
        return structural();
    }
    let flat = 256usize.saturating_add(payload);
    let restriction = || 512usize.saturating_add(payload.saturating_mul(2));
    match t.predicate.as_str() {
        v::RDF_TYPE => match &t.object {
            Term::NamedNode(n) if EntityKind::of_rdf_type(n.as_str()).is_some() => {
                flat.saturating_add(128 + key_payload(&t.subject))
            }
            Term::NamedNode(n) if n.as_str() == v::OWL_AXIOM => flat.saturating_add(128),
            Term::NamedNode(n) if n.as_str() == v::OWL_RESTRICTION => restriction(),
            _ => structural(),
        },
        v::RDFS_SUB_CLASS_OF => {
            if matches!(t.subject, NamedOrBlankNode::NamedNode(_))
                && matches!(t.object, Term::NamedNode(_))
            {
                flat
            } else {
                restriction()
            }
        }
        v::OWL_ON_PROPERTY | v::OWL_SOME_VALUES_FROM | v::OWL_ALL_VALUES_FROM => restriction(),
        v::OWL_ANNOTATED_SOURCE | v::OWL_ANNOTATED_PROPERTY | v::OWL_ANNOTATED_TARGET => flat,
        p if !matches!(t.object, Term::BlankNode(_))
            && (!v::is_reserved(p) || v::is_builtin_annotation_property(p)) =>
        {
            // User predicates can each require a separate posting.
            flat.saturating_add(128 + key_payload(&t.subject))
        }
        _ => structural(),
    }
}

fn read_inner(
    triples: Vec<Triple>,
    graph_of: Vec<u32>,
    primary: &[u32],
    opts: ReadOptions,
    scope: Scope,
    distinct: bool,
    admit: Option<&dyn Fn(usize) -> bool>,
) -> Option<Ontology> {
    let distinct = distinct || scope == Scope::Terminology;
    assert_eq!(triples.len(), graph_of.len());
    // Charge input-sized parser work before building any indexes. Axioms,
    // origins and structural expansion are charged as they are produced.
    if let Some(admit) = admit {
        for (i, group) in triples.chunks(256).enumerate() {
            let bytes = group
                .iter()
                .map(|triple| flat_bytes(triple, opts.mode, scope))
                .fold(if i == 0 { PARSER_START } else { 0 }, usize::saturating_add);
            if !admit(bytes) {
                return None;
            }
        }
    }
    let (triples, graph_of) = if distinct {
        // a triple and its copy in another graph are one statement of the terminology,
        // and two copies of a structure's triple would make it unreadable
        // Borrow the input while identifying duplicates. Keep the first graph
        // and compact both vectors in place once the borrowed keys are gone.
        let mut seen = FxHashSet::default();
        let unique: Vec<bool> = triples.iter().map(|t| seen.insert(t)).collect();
        drop(seen);
        let (mut triples, mut graph_of) = (triples, graph_of);
        let mut keep = unique.iter();
        triples.retain(|_| *keep.next().unwrap());
        let mut keep = unique.iter();
        graph_of.retain(|_| *keep.next().unwrap());
        (triples, graph_of)
    } else {
        (triples, graph_of)
    };
    let mut p = Parser::new(&triples, &graph_of, opts, scope, admit);
    p.run(primary);
    if p.refused.get() || (!p.axioms.is_empty() && !p.admit(0)) {
        return None;
    }
    let Parser {
        axioms,
        used,
        diags,
        dropped,
        errors,
        typing,
        headers,
        rind,
        onodes,
        ..
    } = p;
    let mut header = None;
    let mut others = Vec::new();
    for (g, _, h, primary_header) in headers {
        if primary_header && header.is_none() {
            header = Some((g, h));
        } else {
            others.push((g, h));
        }
    }
    let rind: FxHashSet<BlankNode> = rind.into_iter().map(BlankNodeRef::into_owned).collect();
    let onodes: FxHashSet<NamedOrBlankNode> = onodes
        .into_iter()
        .map(NamedOrBlankNodeRef::into_owned)
        .collect();
    let unmapped = (0..triples.len()).filter(|i| !used[*i]).collect();
    let (header_graph, header) = match header {
        Some((g, h)) => (Some(g), h),
        None => (None, Header::default()),
    };
    Some(Ontology {
        header,
        header_graph,
        other_headers: others,
        axioms,
        triples,
        graph_of,
        unmapped,
        diagnostics: diags,
        diagnostics_dropped: dropped,
        error_count: errors,
        typing,
        mode: opts.mode,
        terminology_only: opts.terminology_only,
        reification_nodes: rind,
        ontology_nodes: onodes,
    })
}

/// Read the triples of one graph.
pub fn read_graph(triples: impl IntoIterator<Item = Triple>, opts: ReadOptions) -> Ontology {
    let triples: Vec<Triple> = triples.into_iter().collect();
    let n = triples.len();
    read(triples, vec![0; n], &[0], opts)
}

/// [`read_graph`] with the axioms that `scope` selects.
#[cfg(test)]
pub(crate) fn read_graph_scoped(
    triples: impl IntoIterator<Item = Triple>,
    opts: ReadOptions,
    scope: Scope,
) -> Ontology {
    let triples: Vec<Triple> = triples.into_iter().collect();
    let n = triples.len();
    read_scoped(triples, vec![0; n], &[0], opts, scope)
}

/// A parsed structure and the triples it consumes.
#[derive(Clone, Debug)]
struct Parsed<T> {
    value: T,
    triples: Vec<usize>,
}

fn term_payload(mut term: &Term) -> usize {
    let mut nested = 0usize;
    loop {
        let bytes = match term {
            Term::NamedNode(iri) => iri.as_str().len(),
            Term::BlankNode(node) => node.as_str().len(),
            Term::Literal(lit) => literal_payload(lit),
            Term::Triple(triple) => {
                nested = nested.saturating_add(size_of::<Triple>() + triple_head_payload(triple));
                term = &triple.object;
                continue;
            }
        };
        return nested.saturating_add(bytes);
    }
}

fn literal_payload(lit: &oxrdf::Literal) -> usize {
    lit.value().len() + lit.datatype().as_str().len() + lit.language().map_or(0, str::len)
}

fn key_payload(key: &Key) -> usize {
    match key {
        NamedOrBlankNode::NamedNode(iri) => iri.as_str().len(),
        NamedOrBlankNode::BlankNode(node) => node.as_str().len(),
    }
}

fn triple_head_payload(triple: &Triple) -> usize {
    key_payload(&triple.subject) + triple.predicate.as_str().len()
}

#[doc(hidden)]
pub fn triple_payload(triple: &Triple) -> usize {
    triple_head_payload(triple) + term_payload(&triple.object)
}

type Key = NamedOrBlankNode;
type KeyRef<'a> = NamedOrBlankNodeRef<'a>;

fn key_ref_of(t: TermRef<'_>) -> Option<KeyRef<'_>> {
    match t {
        TermRef::NamedNode(n) => Some(NamedOrBlankNodeRef::NamedNode(n)),
        TermRef::BlankNode(b) => Some(NamedOrBlankNodeRef::BlankNode(b)),
        _ => None,
    }
}

fn term_ref_of(k: KeyRef<'_>) -> TermRef<'_> {
    match k {
        NamedOrBlankNodeRef::NamedNode(n) => TermRef::NamedNode(n),
        NamedOrBlankNodeRef::BlankNode(b) => TermRef::BlankNode(b),
    }
}

/// Compare two subject keys in the exact order of their `Display` strings (`<{iri}>` / `_:{id}`)
/// without allocating.
fn cmp_key_display(a: KeyRef<'_>, b: KeyRef<'_>) -> std::cmp::Ordering {
    match (a, b) {
        (NamedOrBlankNodeRef::NamedNode(a), NamedOrBlankNodeRef::NamedNode(b)) => {
            let ab = a.as_str().as_bytes();
            let bb = b.as_str().as_bytes();
            let min = ab.len().min(bb.len());
            ab[..min]
                .cmp(&bb[..min])
                .then_with(|| {
                    let a_next = ab.get(min).copied().unwrap_or(b'>');
                    let b_next = bb.get(min).copied().unwrap_or(b'>');
                    a_next.cmp(&b_next)
                })
                .then_with(|| ab.len().cmp(&bb.len()))
        }
        (NamedOrBlankNodeRef::BlankNode(a), NamedOrBlankNodeRef::BlankNode(b)) => {
            a.as_str().cmp(b.as_str())
        }
        (NamedOrBlankNodeRef::NamedNode(_), NamedOrBlankNodeRef::BlankNode(_)) => {
            std::cmp::Ordering::Less
        }
        (NamedOrBlankNodeRef::BlankNode(_), NamedOrBlankNodeRef::NamedNode(_)) => {
            std::cmp::Ordering::Greater
        }
    }
}

/// A single contiguous posting array. The first pass counts selected triples
/// and assigns each key a disjoint range. The second fills those ranges in
/// input order, so repeated triples retain their original graph and origin.
/// Use native offsets throughout, as in Origin and the diagnostic API.
struct Postings<K> {
    rows: FxHashMap<K, std::ops::Range<usize>>,
    ids: Vec<usize>,
}

impl<K: Eq + std::hash::Hash> Postings<K> {
    fn build<'a>(t: &'a [Triple], key: impl Fn(&'a Triple) -> Option<K>) -> Self {
        let mut rows = FxHashMap::default();
        for k in t.iter().filter_map(&key) {
            rows.entry(k).or_insert(0..0).end += 1;
        }
        let mut len = 0;
        for row in rows.values_mut() {
            let count = row.end;
            *row = len..len;
            len += count;
        }
        let mut ids = vec![0; len];
        for (i, tr) in t.iter().enumerate() {
            if let Some(k) = key(tr) {
                let row = rows.get_mut(&k).unwrap();
                ids[row.end] = i;
                row.end += 1;
            }
        }
        Self { rows, ids }
    }

    fn get<Q: Eq + std::hash::Hash + ?Sized>(&self, key: &Q) -> &[usize]
    where
        K: std::borrow::Borrow<Q>,
    {
        self.rows
            .get(key)
            .map_or(&[], |range| &self.ids[range.clone()])
    }
}

/// Immutable borrowed posting indexes over the input triples.
struct Index<'a> {
    t: &'a [Triple],
    g: &'a [u32],
    by_s: OnceCell<Postings<KeyRef<'a>>>,
    by_p: Postings<&'a str>,
    /// References through annotatedSource and annotatedTarget do not count.
    refs: OnceCell<Postings<BlankNodeRef<'a>>>,
}

impl<'a> Index<'a> {
    fn new(t: &'a [Triple], g: &'a [u32], mode: Mode) -> Self {
        let by_p = Postings::build(t, |tr| {
            let p = tr.predicate.as_str();
            // Only lenient property inference probes arbitrary predicates.
            (mode == Mode::Lenient || matches!(p, v::RDF_TYPE | v::OWL_ANNOTATED_PROPERTY))
                .then_some(p)
        });
        Index {
            t,
            g,
            by_p,
            by_s: OnceCell::new(),
            refs: OnceCell::new(),
        }
    }

    fn blank_refs(&self) -> &Postings<BlankNodeRef<'a>> {
        self.refs.get_or_init(|| {
            Postings::build(self.t, |tr| match &tr.object {
                Term::BlankNode(b)
                    if !matches!(
                        tr.predicate.as_str(),
                        v::OWL_ANNOTATED_SOURCE | v::OWL_ANNOTATED_TARGET
                    ) =>
                {
                    Some(b.as_ref())
                }
                _ => None,
            })
        })
    }

    fn pred(&self, p: &str) -> &[usize] {
        self.by_p.get(p)
    }

    fn about<'b>(&'b self, s: KeyRef<'b>) -> &'b [usize] {
        self.by_s
            .get_or_init(|| Postings::build(self.t, |tr| Some(tr.subject.as_ref())))
            .get(&s)
    }

    /// The triples `s p ?o`.
    fn sp<'b>(&'b self, s: KeyRef<'b>, p: &'b str) -> impl Iterator<Item = usize> + 'b {
        self.about(s)
            .iter()
            .copied()
            .filter(move |i| self.t[*i].predicate.as_str() == p)
    }

    fn has_sp(&self, s: KeyRef<'_>, p: &str) -> bool {
        self.sp(s, p).next().is_some()
    }

    /// The single predicate from `candidates` present on `s`; `None` if zero or more than one.
    fn unique_pred<'p>(&self, s: KeyRef<'_>, candidates: &[&'p str]) -> Option<&'p str> {
        let mut found = None;
        for &p in candidates {
            if self.has_sp(s, p) {
                if found.is_some() {
                    return None;
                }
                found = Some(p);
            }
        }
        found
    }

    /// The single object of `s p ?o`; `None` when there is none or several.
    fn one(&self, s: KeyRef<'_>, p: &str) -> Option<(usize, &'a Term)> {
        let mut it = self.sp(s, p);
        let i = it.next()?;
        if it.next().is_some() {
            return None;
        }
        Some((i, &self.t[i].object))
    }

    fn has_type(&self, s: KeyRef<'_>, ty: &str) -> Option<usize> {
        self.about(s).iter().copied().find(|i| {
            let tr = &self.t[*i];
            tr.predicate.as_str() == v::RDF_TYPE
                && matches!(&tr.object, Term::NamedNode(o) if o.as_str() == ty)
        })
    }

    /// The number of triples that use blank node `b` as their object.
    fn ref_count(&self, b: BlankNodeRef<'_>) -> usize {
        self.blank_refs().get(&b).len()
    }

    fn ref_triples<'b>(&'b self, b: BlankNodeRef<'b>) -> &'b [usize] {
        self.blank_refs().get(&b)
    }

    fn graph_of_triples(&self, ts: &[usize]) -> u32 {
        ts.first().map_or(0, |i| self.g[*i])
    }
}

/// Pure decisions for named roots after the global typing and annotation
/// passes. These tags borrow no parser state and require no owned IRIs.
#[derive(Clone, Copy)]
enum FlatRoot {
    Other,
    Declaration(EntityKind),
    SubClass,
}

fn flat_roots(t: &[Triple], typing: &Typing, tags: &mut [FlatRoot]) {
    let declarations = !typing.is(v::RDF_TYPE, EntityKind::AnnotationProperty);
    let subclasses = !typing.is(v::RDFS_SUB_CLASS_OF, EntityKind::AnnotationProperty);
    let mut last = None;
    for (tr, tag) in t.iter().zip(tags) {
        let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&tr.subject, &tr.object) else {
            continue;
        };
        match tr.predicate.as_str() {
            v::RDF_TYPE if declarations => {
                if let Some(k) = EntityKind::of_rdf_type(o.as_str()) {
                    *tag = FlatRoot::Declaration(k);
                }
            }
            v::RDFS_SUB_CLASS_OF if subclasses => {
                if last != Some(s) {
                    if !typing.is(s.as_str(), EntityKind::Class) {
                        continue;
                    }
                    last = Some(s);
                }
                if typing.is(o.as_str(), EntityKind::Class) {
                    *tag = FlatRoot::SubClass;
                }
            }
            _ => {}
        }
    }
}

struct Parser<'a> {
    idx: Index<'a>,
    admission: Option<&'a dyn Fn(usize) -> bool>,
    refused: std::cell::Cell<bool>,
    inference_steps: std::cell::Cell<u8>,
    opts: ReadOptions,
    strict: bool,
    used: Vec<bool>,
    /// main triples consumed by an annotated axiom, which another `owl:Axiom` node may
    /// annotate again
    annotated_main: FxHashSet<usize>,
    typing: Typing,
    ce_memo: FxHashMap<BlankNodeRef<'a>, Option<Parsed<ClassExpression>>>,
    dr_memo: FxHashMap<BlankNodeRef<'a>, Option<Parsed<DataRange>>>,
    /// parsing in progress, to stop on cycles
    active: FxHashSet<BlankNodeRef<'a>>,
    nesting_reported: bool,
    /// the depth of each class expression and each data range read, to bound
    /// expressions built from memoized ones
    depth: [FxHashMap<BlankNodeRef<'a>, usize>; 2],
    /// the deepest child of each expression being read
    frames: Vec<usize>,
    depth_failures: usize,
    shared_warned: FxHashSet<BlankNodeRef<'a>>,
    axioms: BTreeMap<Axiom, Vec<Origin>>,
    commits: usize,
    diags: Vec<Diagnostic>,
    dropped: usize,
    errors: usize,
    headers: Vec<(u32, KeyRef<'a>, Header, bool)>,
    rind: FxHashSet<BlankNodeRef<'a>>,
    onodes: FxHashSet<KeyRef<'a>>,
    /// the annotation triples by subject (Table 10), and the `owl:Annotation` nodes by
    /// (source, property, target)
    ann_triples: FxHashMap<KeyRef<'a>, Vec<usize>>,
    ann_nodes: FxHashMap<(KeyRef<'a>, &'a str, TermRef<'a>), Vec<BlankNodeRef<'a>>>,
    /// a read of the terminology ([`Scope::Terminology`])
    terms: bool,
    /// in a read of the terminology: the roots, the triples they reach through blank
    /// nodes (the roots included), and the roots that an axiom accounts for
    roots: Vec<bool>,
    reach: Vec<bool>,
    accounted: Vec<bool>,
}

impl<'a> Parser<'a> {
    fn new(
        t: &'a [Triple],
        g: &'a [u32],
        opts: ReadOptions,
        scope: Scope,
        admission: Option<&'a dyn Fn(usize) -> bool>,
    ) -> Parser<'a> {
        let idx = Index::new(t, g, opts.mode);
        Parser {
            idx,
            admission,
            refused: std::cell::Cell::new(false),
            inference_steps: std::cell::Cell::new(0),
            opts,
            strict: opts.mode == Mode::Strict,
            used: vec![false; t.len()],
            annotated_main: FxHashSet::default(),
            typing: Typing {
                mode: opts.mode,
                ..Default::default()
            },
            ce_memo: FxHashMap::default(),
            dr_memo: FxHashMap::default(),
            active: FxHashSet::default(),
            nesting_reported: false,
            depth: [FxHashMap::default(), FxHashMap::default()],
            frames: Vec::new(),
            depth_failures: 0,
            shared_warned: FxHashSet::default(),
            axioms: BTreeMap::new(),
            commits: 0,
            diags: Vec::new(),
            dropped: 0,
            errors: 0,
            headers: Vec::new(),
            rind: FxHashSet::default(),
            onodes: FxHashSet::default(),
            ann_triples: FxHashMap::default(),
            ann_nodes: FxHashMap::default(),
            terms: scope == Scope::Terminology,
            roots: Vec::new(),
            reach: Vec::new(),
            accounted: Vec::new(),
        }
    }

    fn admit(&self, bytes: usize) -> bool {
        if self.refused.get() {
            return false;
        }
        let ok = self.admission.is_none_or(|admit| admit(bytes));
        self.refused.set(!ok);
        ok
    }

    fn diag(
        &mut self,
        severity: Severity,
        code: &'static str,
        message: String,
        triples: Vec<usize>,
    ) {
        let max = if self.opts.max_diagnostics == 0 {
            1000
        } else {
            self.opts.max_diagnostics
        };
        if severity == Severity::Error {
            self.errors += 1;
        }
        if self.diags.len() >= max {
            self.dropped += 1;
            return;
        }
        self.diags.push(Diagnostic {
            severity,
            code,
            message,
            triples,
        });
    }

    fn warn(&mut self, code: &'static str, message: String, triples: Vec<usize>) {
        self.diag(Severity::Warning, code, message, triples);
    }

    /// A memoized expression at `b`, unless using it here would nest the expression
    /// being read deeper than [`MAX_NESTING`].
    fn reuse<T>(&mut self, b: BlankNodeRef<'a>, g: Grammar, m: Option<T>) -> Option<T> {
        let d = self.depth[g as usize].get(&b).copied().unwrap_or(1);
        if self.active.len() + d > MAX_NESTING {
            self.too_deep(b);
            return None;
        }
        self.note_depth(d);
        m
    }

    /// Start reading the expression at `b`: the count of depth failures so far, or
    /// `None` when `b` is already being read or the expression is too deep.
    fn enter(&mut self, b: BlankNodeRef<'a>) -> Option<usize> {
        if self.active.len() >= MAX_NESTING {
            self.too_deep(b);
            return None;
        }
        if !self.active.insert(b) {
            return None;
        }
        self.frames.push(0);
        Some(self.depth_failures)
    }

    /// Finish reading the expression at `b`, recording its depth. Whether its result
    /// may be memoized: a failure that only the depth limit caused depends on where the
    /// expression was reached from, so it is not.
    fn leave(&mut self, b: BlankNodeRef<'a>, g: Grammar, failures: usize, ok: bool) -> bool {
        let inner = self.frames.pop().unwrap_or(0);
        self.active.remove(&b);
        if !ok && self.depth_failures != failures {
            return false;
        }
        let d = inner + 1;
        self.depth[g as usize].insert(b, d);
        self.note_depth(d);
        true
    }

    fn note_depth(&mut self, d: usize) {
        if let Some(top) = self.frames.last_mut() {
            *top = (*top).max(d);
        }
    }

    /// An expression nested deeper than [`MAX_NESTING`]: it stays unmapped, once
    /// reported, so that a long chain of blank nodes cannot exhaust the stack.
    fn too_deep(&mut self, b: BlankNodeRef<'_>) {
        self.depth_failures += 1;
        if !self.nesting_reported {
            self.nesting_reported = true;
            self.diag(
                Severity::Error,
                "nesting",
                format!(
                    "the expression at _:{} is nested more than {MAX_NESTING} levels deep and is not read",
                    b.as_str()
                ),
                Vec::new(),
            );
        }
    }

    // ---------------------------------------------------------------- the run ------

    fn run(&mut self, primary: &[u32]) {
        if self.terms {
            self.find_roots();
        }
        self.header(primary);
        self.compat();
        self.declarations();
        if self.refused.get() {
            return;
        }
        if !self.strict {
            self.infer();
            if self.refused.get() {
                return;
            }
        }
        self.reification_nodes();
        // Only lenient mode has a complete predicate directory. When
        // there are no annotation predicates or reification nodes, none
        // of the three mapping passes can consume an input triple.
        if self.strict || !self.rind.is_empty() || self.idx.by_p.rows.keys().any(|p| self.is_ap(p))
        {
            self.annotations();
            if self.refused.get() {
                return;
            }
            self.annotated_axioms();
            if self.refused.get() {
                return;
            }
            self.blank_axioms();
        }
        if self.refused.get() {
            return;
        }
        self.swrl_rules();
        if self.refused.get() {
            return;
        }
        self.plain_axioms();
        if self.refused.get() {
            return;
        }
        self.annotation_assertions();
        if self.refused.get() {
            return;
        }
        self.header_annotations();
        if self.refused.get() {
            return;
        }
        if self.terms {
            let lost: Vec<usize> = (0..self.idx.t.len())
                .filter(|i| self.roots[*i] && !self.accounted[*i])
                .collect();
            for i in lost {
                let msg = format!(
                    "the triple {} of the terminology maps to no axiom, so an axiom would be left out",
                    self.idx.t[i]
                );
                self.diag(Severity::Error, "unmapped", msg, vec![i]);
            }
        }
        if self.terms {
            // a structure a root reaches but no axiom read whole, such as a restriction
            // with an `owl:intersectionOf` beside its property: an axiom read from part of
            // it would not be the axiom the graph states
            let partial: Vec<usize> = (0..self.idx.t.len())
                .filter(|i| self.reach[*i] && !self.roots[*i] && !self.used[*i])
                // a declaration or a type such as `owl:Class` on a structure says nothing
                // the axiom needs, which a lenient read repairs
                .filter(|i| {
                    self.strict
                        || matches!(
                            role_of(&self.idx.t[*i]),
                            Some(Role::RootIfNamed | Role::Assertion)
                        )
                })
                .collect();
            for i in partial {
                let msg = format!(
                    "the triple {} of a terminology structure is not part of the axiom read from it",
                    self.idx.t[i]
                );
                self.diag(Severity::Error, "unmapped", msg, vec![i]);
            }
        } else if self.strict {
            let unmapped: Vec<usize> = (0..self.idx.t.len()).filter(|i| !self.used[*i]).collect();
            for i in unmapped {
                let msg = format!("the triple {} maps to no axiom", self.idx.t[i]);
                self.diag(Severity::Error, "unmapped", msg, vec![i]);
            }
        }
    }

    /// The roots of a read of the terminology and the triples they reach: from each root,
    /// the triples about its blank subject and, through blank objects, the triples about
    /// each blank node it reaches. A structure that no root reaches is orphan support.
    fn find_roots(&mut self) {
        let n = self.idx.t.len();
        self.roots = (0..n)
            .map(|i| is_terminology_root(&self.idx.t[i]))
            .collect();
        self.reach = self.roots.clone();
        self.accounted = vec![false; n];
        let mut seen: FxHashSet<BlankNodeRef<'a>> = FxHashSet::default();
        let mut queue: Vec<BlankNodeRef<'a>> = Vec::new();
        for i in (0..n).filter(|i| self.roots[*i]) {
            let tr = &self.idx.t[i];
            if let NamedOrBlankNode::BlankNode(b) = &tr.subject {
                queue.push(b.as_ref());
            }
            if let Term::BlankNode(b) = &tr.object {
                queue.push(b.as_ref());
            }
        }
        while let Some(b) = queue.pop() {
            if !seen.insert(b) {
                continue;
            }
            let k = KeyRef::BlankNode(b);
            for &j in self.idx.about(k) {
                if matches!(
                    role_of(&self.idx.t[j]),
                    None | Some(Role::Assertion | Role::Header)
                ) {
                    continue;
                }
                self.reach[j] = true;
                if let Term::BlankNode(o) = &self.idx.t[j].object
                    && !seen.contains(&o.as_ref())
                {
                    queue.push(o.as_ref());
                }
            }
        }
        // An assertion may point into a terminology list. Only incoming
        // references within the terminology count toward list sharing.
        let _ = self.idx.blank_refs();
        let postings = self.idx.refs.get_mut().unwrap();
        for row in postings.rows.values_mut() {
            let mut write = row.start;
            for j in row.clone() {
                let i = postings.ids[j];
                if self.reach[i] {
                    postings.ids[write] = i;
                    write += 1;
                }
            }
            row.end = write;
        }
    }

    /// In a read of the terminology, record that an axiom of `kind` was read from the
    /// triple `root`. An axiom that accounts for a root from a triple that is not one
    /// means the roots are not classified as the mapping reads them, and fails the read.
    fn account(&mut self, root: usize, kind: &AxiomKind) {
        if !self.terms || !accounts_for_root(kind) {
            return;
        }
        if self.roots[root] {
            self.accounted[root] = true;
        } else {
            let msg = format!(
                "the triple {} maps to an axiom of the terminology but is not classified as its root",
                self.idx.t[root]
            );
            self.diag(Severity::Error, "unclassified", msg, vec![root]);
        }
    }

    /// Table 4: the ontology headers.
    fn header(&mut self, primary: &[u32]) {
        let mut nodes: Vec<(bool, KeyRef<'a>, usize)> = Vec::new();
        for &i in self.idx.pred(v::RDF_TYPE) {
            if matches!(&self.idx.t[i].object, Term::NamedNode(o) if o.as_str() == v::OWL_ONTOLOGY)
            {
                let s = self.idx.t[i].subject.as_ref();
                // the same node can be typed in several graphs
                self.used[i] = true;
                if !nodes.iter().any(|(_, k, _)| *k == s) {
                    nodes.push((!primary.contains(&self.idx.g[i]), s, i));
                }
            }
        }
        // An ontology node that another ontology node points to in a primary graph,
        // such as the object of owl:priorVersion, describes another ontology and is
        // not a candidate for the header.
        let pointed: Vec<bool> = nodes
            .iter()
            .map(|(_, k, _)| {
                let o = term_ref_of(*k);
                nodes.iter().any(|(_, other, _)| {
                    *other != *k
                        && self.idx.about(*other).iter().any(|i| {
                            self.idx.t[*i].object.as_ref() == o && primary.contains(&self.idx.g[*i])
                        })
                })
            })
            .collect();
        let mut nodes: Vec<(bool, KeyRef<'a>, usize)> = nodes
            .into_iter()
            .zip(pointed)
            .map(|((other, k, i), p)| (other || p, k, i))
            .collect();
        // candidates first, then by term order (tie-break by first-seen triple index)
        nodes.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| cmp_key_display(a.1, b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let primaries = nodes.iter().filter(|n| !n.0).count();
        if primaries > 1 {
            let extra: Vec<usize> = nodes.iter().filter(|n| !n.0).map(|n| n.2).collect();
            self.warn(
                "header",
                format!(
                    "{primaries} ontology nodes in the graphs read; the header is {}",
                    nodes[0].1
                ),
                extra,
            );
        }
        for (other, node, ti) in nodes {
            self.used[ti] = true;
            let mut h = Header {
                iri: match node {
                    NamedOrBlankNodeRef::NamedNode(n) => Some(n.into_owned()),
                    NamedOrBlankNodeRef::BlankNode(_) => None,
                },
                ..Default::default()
            };
            for i in self.idx.sp(node, v::OWL_VERSION_IRI) {
                if let Term::NamedNode(n) = &self.idx.t[i].object
                    && h.iri.is_some()
                    && h.version_iri.is_none()
                {
                    h.version_iri = Some(n.clone());
                    self.used[i] = true;
                }
            }
            for i in self.idx.sp(node, v::OWL_IMPORTS) {
                if let Term::NamedNode(n) = &self.idx.t[i].object {
                    h.imports.insert(n.clone());
                    self.used[i] = true;
                }
            }
            self.onodes.insert(node);
            self.headers.push((self.idx.g[ti], node, h, !other));
        }
    }

    /// Tables 5 and 6: the triples removed and the declarations added for OWL 1.
    fn compat(&mut self) {
        // Do not build postings for every subject just to prove the absence
        // of restrictions on a flat class taxonomy.
        let restrictions = self.idx.pred(v::RDF_TYPE).iter().any(|&i| {
            matches!(&self.idx.t[i].object, Term::NamedNode(n) if n.as_str() == v::OWL_RESTRICTION)
        });
        for &i in self.idx.pred(v::RDF_TYPE) {
            let tr = &self.idx.t[i];
            let Term::NamedNode(o) = &tr.object else {
                continue;
            };
            let s = tr.subject.as_ref();
            let remove = match o.as_str() {
                v::RDFS_CLASS => [
                    v::OWL_CLASS,
                    v::RDFS_DATATYPE,
                    v::OWL_DATA_RANGE,
                    v::OWL_RESTRICTION,
                ]
                .iter()
                .any(|t| self.idx.has_type(s, t).is_some()),
                v::OWL_CLASS => restrictions && self.idx.has_type(s, v::OWL_RESTRICTION).is_some(),
                v::RDF_PROPERTY => [
                    v::OWL_OBJECT_PROPERTY,
                    v::OWL_FUNCTIONAL_PROPERTY,
                    v::OWL_INVERSE_FUNCTIONAL_PROPERTY,
                    v::OWL_TRANSITIVE_PROPERTY,
                    v::OWL_DATATYPE_PROPERTY,
                    v::OWL_ANNOTATION_PROPERTY,
                    v::OWL_ONTOLOGY_PROPERTY,
                ]
                .iter()
                .any(|t| self.idx.has_type(s, t).is_some()),
                v::RDF_LIST => self.idx.has_sp(s, v::RDF_FIRST) && self.idx.has_sp(s, v::RDF_REST),
                _ => false,
            };
            if remove {
                self.used[i] = true;
            }
        }
    }

    /// Table 7 with Table 6's additions: the declared kinds of IRIs, and the
    /// declarations Table 6 implies.
    fn declarations(&mut self) {
        let rdf_type_len = self.idx.pred(v::RDF_TYPE).len();
        for pos in 0..rdf_type_len {
            if self.refused.get() {
                return;
            }
            let i = self.idx.pred(v::RDF_TYPE)[pos];
            let tr = &self.idx.t[i];
            let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&tr.subject, &tr.object)
            else {
                continue;
            };
            let kind = match o.as_str() {
                v::OWL_ONTOLOGY_PROPERTY => Some(EntityKind::AnnotationProperty),
                v::OWL_INVERSE_FUNCTIONAL_PROPERTY
                | v::OWL_TRANSITIVE_PROPERTY
                | v::OWL_SYMMETRIC_PROPERTY => {
                    // Table 6 adds the declaration; the triple itself stays for the axiom
                    self.typing
                        .declared
                        .entry(s.as_str().to_string())
                        .or_default()
                        .add(EntityKind::ObjectProperty);
                    let ax =
                        Axiom::declaration(Entity::of_kind(EntityKind::ObjectProperty, s.clone()));
                    let g = self.idx.g[i];
                    self.insert_axiom(
                        ax,
                        Origin {
                            graph: g,
                            triples: Vec::new(),
                            main: None,
                        },
                    );
                    None
                }
                o => EntityKind::of_rdf_type(o),
            };
            if let Some(k) = kind {
                self.typing
                    .declared
                    .entry(s.as_str().to_string())
                    .or_default()
                    .add(k);
            }
        }
        // A reification is not evidence for an absent declaration. The main
        // triple, if present, has already been processed above.
        // Preserve the recovery behaviour of ordinary reads.
        if !self.terms {
            // declarations that only an owl:Axiom node states
            for &i in self.idx.pred(v::OWL_ANNOTATED_PROPERTY) {
                if !matches!(&self.idx.t[i].object, Term::NamedNode(p) if p.as_str() == v::RDF_TYPE)
                {
                    continue;
                }
                let x = self.idx.t[i].subject.as_ref();
                if let (Some((_, Term::NamedNode(s))), Some((_, Term::NamedNode(o)))) = (
                    self.idx.one(x, v::OWL_ANNOTATED_SOURCE),
                    self.idx.one(x, v::OWL_ANNOTATED_TARGET),
                ) && let Some(k) = EntityKind::of_rdf_type(o.as_str())
                {
                    self.typing
                        .declared
                        .entry(s.as_str().to_string())
                        .or_default()
                        .add(k);
                }
            }
        }
        // remove implied declarations that an explicit declaration repeats
        let idx = &self.idx;
        self.axioms.retain(|ax, _| {
            !matches!(
                &ax.kind,
                AxiomKind::Declaration(e)
                    if idx
                        .has_type(KeyRef::NamedNode(e.iri().as_ref()), v::OWL_OBJECT_PROPERTY)
                        .is_some()
            )
        });
    }

    /// Share the counter across waves, nested posting scans and warning samples.
    fn inference_step(&self) -> bool {
        if self.refused.get() {
            return false;
        }
        let steps = self.inference_steps.get().wrapping_add(1);
        self.inference_steps.set(steps);
        !steps.is_multiple_of(32) || self.admit(0)
    }

    /// Count rejected postings too, including a long scan for an absent filler.
    fn inference_objects<'b>(
        &'b self,
        s: KeyRef<'b>,
        p: &'b str,
    ) -> impl Iterator<Item = &'a Term> + 'b {
        self.idx
            .about(s)
            .iter()
            .take_while(|_| self.inference_step())
            .filter_map(move |&i| {
                let t = &self.idx.t[i];
                (t.predicate.as_str() == p).then_some(&t.object)
            })
    }

    fn inference_one(&self, s: KeyRef<'_>, p: &str) -> Option<&'a Term> {
        let mut objects = self.inference_objects(s, p);
        let first = objects.next()?;
        (objects.next().is_none() && !self.refused.get()).then_some(first)
    }

    fn inference_type(&self, s: KeyRef<'_>, ty: &str) -> bool {
        self.inference_objects(s, v::RDF_TYPE)
            .any(|t| matches!(t, Term::NamedNode(n) if n.as_str() == ty))
    }

    /// Lenient typing of undeclared IRIs from their use.
    fn infer(&mut self) {
        if !self.admit(0) {
            return;
        }
        // Class membership is unambiguous here, even for reserved vocabulary
        // such as rdf:Statement. Establish it before rules that inspect fillers.
        // A property list alone cannot distinguish object from data properties.
        for &i in self.idx.pred(v::OWL_MEMBERS) {
            if !self.inference_step() {
                return;
            }
            let tr = &self.idx.t[i];
            if (self.terms && !self.reach[i])
                || !matches!(tr.subject, NamedOrBlankNode::BlankNode(_))
                || !self.inference_type(tr.subject.as_ref(), v::OWL_ALL_DISJOINT_CLASSES)
            {
                continue;
            }
            for item in self.list_items_loose(tr.object.as_ref()) {
                if !self.inference_step() {
                    return;
                }
                let TermRef::NamedNode(n) = item else {
                    continue;
                };
                let iri = n.as_str();
                let kinds = self.typing.kinds(iri);
                // rdf:Statement is an RDF class used in imported closures.
                // Do not reinterpret reserved syntax such as rdf:type as a class.
                if (!v::is_reserved(iri) || iri == oxrdf::vocab::rdf::STATEMENT.as_str())
                    && !kinds.has(EntityKind::Class)
                    && !kinds.has(EntityKind::Datatype)
                {
                    if !self.admit(160 + iri.len()) {
                        return;
                    }
                    self.typing
                        .inferred
                        .entry(iri.to_owned())
                        .or_default()
                        .add(EntityKind::Class);
                }
            }
        }
        let mut incident: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
        let mut pending = FxHashMap::default();
        let mut defaults = Vec::new();
        let mut annotations = FxHashSet::default();
        for (i, tr) in self.idx.t.iter().enumerate() {
            if !self.inference_step() {
                return;
            }
            if self.terms && !self.reach[i] {
                continue;
            }
            // Avoid scanning every outgoing edge for each predicate use on
            // a high-degree annotation subject.
            if tr.predicate.as_str() == v::RDF_TYPE
                && let Term::NamedNode(ty) = &tr.object
                && (ty.as_str() == v::OWL_ONTOLOGY
                    || matches!(tr.subject, NamedOrBlankNode::BlankNode(_))
                        && matches!(
                            ty.as_str(),
                            v::OWL_AXIOM
                                | v::OWL_ANNOTATION
                                | v::OWL_ALL_DISJOINT_CLASSES
                                | v::OWL_ALL_DISJOINT_PROPERTIES
                                | v::OWL_ALL_DIFFERENT
                                | v::OWL_NEGATIVE_PROPERTY_ASSERTION
                                | v::SWRL_IMP
                        ))
            {
                if !self.admit(192) {
                    return;
                }
                annotations.insert(tr.subject.as_ref());
            }
            // Only these rules depend on inferred kinds. Each accepted kind
            // wakes its incident rules once, including on cyclic graphs.
            let p = tr.predicate.as_str();
            let o = tr.object.as_ref();
            let mut watch = |term: TermRef<'a>| {
                if let TermRef::NamedNode(n) = term
                    && self.admit(256)
                {
                    incident.entry(n.as_str()).or_default().push(i);
                }
            };
            match p {
                v::RDFS_SUB_PROPERTY_OF
                | v::OWL_EQUIVALENT_PROPERTY
                | v::OWL_PROPERTY_DISJOINT_WITH
                | v::RDFS_RANGE
                | v::OWL_EQUIVALENT_CLASS => {
                    watch(term_ref_of(tr.subject.as_ref()));
                    watch(o);
                }
                v::OWL_ON_PROPERTY => {
                    watch(o);
                    for f in [v::OWL_SOME_VALUES_FROM, v::OWL_ALL_VALUES_FROM] {
                        if let Some(filler) = self.inference_one(tr.subject.as_ref(), f) {
                            watch(filler.as_ref());
                        }
                    }
                }
                _ => {}
            }
            if self.refused.get() {
                return;
            }
            if matches!(
                p,
                v::OWL_EQUIVALENT_CLASS | v::OWL_ON_PROPERTY | v::RDFS_DOMAIN
            ) {
                if !self.admit(32) {
                    return;
                }
                defaults.push(i);
            }
            self.infer_from(i, &mut pending, false);
            if self.refused.get() {
                return;
            }
        }
        // A functional property can be either object or data, but never an
        // annotation. Protect its component before the first structural wave.
        let Some(functional) = self.functional_roles(&incident) else {
            return;
        };
        self.propagate(&incident, &mut pending, &functional);
        // Use defaults only after structural evidence has reached a fixed point.
        for i in defaults {
            if !self.inference_step() {
                return;
            }
            // An ambiguous restriction (e.g. unqualified cardinality) must
            // not choose object before a functional property's literal uses.
            let tr = &self.idx.t[i];
            if tr.predicate.as_str() == v::OWL_ON_PROPERTY
                && let Term::NamedNode(p) = &tr.object
                && functional.contains_key(p.as_str())
            {
                continue;
            }
            self.infer_from(i, &mut pending, true);
            if self.refused.get() {
                return;
            }
        }
        self.propagate(&incident, &mut pending, &functional);
        for (&p, &kind) in &functional {
            if !self.admit(160) {
                return;
            }
            if self.typing.kinds(p).property().is_none() {
                pending.entry(p).or_default().add(kind);
            }
        }
        self.propagate(&incident, &mut pending, &functional);
        // Ordinary predicates see the resolved roles of their subjects.
        let mut stats: FxHashMap<&'a str, (usize, usize, usize)> = FxHashMap::default();
        for i in 0..self.idx.t.len() {
            if !self.inference_step() {
                return;
            }
            if self.terms && !self.reach[i] {
                continue;
            }
            let tr = &self.idx.t[i];
            let p = tr.predicate.as_str();
            if !inferable_predicate(p) || self.typing.kinds(p).property().is_some() {
                continue;
            }
            if !stats.contains_key(p) && !self.admit(256) {
                return;
            }
            let e = stats.entry(p).or_default();
            let annotation = annotations.contains(&tr.subject.as_ref())
                || matches!(&tr.subject, NamedOrBlankNode::NamedNode(n) if {
                    let k = self.typing.kinds(n.as_str());
                    k.has(EntityKind::Class) || k.has(EntityKind::Datatype) || k.property().is_some()
                });
            if annotation {
                e.0 += 1;
            } else if matches!(tr.object, Term::Literal(_)) {
                e.1 += 1;
            } else {
                e.2 += 1;
            }
        }
        for (p, (ann, lit, res)) in stats {
            let k = if ann > 0 && lit == 0 && res == 0 {
                EntityKind::AnnotationProperty
            } else if ann == 0 && res == 0 {
                EntityKind::DataProperty
            } else if ann == 0 && lit == 0 {
                EntityKind::ObjectProperty
            } else {
                EntityKind::AnnotationProperty
            };
            if !self.admit(160) {
                return;
            }
            pending.entry(p).or_default().add(k);
        }
        self.propagate(&incident, &mut pending, &functional);
        if !self.refused.get() {
            self.warn_inferred();
        }
    }

    /// Gather weak evidence for each connected set of unresolved functional
    /// properties. Read each member's predicate postings once, independently
    /// of whether its subjects also look like annotation subjects.
    fn functional_roles(
        &self,
        incident: &FxHashMap<&'a str, Vec<usize>>,
    ) -> Option<FxHashMap<&'a str, EntityKind>> {
        let mut roles = FxHashMap::default();
        let mut component = Vec::new();
        for &i in self.idx.pred(v::RDF_TYPE) {
            if !self.inference_step() {
                return None;
            }
            if self.terms && !self.reach[i] {
                continue;
            }
            let tr = &self.idx.t[i];
            let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(ty)) = (&tr.subject, &tr.object)
            else {
                continue;
            };
            let root = s.as_str();
            if ty.as_str() != v::OWL_FUNCTIONAL_PROPERTY
                || roles.contains_key(root)
                || !self.typing.can_infer_property(root)
            {
                continue;
            }
            if !self.admit(256) {
                return None;
            }
            component.clear();
            component.push(root);
            roles.insert(root, EntityKind::ObjectProperty);
            let mut literal = false;
            let mut resource = false;
            let mut cursor = 0;
            while cursor < component.len() {
                if !self.inference_step() {
                    return None;
                }
                let p = component[cursor];
                cursor += 1;
                if inferable_predicate(p) {
                    for &use_i in self.idx.pred(p) {
                        if !self.inference_step() {
                            return None;
                        }
                        if self.terms && !self.reach[use_i] {
                            continue;
                        }
                        match &self.idx.t[use_i].object {
                            Term::Literal(_) => literal = true,
                            Term::NamedNode(_) | Term::BlankNode(_) => resource = true,
                            _ => {}
                        }
                    }
                }
                let Some(edges) = incident.get(p) else {
                    continue;
                };
                for &edge in edges {
                    if !self.inference_step() {
                        return None;
                    }
                    let tr = &self.idx.t[edge];
                    if !matches!(
                        tr.predicate.as_str(),
                        v::RDFS_SUB_PROPERTY_OF
                            | v::OWL_EQUIVALENT_PROPERTY
                            | v::OWL_PROPERTY_DISJOINT_WITH
                    ) {
                        continue;
                    }
                    let (NamedOrBlankNode::NamedNode(a), Term::NamedNode(b)) =
                        (&tr.subject, &tr.object)
                    else {
                        continue;
                    };
                    let next = if a.as_str() == p {
                        b.as_str()
                    } else {
                        a.as_str()
                    };
                    if !roles.contains_key(next) && self.typing.can_infer_property(next) {
                        if !self.admit(256) {
                            return None;
                        }
                        roles.insert(next, EntityKind::ObjectProperty);
                        component.push(next);
                    }
                }
            }
            // Mixed uses follow the simultaneous object-before-data rule.
            if literal && !resource {
                for &p in &component {
                    if !self.inference_step() {
                        return None;
                    }
                    roles.insert(p, EntityKind::DataProperty);
                }
            }
        }
        Some(roles)
    }

    /// Each wave reads one typing snapshot. Earlier evidence stands, and
    /// simultaneous conflicts use EntityKind::ALL order (class before datatype,
    /// object before data before annotation). Declarations always stand.
    fn propagate(
        &mut self,
        incident: &FxHashMap<&'a str, Vec<usize>>,
        pending: &mut FxHashMap<&'a str, Kinds>,
        functional: &FxHashMap<&'a str, EntityKind>,
    ) {
        while !pending.is_empty() {
            let mut changed = Vec::new();
            for (iri, kinds) in std::mem::take(pending) {
                // The inferred typing owns its key independently of the
                // term copy reserved for the axiom.
                if !self.admit(64 + iri.len()) {
                    return;
                }
                let mut added = false;
                for kind in kinds.kinds() {
                    if !self.inference_step() {
                        return;
                    }
                    if kind != EntityKind::AnnotationProperty || !functional.contains_key(iri) {
                        added |= self.typing.infer(iri, kind);
                    }
                }
                if added {
                    changed.push(iri);
                }
            }
            for iri in changed {
                if !self.inference_step() {
                    return;
                }
                if let Some(rules) = incident.get(iri) {
                    for &i in rules {
                        if !self.inference_step() {
                            return;
                        }
                        self.infer_from(i, pending, false);
                        if self.refused.get() {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Sample all positions in input order, once per name and triple. Only
    /// warnings retained by the diagnostic limit need sample storage.
    fn warn_inferred(&mut self) {
        let mut warnings = BTreeMap::new();
        let limit = if self.opts.max_diagnostics == 0 {
            1000
        } else {
            self.opts.max_diagnostics
        };
        let room = limit.saturating_sub(self.diags.len());
        for (iri, &kinds) in &self.typing.inferred {
            // Typing::infer already excludes declared kinds. A declaration
            // for a different role does not cover this repair.
            if !self.admit(if warnings.is_empty() { 1024 } else { 256 } + iri.len()) {
                return;
            }
            warnings.insert(iri.clone(), (kinds, Vec::new()));
            if warnings.len() > room {
                warnings.pop_last();
                self.dropped += 1;
            }
        }
        if warnings.is_empty() {
            return;
        }
        for (i, tr) in self.idx.t.iter().enumerate() {
            if !self.inference_step() {
                return;
            }
            for term in [
                term_ref_of(tr.subject.as_ref()),
                TermRef::NamedNode(tr.predicate.as_ref()),
                tr.object.as_ref(),
            ] {
                if !self.inference_step() {
                    return;
                }
                if let TermRef::NamedNode(n) = term
                    && let Some((_, samples)) = warnings.get_mut(n.as_str())
                    && samples.len() < 8
                    && samples.last() != Some(&i)
                {
                    samples.push(i);
                }
            }
        }
        for (iri, (kinds, triples)) in warnings {
            if !self.admit(0) {
                return;
            }
            let names: Vec<&str> = kinds.kinds().map(EntityKind::name).collect();
            let roles = names.join(" and ");
            let (before, after) = if self.typing.declared.contains_key(&iri) {
                (
                    "> was read as ",
                    " from its use without a declaration for that role",
                )
            } else {
                ("> is not declared and was read as ", " from its use")
            };
            // The message overlaps the sample key. Concatenate once so a
            // long IRI cannot double the formatting buffer on growth.
            let parts = ["<", iri.as_str(), before, roles.as_str(), after];
            if !self.admit(parts.iter().map(|part| part.len()).sum()) {
                return;
            }
            let message = parts.concat();
            self.warn("undeclared", message, triples);
        }
    }

    /// The items of a list, without checks, for inference.
    fn list_items_loose(&self, head: TermRef<'a>) -> Vec<TermRef<'a>> {
        let mut out = Vec::new();
        let mut cur = head;
        let mut seen: FxHashSet<BlankNodeRef<'a>> = FxHashSet::default();
        while let TermRef::BlankNode(b) = cur {
            if !self.admit(128 + b.as_str().len() * 4) {
                break;
            }
            if !seen.insert(b) {
                break;
            }
            let k = KeyRef::BlankNode(b);
            match (
                self.inference_one(k, v::RDF_FIRST),
                self.inference_one(k, v::RDF_REST),
            ) {
                (Some(f), Some(r)) => {
                    if !self.admit(term_payload(f) + term_payload(r)) {
                        break;
                    }
                    out.push(f.as_ref());
                    cur = r.as_ref();
                }
                _ => break,
            }
        }
        out
    }

    fn is_datatype_term(&self, t: TermRef<'_>) -> bool {
        match t {
            TermRef::NamedNode(n) => self.typing.is(n.as_str(), EntityKind::Datatype),
            TermRef::BlankNode(b) => {
                let k = KeyRef::BlankNode(b);
                self.inference_type(k, v::RDFS_DATATYPE)
                    || self.inference_type(k, v::OWL_DATA_RANGE)
                    || self
                        .inference_objects(k, v::OWL_ON_DATATYPE)
                        .next()
                        .is_some()
                    || self
                        .inference_objects(k, v::OWL_DATATYPE_COMPLEMENT_OF)
                        .next()
                        .is_some()
            }
            _ => false,
        }
    }

    fn is_property_kind(&self, t: TermRef<'_>, k: EntityKind) -> bool {
        match t {
            TermRef::NamedNode(n) => self.typing.is(n.as_str(), k),
            TermRef::BlankNode(b) => {
                k == EntityKind::ObjectProperty
                    && self
                        .inference_objects(KeyRef::BlankNode(b), v::OWL_INVERSE_OF)
                        .next()
                        .is_some()
            }
            _ => false,
        }
    }

    fn infer_from(&self, i: usize, pending: &mut FxHashMap<&'a str, Kinds>, defaults: bool) {
        let tr = &self.idx.t[i];
        let s = term_ref_of(tr.subject.as_ref());
        let o = tr.object.as_ref();
        let mut offer = |term: TermRef<'a>, kind| {
            let TermRef::NamedNode(n) = term else {
                return;
            };
            // A class or individual can also be a property, even when
            // the property evidence arrives in a later wave.
            let iri = n.as_str();
            let eligible = match kind {
                EntityKind::ObjectProperty
                | EntityKind::DataProperty
                | EntityKind::AnnotationProperty => self.typing.can_infer_property(iri),
                EntityKind::Class => {
                    let have = self.typing.kinds(iri);
                    !have.has(EntityKind::Class) && !have.has(EntityKind::Datatype)
                }
                _ => self.typing.kinds(iri).is_empty(),
            };
            if eligible && self.admit(160) {
                pending.entry(iri).or_default().add(kind);
            }
        };
        match tr.predicate.as_str() {
            v::RDFS_SUB_CLASS_OF | v::OWL_DISJOINT_WITH => {
                offer(s, EntityKind::Class);
                offer(o, EntityKind::Class);
            }
            v::OWL_EQUIVALENT_CLASS => {
                if self.is_datatype_term(s) || self.is_datatype_term(o) {
                    offer(s, EntityKind::Datatype);
                    offer(o, EntityKind::Datatype);
                } else if defaults {
                    offer(s, EntityKind::Class);
                    offer(o, EntityKind::Class);
                }
            }
            v::OWL_DISJOINT_UNION_OF => {
                offer(s, EntityKind::Class);
                for item in self.list_items_loose(o) {
                    if !self.inference_step() {
                        return;
                    }
                    offer(item, EntityKind::Class);
                }
            }
            v::RDF_TYPE => {
                let TermRef::NamedNode(ty) = o else {
                    return;
                };
                match ty.as_str() {
                    v::OWL_REFLEXIVE_PROPERTY
                    | v::OWL_IRREFLEXIVE_PROPERTY
                    | v::OWL_ASYMMETRIC_PROPERTY => offer(s, EntityKind::ObjectProperty),
                    v::RDFS_CLASS if !self.used[i] => offer(s, EntityKind::Class),
                    t if !v::is_reserved(t) && !t.starts_with(v::SWRL) => {
                        offer(o, EntityKind::Class)
                    }
                    _ => {}
                }
            }
            v::SWRL_CLASS_PREDICATE => {
                offer(o, EntityKind::Class);
            }
            v::SWRL_DATA_RANGE => {
                offer(o, EntityKind::Datatype);
            }
            v::SWRL_PROPERTY_PREDICATE => {
                let k = tr.subject.as_ref();
                if self.inference_type(k, v::SWRL_INDIVIDUAL_PROPERTY_ATOM) {
                    offer(o, EntityKind::ObjectProperty);
                } else if self.inference_type(k, v::SWRL_DATAVALUED_PROPERTY_ATOM) {
                    offer(o, EntityKind::DataProperty);
                }
            }
            v::OWL_INTERSECTION_OF | v::OWL_UNION_OF => {
                let k = tr.subject.as_ref();
                let data = self.inference_type(k, v::RDFS_DATATYPE)
                    || self.inference_type(k, v::OWL_DATA_RANGE);
                let kind = if data {
                    EntityKind::Datatype
                } else {
                    EntityKind::Class
                };
                if let NamedOrBlankNode::NamedNode(_) = tr.subject {
                    offer(s, kind);
                }
                for item in self.list_items_loose(o) {
                    if !self.inference_step() {
                        return;
                    }
                    offer(item, kind);
                }
            }
            v::OWL_COMPLEMENT_OF => {
                offer(o, EntityKind::Class);
                if let NamedOrBlankNode::NamedNode(_) = tr.subject {
                    offer(s, EntityKind::Class);
                }
            }
            v::OWL_DATATYPE_COMPLEMENT_OF | v::OWL_ON_DATA_RANGE => {
                offer(o, EntityKind::Datatype);
            }
            v::OWL_ON_CLASS => {
                offer(o, EntityKind::Class);
            }
            v::OWL_ON_PROPERTY => {
                let r = tr.subject.as_ref();
                if let TermRef::NamedNode(p) = o
                    && self.typing.kinds(p.as_str()).property().is_none()
                {
                    if let Some(kind) = self.restriction_kind(r) {
                        offer(o, kind);
                    } else if defaults {
                        offer(o, EntityKind::ObjectProperty);
                    }
                    // Wait for resolution before typing the filler.
                    return;
                }
                // the filler's kind follows the property's
                let data = self.is_property_kind(o, EntityKind::DataProperty);
                for f in [v::OWL_SOME_VALUES_FROM, v::OWL_ALL_VALUES_FROM] {
                    if let Some(fv) = self.inference_one(r, f) {
                        offer(
                            fv.as_ref(),
                            if data {
                                EntityKind::Datatype
                            } else {
                                EntityKind::Class
                            },
                        );
                    }
                }
            }
            v::OWL_ON_PROPERTIES => {
                for item in self.list_items_loose(o) {
                    if !self.inference_step() {
                        return;
                    }
                    offer(item, EntityKind::DataProperty);
                }
            }
            v::OWL_INVERSE_OF => {
                offer(s, EntityKind::ObjectProperty);
                offer(o, EntityKind::ObjectProperty);
            }
            v::OWL_PROPERTY_CHAIN_AXIOM => {
                offer(s, EntityKind::ObjectProperty);
                for item in self.list_items_loose(o) {
                    if !self.inference_step() {
                        return;
                    }
                    offer(item, EntityKind::ObjectProperty);
                }
            }
            v::RDFS_SUB_PROPERTY_OF
            | v::OWL_EQUIVALENT_PROPERTY
            | v::OWL_PROPERTY_DISJOINT_WITH => {
                for (a, b) in [(s, o), (o, s)] {
                    if let (TermRef::NamedNode(an), TermRef::NamedNode(_)) = (a, b)
                        && let Some(k) = self.typing.kinds(an.as_str()).property()
                    {
                        offer(b, k);
                    }
                }
            }
            v::RDFS_DOMAIN => {
                if defaults && !self.is_property_kind(s, EntityKind::AnnotationProperty) {
                    offer(o, EntityKind::Class);
                }
            }
            v::RDFS_RANGE => {
                if self.is_property_kind(s, EntityKind::AnnotationProperty) {
                } else if self.is_datatype_term(o) {
                    offer(s, EntityKind::DataProperty);
                } else if self.is_property_kind(s, EntityKind::ObjectProperty) {
                    offer(o, EntityKind::Class);
                } else if self.is_property_kind(s, EntityKind::DataProperty) {
                    offer(o, EntityKind::Datatype);
                } else if let TermRef::NamedNode(n) = o
                    && self.typing.is(n.as_str(), EntityKind::Class)
                {
                    offer(s, EntityKind::ObjectProperty);
                }
            }
            v::OWL_ASSERTION_PROPERTY => {
                let x = tr.subject.as_ref();
                if self.inference_one(x, v::OWL_TARGET_VALUE).is_some() {
                    offer(o, EntityKind::DataProperty);
                } else if self.inference_one(x, v::OWL_TARGET_INDIVIDUAL).is_some() {
                    offer(o, EntityKind::ObjectProperty);
                }
            }
            _ => {}
        }
    }

    /// A restriction with no distinguishing filler can use either role.
    fn restriction_kind(&self, r: KeyRef<'_>) -> Option<EntityKind> {
        if self.inference_one(r, v::OWL_ON_DATA_RANGE).is_some() {
            return Some(EntityKind::DataProperty);
        }
        if self.inference_one(r, v::OWL_ON_CLASS).is_some()
            || self.inference_one(r, v::OWL_HAS_SELF).is_some()
        {
            return Some(EntityKind::ObjectProperty);
        }
        if let Some(value) = self.inference_one(r, v::OWL_HAS_VALUE) {
            return match value {
                Term::Literal(_) => Some(EntityKind::DataProperty),
                Term::NamedNode(_) | Term::BlankNode(_) => Some(EntityKind::ObjectProperty),
                _ => None,
            };
        }
        for f in [v::OWL_SOME_VALUES_FROM, v::OWL_ALL_VALUES_FROM] {
            if let Some(fv) = self.inference_one(r, f) {
                if self.is_datatype_term(fv.as_ref()) {
                    return Some(EntityKind::DataProperty);
                }
                if matches!(fv, Term::BlankNode(_))
                    || matches!(fv, Term::NamedNode(n) if self.typing.is(n.as_str(), EntityKind::Class))
                {
                    return Some(EntityKind::ObjectProperty);
                }
            }
        }
        None
    }

    /// Table 8: the reification blank nodes.
    fn reification_nodes(&mut self) {
        for &i in self.idx.pred(v::RDF_TYPE) {
            let tr = &self.idx.t[i];
            if let (NamedOrBlankNode::BlankNode(b), Term::NamedNode(o)) = (&tr.subject, &tr.object)
                && matches!(
                    o.as_str(),
                    v::OWL_AXIOM
                        | v::OWL_ANNOTATION
                        | v::OWL_ALL_DISJOINT_CLASSES
                        | v::OWL_ALL_DISJOINT_PROPERTIES
                        | v::OWL_ALL_DIFFERENT
                        | v::OWL_NEGATIVE_PROPERTY_ASSERTION
                )
            {
                self.rind.insert(b.as_ref());
            }
        }
    }

    fn is_ap(&self, p: &str) -> bool {
        self.typing.is(p, EntityKind::AnnotationProperty)
    }

    /// Table 10: index the annotation triples and the `owl:Annotation` nodes.
    fn annotations(&mut self) {
        for i in 0..self.idx.t.len() {
            if self.used[i] {
                continue;
            }
            let tr = &self.idx.t[i];
            if self.terms && role_of(tr).is_some() {
                // Structural support must be consumed by the constructor itself.
                continue;
            }
            if self.is_ap(tr.predicate.as_str()) {
                // The additional subject index and sorted subject list grow
                // with distinct subjects, even when many labels share one.
                if self.admission.is_some()
                    && !self.ann_triples.contains_key(&tr.subject.as_ref())
                    && !self.admit(256)
                {
                    return;
                }
                self.ann_triples
                    .entry(tr.subject.as_ref())
                    .or_default()
                    .push(i);
            }
        }
        for &i in self.idx.pred(v::RDF_TYPE) {
            let tr = &self.idx.t[i];
            let (NamedOrBlankNode::BlankNode(w), Term::NamedNode(o)) = (&tr.subject, &tr.object)
            else {
                continue;
            };
            if o.as_str() != v::OWL_ANNOTATION {
                continue;
            }
            let wk = KeyRef::BlankNode(w.as_ref());
            if let (Some((_, s)), Some((_, Term::NamedNode(p))), Some((_, t))) = (
                self.idx.one(wk, v::OWL_ANNOTATED_SOURCE),
                self.idx.one(wk, v::OWL_ANNOTATED_PROPERTY),
                self.idx.one(wk, v::OWL_ANNOTATED_TARGET),
            ) && let Some(sk) = key_ref_of(s.as_ref())
            {
                self.ann_nodes
                    .entry((sk, p.as_str(), t.as_ref()))
                    .or_default()
                    .push(w.as_ref());
            }
        }
    }

    /// Parse the annotation(s) for a single annotation triple `i` on `x` into `out`.
    /// Returns `false` if admission refused the parse.
    fn annotation_for_triple(
        &self,
        x: KeyRef<'a>,
        i: usize,
        depth: usize,
        has_ann_nodes: bool,
        out: &mut Vec<Parsed<Annotation>>,
    ) -> bool {
        if self.used[i] {
            return true;
        }
        let tr = &self.idx.t[i];
        let Some(value) = annotation_value(tr.object.as_ref()) else {
            return true;
        };
        let property = AnnotationProperty(tr.predicate.clone());
        let ws = if has_ann_nodes {
            self.ann_nodes
                .get(&(x, tr.predicate.as_str(), tr.object.as_ref()))
                .map(Vec::as_slice)
                .unwrap_or_default()
        } else {
            &[]
        };
        if ws.is_empty() {
            out.push(Parsed {
                value: Annotation::new(property, value),
                triples: vec![i],
            });
            return true;
        }
        for &w in ws {
            if !self.admit(512 + triple_payload(tr).saturating_mul(2)) {
                return false;
            }
            let wk = KeyRef::BlankNode(w);
            let mut triples = vec![i];
            for p in [
                v::OWL_ANNOTATED_SOURCE,
                v::OWL_ANNOTATED_PROPERTY,
                v::OWL_ANNOTATED_TARGET,
            ] {
                triples.extend(self.idx.sp(wk, p));
            }
            if let Some(t) = self.idx.has_type(wk, v::OWL_ANNOTATION) {
                triples.push(t);
            }
            let mut nested = Vec::new();
            self.annotations_of_into(wk, depth + 1, &mut nested);
            if self.refused.get()
                || !nested.is_empty()
                    && !self.admit(crate::classify::btree_set_bytes::<Annotation>(nested.len()))
            {
                return false;
            }
            let mut a = Annotation::new(property.clone(), value.clone());
            for n in nested {
                a.annotations.insert(n.value);
                triples.extend(n.triples);
            }
            out.push(Parsed { value: a, triples });
        }
        true
    }

    /// ANN(x): append the annotations of a node, with the triples they consume, into `out`.
    fn annotations_of_into(&self, x: KeyRef<'a>, depth: usize, out: &mut Vec<Parsed<Annotation>>) {
        if depth > 32 {
            return;
        }
        let has_ann_nodes = !self.ann_nodes.is_empty();
        for &i in self.ann_triples.get(&x).map(Vec::as_slice).unwrap_or(&[]) {
            // A plain annotation assertion moves its one flat copy into
            // the axiom. Nested and reified uses can repeat that copy.
            if !self.used[i]
                && !self.admit(
                    512usize.saturating_add(triple_payload(&self.idx.t[i]).saturating_mul(4)),
                )
            {
                break;
            }
            if !self.annotation_for_triple(x, i, depth, has_ann_nodes, out) {
                break;
            }
        }
    }

    fn take_annotations(&mut self, x: KeyRef<'a>) -> (BTreeSet<Annotation>, Vec<usize>) {
        let mut anns = Vec::new();
        self.annotations_of_into(x, 0, &mut anns);
        let mut set = BTreeSet::new();
        let mut triples = Vec::new();
        if self.refused.get()
            || !anns.is_empty()
                && !self.admit(crate::classify::btree_set_bytes::<Annotation>(anns.len()))
        {
            return (set, triples);
        }
        for a in anns {
            set.insert(a.value);
            triples.extend(a.triples);
        }
        (set, triples)
    }

    // ------------------------------------------------------------- expressions ------

    /// Whether blank node `b` may be parsed as a structure: used once, or shared in
    /// with a warning.
    fn check_shared(&mut self, b: BlankNodeRef<'a>) -> bool {
        if self.idx.ref_count(b) <= 1 {
            return true;
        }
        // The reverse mapping assigns CE(_:x) once and lets any number of axioms refer
        // to it, so a shared expression node is valid OWL 2 DL (the W3C test case
        // Restriction-002 is in OWL 2 DL). Both modes read it once; the warning lets an
        // edit know that removing one of its users keeps the structure.
        if self.shared_warned.insert(b) {
            let triples = self.idx.ref_triples(b).to_vec();
            self.warn(
                "shared",
                format!(
                    "the structure _:{} is used by {} triples and was read once and shared",
                    b.as_str(),
                    triples.len()
                ),
                triples,
            );
        }
        true
    }

    /// T(SEQ y1 … yn): a well-formed list and the triples of its cells.
    fn list(&mut self, head: TermRef<'a>) -> Option<Parsed<Vec<TermRef<'a>>>> {
        let mut items = Vec::new();
        let mut triples = Vec::new();
        let mut cur = head;
        let mut seen: FxHashSet<BlankNodeRef<'a>> = FxHashSet::default();
        loop {
            match cur {
                TermRef::NamedNode(n) if n.as_str() == v::RDF_NIL => break,
                TermRef::BlankNode(b) => {
                    if !self.admit(256 + b.as_str().len().saturating_mul(4)) {
                        return None;
                    }
                    if !seen.insert(b) {
                        return None;
                    }
                    if self.idx.ref_count(b) > 1 {
                        if self.strict {
                            return None;
                        }
                        if self.shared_warned.insert(b) {
                            let r = self.idx.ref_triples(b).to_vec();
                            self.warn(
                                "shared",
                                format!(
                                    "the list cell _:{} is shared and was read once",
                                    b.as_str()
                                ),
                                r,
                            );
                        }
                    }
                    let k = KeyRef::BlankNode(b);
                    let (fi, f) = self.idx.one(k, v::RDF_FIRST)?;
                    let (ri, r) = self.idx.one(k, v::RDF_REST)?;
                    if !self.admit(term_payload(f).saturating_mul(4) + term_payload(r)) {
                        return None;
                    }
                    triples.push(fi);
                    triples.push(ri);
                    items.push(f.as_ref());
                    cur = r.as_ref();
                }
                _ => return None,
            }
        }
        Some(Parsed {
            value: items,
            triples,
        })
    }

    fn ope(&mut self, t: TermRef<'a>) -> Option<Parsed<ObjectPropertyExpression>> {
        match t {
            TermRef::NamedNode(n) if self.typing.is(n.as_str(), EntityKind::ObjectProperty) => {
                Some(Parsed {
                    value: ObjectPropertyExpression::Property(ObjectProperty(n.into_owned())),
                    triples: Vec::new(),
                })
            }
            TermRef::BlankNode(b) => {
                let k = KeyRef::BlankNode(b);
                let (i, y) = self.idx.one(k, v::OWL_INVERSE_OF)?;
                let Term::NamedNode(y) = y else {
                    return None;
                };
                if !self.typing.is(y.as_str(), EntityKind::ObjectProperty)
                    || !self.admit(y.as_str().len() + size_of::<usize>())
                    || !self.check_shared(b)
                {
                    return None;
                }
                Some(Parsed {
                    value: ObjectPropertyExpression::InverseOf(ObjectProperty(y.clone())),
                    triples: vec![i],
                })
            }
            _ => None,
        }
    }

    fn dpe(&self, t: TermRef<'_>) -> Option<DataProperty> {
        match t {
            TermRef::NamedNode(n) if self.typing.is(n.as_str(), EntityKind::DataProperty) => {
                Some(DataProperty(n.into_owned()))
            }
            _ => None,
        }
    }

    fn individual(&self, t: TermRef<'_>) -> Option<Individual> {
        term_individual(t)
    }

    fn nn_int(&self, t: TermRef<'_>) -> Option<u32> {
        let TermRef::Literal(l) = t else { return None };
        let dt = l.datatype().as_str();
        let integer_types = [
            v::XSD_NON_NEGATIVE_INTEGER,
            "http://www.w3.org/2001/XMLSchema#integer",
            "http://www.w3.org/2001/XMLSchema#positiveInteger",
            "http://www.w3.org/2001/XMLSchema#int",
            "http://www.w3.org/2001/XMLSchema#long",
            "http://www.w3.org/2001/XMLSchema#short",
            "http://www.w3.org/2001/XMLSchema#byte",
            "http://www.w3.org/2001/XMLSchema#unsignedInt",
            "http://www.w3.org/2001/XMLSchema#unsignedLong",
            "http://www.w3.org/2001/XMLSchema#unsignedShort",
            "http://www.w3.org/2001/XMLSchema#unsignedByte",
        ];
        // Table 13 asks for xsd:nonNegativeInteger; the other integer types and an
        // integral xsd:decimal denote the same values, so both modes accept them
        let ok_type = integer_types.contains(&dt)
            || dt == "http://www.w3.org/2001/XMLSchema#decimal"
            || !self.strict && l.language().is_none();
        if !ok_type {
            return None;
        }
        l.value().trim().trim_start_matches('+').parse::<u32>().ok()
    }

    fn data_range(&mut self, t: TermRef<'a>) -> Option<Parsed<DataRange>> {
        if self.refused.get() {
            return None;
        }
        match t {
            TermRef::NamedNode(n) if self.typing.is(n.as_str(), EntityKind::Datatype) => {
                Some(Parsed {
                    value: DataRange::Datatype(Datatype(n.into_owned())),
                    triples: Vec::new(),
                })
            }
            TermRef::BlankNode(b) => {
                if let Some(m) = self.dr_memo.get(&b) {
                    if let Some(parsed) = m
                        && self.admission.is_some()
                        && !self.admit(
                            crate::classify::data_range_heap_bytes(&parsed.value)
                                + parsed.triples.len() * size_of::<usize>()
                                + 128,
                        )
                    {
                        return None;
                    }
                    let m = m.clone();
                    return self.reuse(b, Grammar::Data, m);
                }
                let failures = self.enter(b)?;
                let r = if self.check_shared(b) {
                    self.data_range_node(b)
                } else {
                    None
                };
                if self.leave(b, Grammar::Data, failures, r.is_some()) {
                    if let Some(parsed) = &r
                        && self.admission.is_some()
                        && !self.admit(
                            crate::classify::data_range_heap_bytes(&parsed.value)
                                + parsed.triples.len() * size_of::<usize>()
                                + 128,
                        )
                    {
                        return None;
                    }
                    self.dr_memo.insert(b, r.clone());
                }
                r
            }
            _ => None,
        }
    }

    fn data_range_node(&mut self, b: BlankNodeRef<'a>) -> Option<Parsed<DataRange>> {
        let k = KeyRef::BlankNode(b);
        let typed = self.idx.has_type(k, v::RDFS_DATATYPE);
        let owl1 = self.idx.has_type(k, v::OWL_DATA_RANGE);
        if typed.is_none() && owl1.is_none() && self.strict {
            return None;
        }
        let mut triples: Vec<usize> = typed.into_iter().chain(owl1).collect();
        let pred = self.idx.unique_pred(
            k,
            &[
                v::OWL_INTERSECTION_OF,
                v::OWL_UNION_OF,
                v::OWL_DATATYPE_COMPLEMENT_OF,
                v::OWL_ONE_OF,
                v::OWL_ON_DATATYPE,
            ],
        )?;
        let value = match pred {
            p @ (v::OWL_INTERSECTION_OF | v::OWL_UNION_OF) => {
                if owl1.is_some() && typed.is_none() {
                    return None;
                }
                let (i, l) = self.idx.one(k, p)?;
                let list = self.list(l.as_ref())?;
                if list.value.len() < 2 {
                    return None;
                }
                triples.push(i);
                triples.extend(list.triples);
                let mut set = BTreeSet::new();
                for item in list.value {
                    let r = self.data_range(item)?;
                    triples.extend(r.triples);
                    set.insert(r.value);
                }
                if set.len() == 1 {
                    set.pop_first().unwrap()
                } else if p == v::OWL_INTERSECTION_OF {
                    DataRange::IntersectionOf(set)
                } else {
                    DataRange::UnionOf(set)
                }
            }
            v::OWL_DATATYPE_COMPLEMENT_OF => {
                let (i, y) = self.idx.one(k, v::OWL_DATATYPE_COMPLEMENT_OF)?;
                let r = self.data_range(y.as_ref())?;
                triples.push(i);
                triples.extend(r.triples);
                DataRange::ComplementOf(Box::new(r.value))
            }
            v::OWL_ONE_OF => {
                let (i, l) = self.idx.one(k, v::OWL_ONE_OF)?;
                let list = self.list(l.as_ref())?;
                triples.push(i);
                triples.extend(list.triples);
                let mut set = BTreeSet::new();
                for item in list.value {
                    let TermRef::Literal(l) = item else {
                        return None;
                    };
                    set.insert(Literal(l.into_owned()));
                }
                if set.is_empty() {
                    if owl1.is_some() {
                        DataRange::ComplementOf(Box::new(DataRange::Datatype(Datatype::literal())))
                    } else {
                        return None;
                    }
                } else {
                    DataRange::OneOf(set)
                }
            }
            v::OWL_ON_DATATYPE => {
                let (i, d) = self.idx.one(k, v::OWL_ON_DATATYPE)?;
                let Term::NamedNode(d) = d else { return None };
                if !self.typing.is(d.as_str(), EntityKind::Datatype)
                    || !self.admit(d.as_str().len())
                {
                    return None;
                }
                let (wi, l) = self.idx.one(k, v::OWL_WITH_RESTRICTIONS)?;
                let list = self.list(l.as_ref())?;
                triples.push(i);
                triples.push(wi);
                triples.extend(list.triples);
                let mut facets = BTreeSet::new();
                for item in list.value {
                    let TermRef::BlankNode(z) = item else {
                        return None;
                    };
                    let zk = KeyRef::BlankNode(z);
                    let [zi] = self.idx.about(zk) else {
                        return None;
                    };
                    let zt = &self.idx.t[*zi];
                    let Term::Literal(lit) = &zt.object else {
                        return None;
                    };
                    if !self.admit(zt.predicate.as_str().len() + term_payload(&zt.object)) {
                        return None;
                    }
                    triples.push(*zi);
                    facets.insert(FacetRestriction {
                        facet: zt.predicate.clone(),
                        value: Literal(lit.clone()),
                    });
                }
                if facets.is_empty() {
                    return None;
                }
                DataRange::DatatypeRestriction(Datatype(d.clone()), facets)
            }
            _ => return None,
        };
        if typed.is_none() && owl1.is_none() {
            self.warn(
                "untyped",
                format!(
                    "the data range _:{} has no rdf:type rdfs:Datatype",
                    b.as_str()
                ),
                triples.clone(),
            );
        }
        Some(Parsed { value, triples })
    }

    fn class_expression(&mut self, t: TermRef<'a>) -> Option<Parsed<ClassExpression>> {
        if self.refused.get() {
            return None;
        }
        match t {
            TermRef::NamedNode(n) if self.typing.is(n.as_str(), EntityKind::Class) => {
                Some(Parsed {
                    value: ClassExpression::Class(Class(n.into_owned())),
                    triples: Vec::new(),
                })
            }
            TermRef::BlankNode(b) => {
                if let Some(m) = self.ce_memo.get(&b) {
                    if let Some(parsed) = m
                        && self.admission.is_some()
                        && !self.admit(
                            crate::classify::class_expression_heap_bytes(&parsed.value)
                                + parsed.triples.len() * size_of::<usize>()
                                + 128,
                        )
                    {
                        return None;
                    }
                    let m = m.clone();
                    return self.reuse(b, Grammar::Class, m);
                }
                let failures = self.enter(b)?;
                let r = if self.check_shared(b) {
                    self.class_expression_node(b)
                } else {
                    None
                };
                if self.leave(b, Grammar::Class, failures, r.is_some()) {
                    if let Some(parsed) = &r
                        && self.admission.is_some()
                        && !self.admit(
                            crate::classify::class_expression_heap_bytes(&parsed.value)
                                + parsed.triples.len() * size_of::<usize>()
                                + 128,
                        )
                    {
                        return None;
                    }
                    self.ce_memo.insert(b, r.clone());
                }
                r
            }
            _ => None,
        }
    }

    fn class_expression_node(&mut self, b: BlankNodeRef<'a>) -> Option<Parsed<ClassExpression>> {
        let k = KeyRef::BlankNode(b);
        if self.idx.has_sp(k, v::OWL_ON_PROPERTY) || self.idx.has_sp(k, v::OWL_ON_PROPERTIES) {
            return self.restriction(b);
        }
        if self.idx.has_type(k, v::RDFS_DATATYPE).is_some()
            || self.idx.has_type(k, v::OWL_DATA_RANGE).is_some()
        {
            return None;
        }
        let typed = self.idx.has_type(k, v::OWL_CLASS);
        if typed.is_none() && self.strict {
            return None;
        }
        let mut triples: Vec<usize> = typed.into_iter().collect();
        let pred = self.idx.unique_pred(
            k,
            &[
                v::OWL_INTERSECTION_OF,
                v::OWL_UNION_OF,
                v::OWL_COMPLEMENT_OF,
                v::OWL_ONE_OF,
            ],
        )?;
        let value = match pred {
            p @ (v::OWL_INTERSECTION_OF | v::OWL_UNION_OF) => {
                let (i, l) = self.idx.one(k, p)?;
                let list = self.list(l.as_ref())?;
                triples.push(i);
                triples.extend(list.triples);
                let mut set = BTreeSet::new();
                for item in list.value {
                    let c = self.class_expression(item)?;
                    triples.extend(c.triples);
                    set.insert(c.value);
                }
                let intersection = p == v::OWL_INTERSECTION_OF;
                match set.len() {
                    // Table 15: OWL 1 lists of zero or one member
                    0 if intersection => ClassExpression::Class(Class::thing()),
                    0 => ClassExpression::Class(Class::nothing()),
                    1 => set.into_iter().next().unwrap(),
                    _ if intersection => ClassExpression::ObjectIntersectionOf(set),
                    _ => ClassExpression::ObjectUnionOf(set),
                }
            }
            v::OWL_COMPLEMENT_OF => {
                let (i, y) = self.idx.one(k, v::OWL_COMPLEMENT_OF)?;
                let c = self.class_expression(y.as_ref())?;
                triples.push(i);
                triples.extend(c.triples);
                ClassExpression::ObjectComplementOf(Box::new(c.value))
            }
            v::OWL_ONE_OF => {
                let (i, l) = self.idx.one(k, v::OWL_ONE_OF)?;
                let list = self.list(l.as_ref())?;
                triples.push(i);
                triples.extend(list.triples);
                let mut set = BTreeSet::new();
                for item in list.value {
                    let ind = self.individual(item)?;
                    if matches!(ind, Individual::Anonymous(_)) && self.strict {
                        return None;
                    }
                    set.insert(ind);
                }
                if set.is_empty() {
                    ClassExpression::Class(Class::nothing())
                } else {
                    ClassExpression::ObjectOneOf(set)
                }
            }
            _ => return None,
        };
        if typed.is_none() {
            self.warn(
                "untyped",
                format!(
                    "the class expression _:{} has no rdf:type owl:Class",
                    b.as_str()
                ),
                triples.clone(),
            );
        }
        Some(Parsed { value, triples })
    }

    fn restriction(&mut self, b: BlankNodeRef<'a>) -> Option<Parsed<ClassExpression>> {
        let k = KeyRef::BlankNode(b);
        let typed = self.idx.has_type(k, v::OWL_RESTRICTION);
        if typed.is_none() && self.strict {
            return None;
        }
        let mut triples: Vec<usize> = typed.into_iter().collect();
        let fillers = [
            v::OWL_SOME_VALUES_FROM,
            v::OWL_ALL_VALUES_FROM,
            v::OWL_HAS_VALUE,
            v::OWL_HAS_SELF,
            v::OWL_MIN_CARDINALITY,
            v::OWL_MAX_CARDINALITY,
            v::OWL_CARDINALITY,
            v::OWL_MIN_QUALIFIED_CARDINALITY,
            v::OWL_MAX_QUALIFIED_CARDINALITY,
            v::OWL_QUALIFIED_CARDINALITY,
        ];
        let filler = self.idx.unique_pred(k, &fillers)?;
        let (fi, fv) = self.idx.one(k, filler)?;
        let fv = fv.as_ref();
        triples.push(fi);

        // n-ary data restrictions
        if let Some((pi, l)) = self.idx.one(k, v::OWL_ON_PROPERTIES) {
            if self.idx.one(k, v::OWL_ON_PROPERTY).is_some() {
                return None;
            }
            let list = self.list(l.as_ref())?;
            triples.push(pi);
            triples.extend(list.triples);
            let mut props = Vec::new();
            for item in list.value {
                props.push(self.dpe(item)?);
            }
            if props.is_empty() {
                return None;
            }
            let r = self.data_range(fv)?;
            triples.extend(r.triples);
            let value = match filler {
                v::OWL_SOME_VALUES_FROM => ClassExpression::DataSomeValuesFrom(props, r.value),
                v::OWL_ALL_VALUES_FROM => ClassExpression::DataAllValuesFrom(props, r.value),
                _ => return None,
            };
            return Some(self.finish_restriction(b, typed, value, triples));
        }

        let (pi, p) = self.idx.one(k, v::OWL_ON_PROPERTY)?;
        let p = p.as_ref();
        triples.push(pi);
        let qualified = matches!(
            filler,
            v::OWL_MIN_QUALIFIED_CARDINALITY
                | v::OWL_MAX_QUALIFIED_CARDINALITY
                | v::OWL_QUALIFIED_CARDINALITY
        );
        let on_class = self.idx.one(k, v::OWL_ON_CLASS);
        let on_range = self.idx.one(k, v::OWL_ON_DATA_RANGE);
        if !qualified && (on_class.is_some() || on_range.is_some()) {
            return None;
        }

        if let Some(ope) = self.ope(p) {
            triples.extend(ope.triples);
            let ope = ope.value;
            let value = match filler {
                v::OWL_SOME_VALUES_FROM | v::OWL_ALL_VALUES_FROM => {
                    let c = self.class_expression(fv)?;
                    triples.extend(c.triples);
                    if filler == v::OWL_SOME_VALUES_FROM {
                        ClassExpression::ObjectSomeValuesFrom(ope, Box::new(c.value))
                    } else {
                        ClassExpression::ObjectAllValuesFrom(ope, Box::new(c.value))
                    }
                }
                v::OWL_HAS_VALUE => ClassExpression::ObjectHasValue(ope, self.individual(fv)?),
                v::OWL_HAS_SELF => {
                    let TermRef::Literal(l) = fv else {
                        return None;
                    };
                    let ok = l.value() == "true"
                        && (l.datatype().as_str() == v::XSD_BOOLEAN || !self.strict)
                        || !self.strict && l.value() == "1";
                    if !ok {
                        return None;
                    }
                    ClassExpression::ObjectHasSelf(ope)
                }
                _ => {
                    let n = self.nn_int(fv)?;
                    let q = if qualified {
                        let (ci, c) = on_class?;
                        let ce = self.class_expression(c.as_ref())?;
                        triples.push(ci);
                        triples.extend(ce.triples);
                        Some(Box::new(ce.value))
                    } else {
                        None
                    };
                    match filler {
                        v::OWL_MIN_CARDINALITY | v::OWL_MIN_QUALIFIED_CARDINALITY => {
                            ClassExpression::ObjectMinCardinality(n, ope, q)
                        }
                        v::OWL_MAX_CARDINALITY | v::OWL_MAX_QUALIFIED_CARDINALITY => {
                            ClassExpression::ObjectMaxCardinality(n, ope, q)
                        }
                        _ => ClassExpression::ObjectExactCardinality(n, ope, q),
                    }
                }
            };
            return Some(self.finish_restriction(b, typed, value, triples));
        }

        let dp = self.dpe(p)?;
        let value = match filler {
            v::OWL_SOME_VALUES_FROM | v::OWL_ALL_VALUES_FROM => {
                let r = self.data_range(fv)?;
                triples.extend(r.triples);
                if filler == v::OWL_SOME_VALUES_FROM {
                    ClassExpression::DataSomeValuesFrom(vec![dp], r.value)
                } else {
                    ClassExpression::DataAllValuesFrom(vec![dp], r.value)
                }
            }
            v::OWL_HAS_VALUE => {
                let TermRef::Literal(l) = fv else {
                    return None;
                };
                ClassExpression::DataHasValue(dp, Literal(l.into_owned()))
            }
            v::OWL_HAS_SELF => return None,
            _ => {
                let n = self.nn_int(fv)?;
                let q = if qualified {
                    let (ri, r) = on_range?;
                    let dr = self.data_range(r.as_ref())?;
                    triples.push(ri);
                    triples.extend(dr.triples);
                    Some(dr.value)
                } else {
                    None
                };
                match filler {
                    v::OWL_MIN_CARDINALITY | v::OWL_MIN_QUALIFIED_CARDINALITY => {
                        ClassExpression::DataMinCardinality(n, dp, q)
                    }
                    v::OWL_MAX_CARDINALITY | v::OWL_MAX_QUALIFIED_CARDINALITY => {
                        ClassExpression::DataMaxCardinality(n, dp, q)
                    }
                    _ => ClassExpression::DataExactCardinality(n, dp, q),
                }
            }
        };
        Some(self.finish_restriction(b, typed, value, triples))
    }

    fn finish_restriction(
        &mut self,
        b: BlankNodeRef<'_>,
        typed: Option<usize>,
        value: ClassExpression,
        triples: Vec<usize>,
    ) -> Parsed<ClassExpression> {
        if typed.is_none() {
            self.warn(
                "untyped",
                format!(
                    "the restriction _:{} has no rdf:type owl:Restriction",
                    b.as_str()
                ),
                triples.clone(),
            );
        }
        Parsed { value, triples }
    }

    // ------------------------------------------------------------------ axioms ------

    fn insert_axiom(&mut self, ax: Axiom, origin: Origin) {
        if self.commits & 255 == 0 && !self.admit(0) {
            return;
        }
        if self.admission.is_some() {
            // Count attempts so duplicates and removed declarations cannot
            // reuse earlier credit. Include the first leaf even for one axiom.
            let tree = crate::classify::btree_map_bytes::<Axiom, Vec<Origin>>;
            let bytes = tree(self.commits + 1) - tree(self.commits)
                + 2 * size_of::<Origin>()
                + origin.triples.capacity() * size_of::<usize>();
            if !self.admit(bytes) {
                return;
            }
        }
        self.commits += 1;
        // Most axioms have one origin. Vec::push on an empty vector
        // would retain room for four on every such axiom.
        self.axioms
            .entry(ax)
            .or_insert_with(|| Vec::with_capacity(1))
            .push(origin);
    }

    fn commit(
        &mut self,
        kind: AxiomKind,
        annotations: BTreeSet<Annotation>,
        triples: Vec<usize>,
        main: Option<usize>,
    ) {
        if let Some(m) = main {
            self.account(m, &kind);
        }
        for &i in &triples {
            self.used[i] = true;
        }
        let graph = self.idx.graph_of_triples(&triples);
        let mut triples = triples;
        if triples.len() > 1 {
            triples.sort_unstable();
            triples.dedup();
        }
        self.insert_axiom(
            Axiom { kind, annotations },
            Origin {
                graph,
                triples,
                main,
            },
        );
    }

    /// The axiom whose main triple is `i` (Tables 16 and 18), with the triples of its
    /// expressions and side triples.
    fn axiom_of_main(&mut self, i: usize, annotated: bool) -> Option<(AxiomKind, Vec<usize>)> {
        if self.refused.get() {
            return None;
        }
        let tr = &self.idx.t[i];
        let s = term_ref_of(tr.subject.as_ref());
        let o = tr.object.as_ref();
        let p = tr.predicate.as_str();
        if p == v::RDF_TYPE {
            return self.type_axiom(i);
        }
        let mut ts = vec![i];
        let ce2 =
            |this: &mut Self, ts: &mut Vec<usize>| -> Option<(ClassExpression, ClassExpression)> {
                let a = this.class_expression(s)?;
                let b = this.class_expression(o)?;
                ts.extend(a.triples);
                ts.extend(b.triples);
                Some((a.value, b.value))
            };
        let kind = match p {
            v::RDFS_SUB_CLASS_OF => {
                let (a, b) = ce2(self, &mut ts)?;
                AxiomKind::SubClassOf(a, b)
            }
            v::OWL_EQUIVALENT_CLASS => {
                if let TermRef::NamedNode(sn) = s
                    && self.typing.is(sn.as_str(), EntityKind::Datatype)
                {
                    let r = self.data_range(o)?;
                    ts.extend(r.triples);
                    AxiomKind::DatatypeDefinition(Datatype(sn.into_owned()), r.value)
                } else {
                    // `x owl:equivalentClass x` is EquivalentClasses(x x), whose
                    // operand set has one member
                    let (a, b) = ce2(self, &mut ts)?;
                    AxiomKind::EquivalentClasses([a, b].into_iter().collect())
                }
            }
            v::OWL_DISJOINT_WITH => {
                let (a, b) = ce2(self, &mut ts)?;
                AxiomKind::DisjointClasses([a, b].into())
            }
            v::OWL_DISJOINT_UNION_OF => {
                let TermRef::NamedNode(c) = s else {
                    return None;
                };
                if !self.typing.is(c.as_str(), EntityKind::Class) {
                    return None;
                }
                let list = self.list(o)?;
                ts.extend(list.triples);
                let mut items = Vec::with_capacity(list.value.len());
                for item in list.value {
                    let ce = self.class_expression(item)?;
                    ts.extend(ce.triples);
                    items.push(ce.value);
                }
                if items.len() < 2 {
                    return None;
                }
                AxiomKind::DisjointUnion(Class(c.into_owned()), items.into())
            }
            v::RDFS_SUB_PROPERTY_OF => {
                if let (Some(a), Some(b)) = (self.ope(s), self.ope(o)) {
                    ts.extend(a.triples);
                    ts.extend(b.triples);
                    AxiomKind::SubObjectPropertyOf(
                        SubObjectPropertyExpression::Expression(a.value),
                        b.value,
                    )
                } else if let (Some(a), Some(b)) = (self.dpe(s), self.dpe(o)) {
                    AxiomKind::SubDataPropertyOf(a, b)
                } else if let (TermRef::NamedNode(a), TermRef::NamedNode(b)) = (s, o)
                    && self.is_ap(a.as_str())
                    && self.is_ap(b.as_str())
                {
                    AxiomKind::SubAnnotationPropertyOf(
                        AnnotationProperty(a.into_owned()),
                        AnnotationProperty(b.into_owned()),
                    )
                } else {
                    return None;
                }
            }
            v::OWL_PROPERTY_CHAIN_AXIOM => {
                let sup = self.ope(s)?;
                ts.extend(sup.triples);
                let list = self.list(o)?;
                ts.extend(list.triples);
                let mut chain = Vec::new();
                for item in list.value {
                    let e = self.ope(item)?;
                    ts.extend(e.triples);
                    chain.push(e.value);
                }
                if chain.len() < 2 {
                    return None;
                }
                AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(chain), sup.value)
            }
            v::OWL_EQUIVALENT_PROPERTY | v::OWL_PROPERTY_DISJOINT_WITH => {
                let eq = p == v::OWL_EQUIVALENT_PROPERTY;
                if let (Some(a), Some(b)) = (self.ope(s), self.ope(o)) {
                    ts.extend(a.triples);
                    ts.extend(b.triples);
                    if eq {
                        AxiomKind::EquivalentObjectProperties(
                            [a.value, b.value].into_iter().collect(),
                        )
                    } else {
                        AxiomKind::DisjointObjectProperties([a.value, b.value].into())
                    }
                } else if let (Some(a), Some(b)) = (self.dpe(s), self.dpe(o)) {
                    if eq {
                        AxiomKind::EquivalentDataProperties([a, b].into_iter().collect())
                    } else {
                        AxiomKind::DisjointDataProperties([a, b].into())
                    }
                } else {
                    return None;
                }
            }
            v::RDFS_DOMAIN | v::RDFS_RANGE => {
                let domain = p == v::RDFS_DOMAIN;
                if let Some(a) = self.ope(s) {
                    let c = self.class_expression(o)?;
                    ts.extend(a.triples);
                    ts.extend(c.triples);
                    if domain {
                        AxiomKind::ObjectPropertyDomain(a.value, c.value)
                    } else {
                        AxiomKind::ObjectPropertyRange(a.value, c.value)
                    }
                } else if let Some(a) = self.dpe(s) {
                    if domain {
                        let c = self.class_expression(o)?;
                        ts.extend(c.triples);
                        AxiomKind::DataPropertyDomain(a, c.value)
                    } else {
                        let r = self.data_range(o)?;
                        ts.extend(r.triples);
                        AxiomKind::DataPropertyRange(a, r.value)
                    }
                } else if let (TermRef::NamedNode(a), TermRef::NamedNode(u)) = (s, o)
                    && self.is_ap(a.as_str())
                {
                    let ap = AnnotationProperty(a.into_owned());
                    if domain {
                        AxiomKind::AnnotationPropertyDomain(ap, u.into_owned())
                    } else {
                        AxiomKind::AnnotationPropertyRange(ap, u.into_owned())
                    }
                } else {
                    return None;
                }
            }
            v::OWL_INVERSE_OF => {
                // a blank subject is an inverse expression, read with its user
                if matches!(s, TermRef::BlankNode(_)) {
                    return None;
                }
                let a = self.ope(s)?;
                let b = self.ope(o)?;
                ts.extend(a.triples);
                ts.extend(b.triples);
                AxiomKind::InverseObjectProperties(a.value, b.value)
            }
            v::OWL_HAS_KEY => {
                let c = self.class_expression(s)?;
                ts.extend(c.triples);
                let list = self.list(o)?;
                ts.extend(list.triples);
                let (mut ops, mut dps) = (BTreeSet::new(), BTreeSet::new());
                for item in list.value {
                    if let Some(e) = self.ope(item) {
                        ts.extend(e.triples);
                        ops.insert(e.value);
                    } else {
                        dps.insert(self.dpe(item)?);
                    }
                }
                if ops.is_empty() && dps.is_empty() {
                    return None;
                }
                AxiomKind::HasKey(c.value, ops, dps)
            }
            v::OWL_SAME_AS | v::OWL_DIFFERENT_FROM => {
                if self.terms {
                    return None;
                }
                let a = self.individual(s)?;
                let b = self.individual(o)?;
                if p == v::OWL_SAME_AS {
                    AxiomKind::SameIndividual([a, b].into_iter().collect())
                } else {
                    AxiomKind::DifferentIndividuals([a, b].into())
                }
            }
            v::OWL_COMPLEMENT_OF | v::OWL_UNION_OF | v::OWL_INTERSECTION_OF | v::OWL_ONE_OF => {
                // Table 18: OWL 1 class definitions on a named class
                let TermRef::NamedNode(c) = s else {
                    return None;
                };
                if !self.typing.is(c.as_str(), EntityKind::Class) {
                    return None;
                }
                let e = match p {
                    v::OWL_COMPLEMENT_OF => {
                        let ce = self.class_expression(o)?;
                        ts.extend(ce.triples);
                        ClassExpression::ObjectComplementOf(Box::new(ce.value))
                    }
                    v::OWL_ONE_OF => {
                        let list = self.list(o)?;
                        ts.extend(list.triples);
                        let mut set = BTreeSet::new();
                        for item in list.value {
                            set.insert(self.individual(item)?);
                        }
                        if set.is_empty() {
                            ClassExpression::Class(Class::nothing())
                        } else {
                            ClassExpression::ObjectOneOf(set)
                        }
                    }
                    _ => {
                        let list = self.list(o)?;
                        ts.extend(list.triples);
                        let mut set = BTreeSet::new();
                        for item in list.value {
                            let ce = self.class_expression(item)?;
                            ts.extend(ce.triples);
                            set.insert(ce.value);
                        }
                        let inter = p == v::OWL_INTERSECTION_OF;
                        match set.len() {
                            0 if inter => ClassExpression::Class(Class::thing()),
                            0 => ClassExpression::Class(Class::nothing()),
                            1 => set.into_iter().next().unwrap(),
                            _ if inter => ClassExpression::ObjectIntersectionOf(set),
                            _ => ClassExpression::ObjectUnionOf(set),
                        }
                    }
                };
                let cls = ClassExpression::Class(Class(c.into_owned()));
                if cls == e {
                    // `C owl:intersectionOf ( C )` says nothing, which loses nothing
                    if self.terms {
                        self.accounted[i] = true;
                        for j in &ts {
                            self.used[*j] = true;
                        }
                    }
                    return None;
                }
                AxiomKind::EquivalentClasses([cls, e].into_iter().collect())
            }
            p if v::STRUCTURAL_PREDICATES.contains(&p) || v::FACETS.contains(&p) => return None,
            p => {
                if self.is_ap(p) {
                    // an annotated annotation assertion (plain ones come last)
                    if !annotated {
                        return None;
                    }
                    let subject = match s {
                        TermRef::NamedNode(n) => AnnotationSubject::Iri(n.into_owned()),
                        TermRef::BlankNode(b) => {
                            AnnotationSubject::Anonymous(AnonymousIndividual::new(b.as_str()))
                        }
                        _ => return None,
                    };
                    return Some((
                        AxiomKind::AnnotationAssertion(
                            AnnotationProperty(iri(p)),
                            subject,
                            annotation_value(o)?,
                        ),
                        ts,
                    ));
                }
                if self.terms {
                    // a property assertion, which a read of the terminology leaves out
                    return None;
                }
                if self.typing.is(p, EntityKind::ObjectProperty) {
                    if matches!(o, TermRef::Literal(_)) {
                        return None;
                    }
                    AxiomKind::ObjectPropertyAssertion(
                        ObjectPropertyExpression::Property(ObjectProperty(iri(p))),
                        self.individual(s)?,
                        self.individual(o)?,
                    )
                } else if self.typing.is(p, EntityKind::DataProperty) {
                    let TermRef::Literal(l) = o else {
                        return None;
                    };
                    AxiomKind::DataPropertyAssertion(
                        DataProperty(iri(p)),
                        self.individual(s)?,
                        Literal(l.into_owned()),
                    )
                } else {
                    return None;
                }
            }
        };
        Some((kind, ts))
    }

    /// The axiom of an `rdf:type` triple.
    fn type_axiom(&mut self, i: usize) -> Option<(AxiomKind, Vec<usize>)> {
        let tr = &self.idx.t[i];
        let s = term_ref_of(tr.subject.as_ref());
        let o = tr.object.as_ref();
        let mut ts = vec![i];
        if let TermRef::NamedNode(ty) = o {
            if let (Some(k), TermRef::NamedNode(sn)) = (EntityKind::of_rdf_type(ty.as_str()), s) {
                return Some((
                    AxiomKind::Declaration(Entity::of_kind(k, sn.into_owned())),
                    ts,
                ));
            }
            let ope_axiom = |e: ObjectPropertyExpression| -> Option<AxiomKind> {
                Some(match ty.as_str() {
                    v::OWL_FUNCTIONAL_PROPERTY => AxiomKind::FunctionalObjectProperty(e),
                    v::OWL_INVERSE_FUNCTIONAL_PROPERTY => {
                        AxiomKind::InverseFunctionalObjectProperty(e)
                    }
                    v::OWL_REFLEXIVE_PROPERTY => AxiomKind::ReflexiveObjectProperty(e),
                    v::OWL_IRREFLEXIVE_PROPERTY => AxiomKind::IrreflexiveObjectProperty(e),
                    v::OWL_SYMMETRIC_PROPERTY => AxiomKind::SymmetricObjectProperty(e),
                    v::OWL_ASYMMETRIC_PROPERTY => AxiomKind::AsymmetricObjectProperty(e),
                    v::OWL_TRANSITIVE_PROPERTY => AxiomKind::TransitiveObjectProperty(e),
                    _ => return None,
                })
            };
            match ty.as_str() {
                v::OWL_ONTOLOGY_PROPERTY => {
                    let TermRef::NamedNode(sn) = s else {
                        return None;
                    };
                    return Some((
                        AxiomKind::Declaration(Entity::AnnotationProperty(AnnotationProperty(
                            sn.into_owned(),
                        ))),
                        ts,
                    ));
                }
                v::OWL_FUNCTIONAL_PROPERTY
                | v::OWL_INVERSE_FUNCTIONAL_PROPERTY
                | v::OWL_REFLEXIVE_PROPERTY
                | v::OWL_IRREFLEXIVE_PROPERTY
                | v::OWL_SYMMETRIC_PROPERTY
                | v::OWL_ASYMMETRIC_PROPERTY
                | v::OWL_TRANSITIVE_PROPERTY => {
                    if let Some(e) = self.ope(s) {
                        ts.extend(e.triples);
                        return ope_axiom(e.value).map(|k| (k, ts));
                    }
                    if ty.as_str() == v::OWL_FUNCTIONAL_PROPERTY
                        && let Some(d) = self.dpe(s)
                    {
                        return Some((AxiomKind::FunctionalDataProperty(d), ts));
                    }
                    return None;
                }
                v::OWL_DEPRECATED_CLASS | v::OWL_DEPRECATED_PROPERTY => {
                    let TermRef::NamedNode(sn) = s else {
                        return None;
                    };
                    return Some((
                        AxiomKind::AnnotationAssertion(
                            AnnotationProperty::new(v::OWL_DEPRECATED),
                            AnnotationSubject::Iri(sn.into_owned()),
                            AnnotationValue::Literal(Literal::typed("true", v::XSD_BOOLEAN)),
                        ),
                        ts,
                    ));
                }
                v::RDFS_CLASS => {
                    // OWL 1 RDFS-style class declarations, read as classes in lenient mode
                    let TermRef::NamedNode(sn) = s else {
                        return None;
                    };
                    if self.strict {
                        return None;
                    }
                    // The inference pass reports accepted repairs, including
                    // those on names declared in another role.
                    if !self.typing.is(sn.as_str(), EntityKind::Class) {
                        self.warn(
                            "undeclared",
                            format!(
                                "<{}> is typed rdfs:Class and was read as a class declaration",
                                sn.as_str()
                            ),
                            vec![i],
                        );
                    }
                    return Some((
                        AxiomKind::Declaration(Entity::Class(Class(sn.into_owned()))),
                        ts,
                    ));
                }
                t if v::STRUCTURAL_TYPES.contains(&t) => return None,
                _ => {}
            }
        }
        // a class assertion, whose expression a read of the terminology never parses
        if self.terms {
            return None;
        }
        // a structure node is not an individual
        if let TermRef::BlankNode(b) = s
            && (self.rind.contains(&b) || self.idx.has_sp(KeyRef::BlankNode(b), v::RDF_FIRST))
        {
            return None;
        }
        let c = self.class_expression(o)?;
        ts.extend(c.triples);
        Some((AxiomKind::ClassAssertion(c.value, self.individual(s)?), ts))
    }

    /// Table 17: axioms reified with `owl:Axiom`.
    fn annotated_axioms(&mut self) {
        let mut nodes: Vec<(usize, BlankNodeRef<'a>)> = Vec::new();
        for &i in self.idx.pred(v::RDF_TYPE) {
            let tr = &self.idx.t[i];
            if let (NamedOrBlankNode::BlankNode(b), Term::NamedNode(o)) = (&tr.subject, &tr.object)
                && o.as_str() == v::OWL_AXIOM
            {
                nodes.push((i, b.as_ref()));
            }
        }
        for (ti, x) in nodes {
            if self.refused.get() {
                return;
            }
            let xk = KeyRef::BlankNode(x);
            let (Some((si, s)), Some((pi, Term::NamedNode(p))), Some((oi, o))) = (
                self.idx.one(xk, v::OWL_ANNOTATED_SOURCE),
                self.idx.one(xk, v::OWL_ANNOTATED_PROPERTY),
                self.idx.one(xk, v::OWL_ANNOTATED_TARGET),
            ) else {
                continue;
            };
            let Some(sk) = key_ref_of(s.as_ref()) else {
                continue;
            };
            let main = self
                .idx
                .about(sk)
                .iter()
                .copied()
                .find(|j| self.idx.t[*j].predicate == *p && self.idx.t[*j].object == *o);
            let Some(m) = main else {
                self.warn(
                    "missing-main",
                    format!(
                        "the owl:Axiom node _:{} annotates a triple the graph does not hold",
                        x.as_str()
                    ),
                    vec![ti, si, pi, oi],
                );
                continue;
            };
            if self.used[m] && !self.annotated_main.contains(&m) {
                continue;
            }
            let Some((kind, mut ts)) = self.axiom_of_main(m, true) else {
                continue;
            };
            let (anns, ats) = self.take_annotations(xk);
            ts.extend([ti, si, pi, oi]);
            ts.extend(ats);
            self.annotated_main.insert(m);
            ts.push(m);
            self.commit(kind, anns, ts, Some(m));
        }
    }

    /// The axioms represented by blank nodes: `owl:AllDisjointClasses`,
    /// `owl:AllDisjointProperties`, `owl:AllDifferent` and
    /// `owl:NegativePropertyAssertion`.
    fn blank_axioms(&mut self) {
        let mut nodes: Vec<(usize, BlankNodeRef<'a>, &'a str)> = Vec::new();
        for &i in self.idx.pred(v::RDF_TYPE) {
            let tr = &self.idx.t[i];
            if let (NamedOrBlankNode::BlankNode(b), Term::NamedNode(o)) = (&tr.subject, &tr.object)
                && matches!(
                    o.as_str(),
                    v::OWL_ALL_DISJOINT_CLASSES
                        | v::OWL_ALL_DISJOINT_PROPERTIES
                        | v::OWL_ALL_DIFFERENT
                        | v::OWL_NEGATIVE_PROPERTY_ASSERTION
                )
            {
                nodes.push((i, b.as_ref(), o.as_str()));
            }
        }
        let mut unmapped = BTreeMap::new();
        for (ti, x, ty) in nodes {
            if self.refused.get() {
                return;
            }
            if self.used[ti] {
                continue;
            }
            if self.terms
                && matches!(
                    ty,
                    v::OWL_ALL_DIFFERENT | v::OWL_NEGATIVE_PROPERTY_ASSERTION
                )
            {
                continue;
            }
            let xk = KeyRef::BlankNode(x);
            let parsed = if ty == v::OWL_NEGATIVE_PROPERTY_ASSERTION {
                self.negative_assertion(xk)
            } else {
                self.members_axiom(xk, ty)
            };
            let Some((kind, mut ts)) = parsed else {
                if !self.strict && !self.terms && ty != v::OWL_NEGATIVE_PROPERTY_ASSERTION {
                    // Order the warnings independently of the order of the type triples.
                    let cost = if unmapped.is_empty() { 1024 } else { 256 };
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        unmapped.entry((ty, x.as_str()))
                    {
                        if !self.admit(cost) {
                            return;
                        }
                        entry.insert(ti);
                    }
                }
                continue;
            };
            ts.push(ti);
            let (anns, ats) = self.take_annotations(xk);
            ts.extend(ats);
            // the node's type triple is the root of the axiom, which has no main triple
            self.account(ti, &kind);
            self.commit(kind, anns, ts, None);
        }
        for ((ty, node), ti) in unmapped {
            if !self.admit(256 + ty.len() + node.len()) {
                return;
            }
            self.warn(
                "unmapped",
                format!("<{ty}> at _:{node} has unmappable members and was left unmapped"),
                vec![ti],
            );
        }
    }

    fn members_axiom(&mut self, x: KeyRef<'a>, ty: &str) -> Option<(AxiomKind, Vec<usize>)> {
        let (mi, l) = match self.idx.one(x, v::OWL_MEMBERS) {
            Some(m) => m,
            None if ty == v::OWL_ALL_DIFFERENT => self.idx.one(x, v::OWL_DISTINCT_MEMBERS)?,
            None => return None,
        };
        let list = self.list(l.as_ref())?;
        if list.value.len() < 2 {
            return None;
        }
        let mut ts = vec![mi];
        ts.extend(list.triples);
        let kind = match ty {
            v::OWL_ALL_DISJOINT_CLASSES => {
                let mut items = Vec::with_capacity(list.value.len());
                for item in list.value {
                    let c = self.class_expression(item)?;
                    ts.extend(c.triples);
                    items.push(c.value);
                }
                AxiomKind::DisjointClasses(items.into())
            }
            v::OWL_ALL_DISJOINT_PROPERTIES => {
                let mut ops = Vec::with_capacity(list.value.len());
                let mut opts = Vec::new();
                for &item in &list.value {
                    match self.ope(item) {
                        Some(e) => {
                            opts.extend(e.triples);
                            ops.push(e.value);
                        }
                        None => break,
                    }
                }
                if ops.len() == list.value.len() {
                    ts.extend(opts);
                    if self.terms {
                        ops.sort_unstable();
                        ops.dedup();
                        if ops.len() < 2 {
                            return None;
                        }
                    }
                    AxiomKind::DisjointObjectProperties(ops.into())
                } else {
                    let mut dps = Vec::with_capacity(list.value.len());
                    for item in list.value {
                        dps.push(self.dpe(item)?);
                    }
                    if self.terms {
                        dps.sort_unstable();
                        dps.dedup();
                        if dps.len() < 2 {
                            return None;
                        }
                    }
                    AxiomKind::DisjointDataProperties(dps.into())
                }
            }
            _ => {
                let mut items = Vec::with_capacity(list.value.len());
                for item in list.value {
                    items.push(self.individual(item)?);
                }
                AxiomKind::DifferentIndividuals(items.into())
            }
        };
        Some((kind, ts))
    }

    fn negative_assertion(&mut self, x: KeyRef<'a>) -> Option<(AxiomKind, Vec<usize>)> {
        let (si, s) = self.idx.one(x, v::OWL_SOURCE_INDIVIDUAL)?;
        let (pi, p) = self.idx.one(x, v::OWL_ASSERTION_PROPERTY)?;
        let source = self.individual(s.as_ref())?;
        let mut ts = vec![si, pi];
        if let Some((oi, o)) = self.idx.one(x, v::OWL_TARGET_INDIVIDUAL) {
            if self.idx.one(x, v::OWL_TARGET_VALUE).is_some() {
                return None;
            }
            let e = self.ope(p.as_ref())?;
            ts.push(oi);
            ts.extend(e.triples);
            let target = self.individual(o.as_ref())?;
            return Some((
                AxiomKind::NegativeObjectPropertyAssertion(e.value, source, target),
                ts,
            ));
        }
        let (oi, o) = self.idx.one(x, v::OWL_TARGET_VALUE)?;
        let Term::Literal(l) = o else { return None };
        let d = self.dpe(p.as_ref())?;
        ts.push(oi);
        Some((
            AxiomKind::NegativeDataPropertyAssertion(d, source, Literal(l.clone())),
            ts,
        ))
    }

    /// SWRL `swrl:Imp` rules in RDF (item 970).
    fn swrl_rules(&mut self) {
        let mut var_triples: FxHashMap<&'a str, Vec<usize>> = FxHashMap::default();
        let mut imps: Vec<(usize, KeyRef<'a>)> = Vec::new();
        for (index, &i) in self.idx.pred(v::RDF_TYPE).iter().enumerate() {
            if index.is_multiple_of(256) && !self.admit(0) {
                return;
            }
            if self.used[i] {
                continue;
            }
            let tr = &self.idx.t[i];
            if let Term::NamedNode(o) = &tr.object {
                match o.as_str() {
                    v::SWRL_VARIABLE => {
                        if let NamedOrBlankNode::NamedNode(n) = &tr.subject {
                            var_triples.entry(n.as_str()).or_default().push(i);
                        }
                    }
                    v::SWRL_IMP => {
                        imps.push((i, tr.subject.as_ref()));
                    }
                    _ => {}
                }
            }
        }
        if imps.is_empty() {
            return;
        }
        for (ti, xk) in imps {
            if !self.admit(512) {
                return;
            }
            if self.used[ti] {
                continue;
            }
            let Some((bi, body_head)) = self.idx.one(xk, v::SWRL_BODY) else {
                self.warn(
                    "malformed-swrl-rule",
                    "SWRL rule is missing swrl:body and was left unmapped".into(),
                    vec![ti],
                );
                continue;
            };
            let Some((hi, head_head)) = self.idx.one(xk, v::SWRL_HEAD) else {
                self.warn(
                    "malformed-swrl-rule",
                    "SWRL rule is missing swrl:head and was left unmapped".into(),
                    vec![ti],
                );
                continue;
            };
            let mut ts = vec![ti, bi, hi];
            let mut used_vars: Vec<&'a str> = Vec::new();
            let Some(body) =
                self.swrl_atom_list(body_head.as_ref(), &var_triples, &mut ts, &mut used_vars)
            else {
                self.warn(
                    "malformed-swrl-rule",
                    "SWRL rule body contains a malformed or unsupported atom and was left unmapped"
                        .into(),
                    vec![ti, bi],
                );
                continue;
            };
            let Some(head) =
                self.swrl_atom_list(head_head.as_ref(), &var_triples, &mut ts, &mut used_vars)
            else {
                self.warn(
                    "malformed-swrl-rule",
                    "SWRL rule head contains a malformed or unsupported atom and was left unmapped"
                        .into(),
                    vec![ti, hi],
                );
                continue;
            };
            let rule = DlSafeRule { body, head };
            let dl_safe = rule.is_dl_safe();
            let (anns, ats) = self.take_annotations(xk);
            ts.extend(ats);
            for v_iri in used_vars {
                if !self.admit(0) {
                    return;
                }
                // Only the first successfully parsed rule consumes the
                // declarations. Keep the key for variable recognition in
                // later rules, but append each graph's index at most once.
                if let Some(vis) = var_triples.get_mut(v_iri) {
                    for (pos, vi) in vis.drain(..).enumerate() {
                        if pos % 256 == 255 && !self.admit(0) {
                            return;
                        }
                        if !self.used[vi] {
                            ts.push(vi);
                        }
                    }
                }
            }
            if !dl_safe {
                self.warn("unsafe-rule", "SWRL rule is not DL-safe".into(), vec![ti]);
            }
            let kind = AxiomKind::DlSafeRule(rule);
            self.account(ti, &kind);
            self.commit(kind, anns, ts, None);
        }
    }

    fn swrl_atom_list(
        &mut self,
        head: TermRef<'a>,
        var_triples: &FxHashMap<&'a str, Vec<usize>>,
        ts: &mut Vec<usize>,
        used_vars: &mut Vec<&'a str>,
    ) -> Option<Vec<SwrlAtom>> {
        let mut atoms = Vec::new();
        let mut cur = head;
        let mut seen: FxHashSet<KeyRef<'a>> = FxHashSet::default();
        loop {
            if matches!(cur, TermRef::NamedNode(n) if n.as_str() == v::RDF_NIL) {
                return Some(atoms);
            }
            let cell = match cur {
                TermRef::BlankNode(b) => KeyRef::BlankNode(b),
                TermRef::NamedNode(n) => KeyRef::NamedNode(n),
                _ => return None,
            };
            if !seen.insert(cell) || seen.len() > 65536 {
                return None;
            }
            let (fi, first) = self.idx.one(cell, v::RDF_FIRST)?;
            let (ri, rest) = self.idx.one(cell, v::RDF_REST)?;
            ts.push(fi);
            ts.push(ri);
            if let Some(ati) = self.idx.has_type(cell, v::SWRL_ATOM_LIST) {
                ts.push(ati);
            }
            if let Some(lti) = self.idx.has_type(cell, v::RDF_LIST) {
                ts.push(lti);
            }
            // Shared tails and repeated atoms can expand well beyond the
            // number of triples. Admit every occurrence before copying it.
            if !self.admit(2 * size_of::<SwrlAtom>() + 512) {
                return None;
            }
            if self.admission.is_some() {
                let key = key_ref_of(first.as_ref())?;
                for &i in self.idx.about(key) {
                    if !self.admit(triple_payload(&self.idx.t[i]).checked_mul(4)?) {
                        return None;
                    }
                }
            }
            let atom = self.swrl_atom(first.as_ref(), var_triples, ts, used_vars)?;
            atoms.push(atom);
            cur = rest.as_ref();
        }
    }

    fn swrl_iarg(
        &mut self,
        t: TermRef<'a>,
        var_triples: &FxHashMap<&'a str, Vec<usize>>,
        used_vars: &mut Vec<&'a str>,
    ) -> Option<SwrlIArg> {
        if let TermRef::NamedNode(n) = t
            && var_triples.contains_key(n.as_str())
        {
            used_vars.push(n.as_str());
            return Some(SwrlIArg::Variable(SwrlVariable(n.into_owned())));
        }
        Some(SwrlIArg::Individual(self.individual(t)?))
    }

    fn swrl_darg(
        &mut self,
        t: TermRef<'a>,
        var_triples: &FxHashMap<&'a str, Vec<usize>>,
        used_vars: &mut Vec<&'a str>,
    ) -> Option<SwrlDArg> {
        match t {
            TermRef::NamedNode(n) if var_triples.contains_key(n.as_str()) => {
                used_vars.push(n.as_str());
                Some(SwrlDArg::Variable(SwrlVariable(n.into_owned())))
            }
            TermRef::NamedNode(n) if !self.strict => {
                Some(SwrlDArg::Variable(SwrlVariable(n.into_owned())))
            }
            TermRef::Literal(l) => Some(SwrlDArg::Literal(Literal(l.into_owned()))),
            _ => None,
        }
    }

    fn swrl_atom(
        &mut self,
        t: TermRef<'a>,
        var_triples: &FxHashMap<&'a str, Vec<usize>>,
        ts: &mut Vec<usize>,
        used_vars: &mut Vec<&'a str>,
    ) -> Option<SwrlAtom> {
        let ak = match t {
            TermRef::BlankNode(b) => KeyRef::BlankNode(b),
            TermRef::NamedNode(n) => KeyRef::NamedNode(n),
            _ => return None,
        };
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_CLASS_ATOM) {
            let (pi, c_term) = self.idx.one(ak, v::SWRL_CLASS_PREDICATE)?;
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let ce = self.class_expression(c_term.as_ref())?;
            let arg = self.swrl_iarg(a1_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, pi, a1i]);
            ts.extend(ce.triples);
            return Some(SwrlAtom::ClassAtom(ce.value, arg));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_DATA_RANGE_ATOM) {
            let (pi, r_term) = self.idx.one(ak, v::SWRL_DATA_RANGE)?;
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let dr = self.data_range(r_term.as_ref())?;
            let arg = self.swrl_darg(a1_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, pi, a1i]);
            ts.extend(dr.triples);
            return Some(SwrlAtom::DataRangeAtom(dr.value, arg));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_INDIVIDUAL_PROPERTY_ATOM) {
            let (pi, p_term) = self.idx.one(ak, v::SWRL_PROPERTY_PREDICATE)?;
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let (a2i, a2_term) = self.idx.one(ak, v::SWRL_ARGUMENT2)?;
            let ope = self.ope(p_term.as_ref())?;
            let a1 = self.swrl_iarg(a1_term.as_ref(), var_triples, used_vars)?;
            let a2 = self.swrl_iarg(a2_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, pi, a1i, a2i]);
            ts.extend(ope.triples);
            return Some(SwrlAtom::ObjectPropertyAtom(ope.value, a1, a2));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_DATAVALUED_PROPERTY_ATOM) {
            let (pi, p_term) = self.idx.one(ak, v::SWRL_PROPERTY_PREDICATE)?;
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let (a2i, a2_term) = self.idx.one(ak, v::SWRL_ARGUMENT2)?;
            let dp = self.dpe(p_term.as_ref())?;
            let a1 = self.swrl_iarg(a1_term.as_ref(), var_triples, used_vars)?;
            let a2 = self.swrl_darg(a2_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, pi, a1i, a2i]);
            return Some(SwrlAtom::DataPropertyAtom(dp, a1, a2));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_SAME_INDIVIDUAL_ATOM) {
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let (a2i, a2_term) = self.idx.one(ak, v::SWRL_ARGUMENT2)?;
            let a1 = self.swrl_iarg(a1_term.as_ref(), var_triples, used_vars)?;
            let a2 = self.swrl_iarg(a2_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, a1i, a2i]);
            return Some(SwrlAtom::SameIndividualAtom(a1, a2));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_DIFFERENT_INDIVIDUALS_ATOM) {
            let (a1i, a1_term) = self.idx.one(ak, v::SWRL_ARGUMENT1)?;
            let (a2i, a2_term) = self.idx.one(ak, v::SWRL_ARGUMENT2)?;
            let a1 = self.swrl_iarg(a1_term.as_ref(), var_triples, used_vars)?;
            let a2 = self.swrl_iarg(a2_term.as_ref(), var_triples, used_vars)?;
            ts.extend([ti, a1i, a2i]);
            return Some(SwrlAtom::DifferentIndividualsAtom(a1, a2));
        }
        if let Some(ti) = self.idx.has_type(ak, v::SWRL_BUILTIN_ATOM) {
            let (bi, b_term) = self.idx.one(ak, v::SWRL_BUILTIN)?;
            let Term::NamedNode(b_iri) = b_term else {
                return None;
            };
            let (ai, args_head) = self.idx.one(ak, v::SWRL_ARGUMENTS)?;
            let list = self.list(args_head.as_ref())?;
            if list.value.is_empty() {
                return None;
            }
            if !self.admit(list.value.len().checked_mul(size_of::<SwrlDArg>())?) {
                return None;
            }
            let mut args = Vec::with_capacity(list.value.len());
            for item in list.value {
                if !self.admit(0) {
                    return None;
                }
                args.push(self.swrl_darg(item, var_triples, used_vars)?);
            }
            ts.extend([ti, bi, ai]);
            ts.extend(list.triples);
            return Some(SwrlAtom::BuiltInAtom(b_iri.clone(), args));
        }
        None
    }

    /// Table 16 for the triples left.
    fn plain_axioms(&mut self) {
        const WINDOW: usize = 32 * 1024;
        let triples = self.idx.t;
        if triples.len() < WINDOW {
            for i in 0..triples.len() {
                if self.refused.get() {
                    return;
                }
                self.plain_root(i, FlatRoot::Other);
            }
            return;
        }
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        for (window, chunk) in triples.chunks(WINDOW).enumerate() {
            // A fixed tag array bounds speculation. Worker ranges can
            // split a subject because only the frozen typing table is
            // read. A failed spawn leaves the ordinary serial mapper.
            let mut tags = [FlatRoot::Other; WINDOW];
            let typing = &self.typing;
            let width = chunk.len().div_ceil(workers).max(4096);
            std::thread::scope(|scope| {
                let mut parts = chunk
                    .chunks(width)
                    .zip(tags[..chunk.len()].chunks_mut(width));
                let first = parts.next().unwrap();
                for (ts, out) in parts {
                    let _ = std::thread::Builder::new()
                        .spawn_scoped(scope, move || flat_roots(ts, typing, out));
                }
                flat_roots(first.0, typing, first.1);
            });
            for (offset, &tag) in tags[..chunk.len()].iter().enumerate() {
                if self.refused.get() {
                    return;
                }
                self.plain_root(window * WINDOW + offset, tag);
            }
        }
    }

    fn plain_root(&mut self, i: usize, tag: FlatRoot) {
        // A preceding structure may have consumed this row since the
        // worker inspected it. Commit in order through the same ledger.
        if self.used[i] {
            return;
        }
        let tr = &self.idx.t[i];
        if let (NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (&tr.subject, &tr.object) {
            let kind = match tag {
                FlatRoot::Declaration(k) => {
                    Some(AxiomKind::Declaration(Entity::of_kind(k, s.clone())))
                }
                FlatRoot::SubClass => Some(AxiomKind::SubClassOf(
                    ClassExpression::Class(Class(s.clone())),
                    ClassExpression::Class(Class(o.clone())),
                )),
                FlatRoot::Other => None,
            };
            if let Some(kind) = kind {
                self.commit(kind, BTreeSet::new(), vec![i], Some(i));
                return;
            }
        }
        if let NamedOrBlankNode::BlankNode(b) = &tr.subject
            && self.rind.contains(&b.as_ref())
        {
            return;
        }
        if !self.is_ap(tr.predicate.as_str())
            && let Some((kind, ts)) = self.axiom_of_main(i, false)
        {
            self.commit(kind, BTreeSet::new(), ts, Some(i));
        }
    }

    /// The annotation assertions of the nodes outside RIND (Table 17's last step).
    fn annotation_assertions(&mut self) {
        let mut subjects: Vec<(KeyRef<'a>, usize)> = self
            .ann_triples
            .iter()
            .filter_map(|(&k, ts)| ts.first().map(|&first| (k, first)))
            .collect();
        subjects.sort_unstable_by(|a, b| cmp_key_display(a.0, b.0).then_with(|| a.1.cmp(&b.1)));
        let has_ann_nodes = !self.ann_nodes.is_empty();
        let mut anns = Vec::new();
        for (x, _) in subjects {
            if self.refused.get() {
                return;
            }
            if self.onodes.contains(&x) {
                continue;
            }
            if let NamedOrBlankNodeRef::BlankNode(b) = x
                && self.rind.contains(&b)
            {
                continue;
            }
            let triple_count = self.ann_triples.get(&x).map_or(0, Vec::len);
            let mut subject: Option<AnnotationSubject> = None;
            for pos in 0..triple_count {
                if self.refused.get() {
                    return;
                }
                let i = self.ann_triples[&x][pos];
                anns.clear();
                if !self.annotation_for_triple(x, i, 0, has_ann_nodes, &mut anns) {
                    return;
                }
                if anns.is_empty() {
                    continue;
                }
                if subject.is_none() {
                    subject = Some(match x {
                        NamedOrBlankNodeRef::NamedNode(n) => AnnotationSubject::Iri(n.into_owned()),
                        NamedOrBlankNodeRef::BlankNode(b) => {
                            AnnotationSubject::Anonymous(AnonymousIndividual::new(b.as_str()))
                        }
                    });
                }
                let is_last_triple = pos + 1 == triple_count;
                let mut iter = anns.drain(..).peekable();
                while let Some(a) = iter.next() {
                    if self.refused.get() {
                        return;
                    }
                    let Annotation {
                        property,
                        value,
                        annotations,
                    } = a.value;
                    let main = a.triples.first().copied();
                    let subj = if is_last_triple && iter.peek().is_none() {
                        subject.take().expect("subject")
                    } else {
                        subject.as_ref().expect("subject").clone()
                    };
                    self.commit(
                        AxiomKind::AnnotationAssertion(property, subj, value),
                        annotations,
                        a.triples,
                        main,
                    );
                    if self.refused.get() {
                        return;
                    }
                }
            }
        }
    }

    fn header_annotations(&mut self) {
        for n in 0..self.headers.len() {
            let node = self.headers[n].1;
            let (anns, ts) = self.take_annotations(node);
            for i in ts {
                self.used[i] = true;
            }
            self.headers[n].2.annotations = anns;
        }
    }
}

fn inferable_predicate(p: &str) -> bool {
    !v::is_reserved(p) && !p.starts_with(v::SWRL)
}

#[cfg(test)]
mod read_determinism_tests;
#[cfg(test)]
mod terminology_tests;

#[test]
fn declaring_the_repaired_property_makes_both_rdf_readers_agree() {
    use oxrdfio::{RdfFormat, RdfParser};
    let read = |mode, declaration: &str| {
        let text = format!(
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .
            <urn:A> a owl:Class . <urn:B> a owl:Class .
            <urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf>
                [ a owl:Restriction ; owl:onProperty <urn:p> ; owl:someValuesFrom <urn:B> ] .
            {declaration}"
        );
        let graph = RdfParser::from_format(RdfFormat::Turtle)
            .for_reader(text.as_bytes())
            .map(|q| Triple::from(q.unwrap()));
        read_graph(
            graph,
            ReadOptions {
                mode,
                ..Default::default()
            },
        )
    };
    let strict = read(Mode::Strict, "");
    let repaired = read(Mode::Lenient, "");
    assert!(
        strict
            .errors()
            .any(|d| d.code == "unmapped" && d.severity == Severity::Error)
    );
    assert!(
        repaired
            .errors()
            .any(|d| d.code == "undeclared" && d.severity == Severity::Warning)
    );
    let logical = |o: &Ontology| {
        o.axiom_set()
            .filter(|a| a.axiom_type() != AxiomType::Declaration)
            .cloned()
            .collect::<BTreeSet<_>>()
    };
    assert!(logical(&strict).is_empty());
    assert_eq!(logical(&repaired).len(), 1);
    for mode in [Mode::Strict, Mode::Lenient] {
        let declared = read(mode, "<urn:p> a owl:ObjectProperty .");
        assert!(declared.errors().next().is_none());
        assert_eq!(logical(&declared), logical(&repaired));
    }
}
