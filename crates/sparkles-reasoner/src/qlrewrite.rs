//! OWL 2 QL query rewriting (spec F17 §7): a basic graph pattern becomes a union of basic
//! graph patterns over the stored facts, by the PerfectRef procedure of Calvanese, De
//! Giacomo, Lembo, Lenzerini and Rosati ("Tractable reasoning and efficient query answering
//! in description logics: the DL-Lite family", 2007).
//!
//! **The TBox.** [`Tbox::read`] reads the terminology of the input graphs with
//! `sparkles-owl` and keeps the axioms that the OWL 2 QL grammar allows
//! ([`sparkles_owl::profiles::partition`]). It keeps their positive inclusions in DL-Lite_R
//! form: `B1 ⊑ B2` between basic concepts, a class `A` or `∃R` for a property or inverse
//! property `R`, and `R1 ⊑ R2` between properties. A qualified existential `B ⊑ ∃R.A` is
//! normalized with a fresh property `Q`, as `Q ⊑ R`, `B ⊑ ∃Q` and `∃Q⁻ ⊑ A`. No stored fact
//! uses `Q`, so a branch that still names it matches nothing and is dropped. `owl:Thing`
//! and a data existential with a datatype may stand on the left of an inclusion, and a
//! property may be reflexive. A terminology triple of an undeclared property, which maps
//! to no axiom, is read as the inclusion it would state with a declaration. Negative
//! inclusions (disjointness, irreflexivity, asymmetry and complements) do not change the
//! answers of a consistent ontology and are left out.
//!
//! **PerfectRef.** An atom is `A(t)` for a pattern `t rdf:type A` with a class `A`, or
//! `P(t1, t2)` for a pattern `t1 P t2`. A term is a variable, a constant or `_`, a
//! non-distinguished variable that occurs once. A variable is distinguished when the
//! context of its pattern reads its value, which the algebra's scopes decide (`Needed`).
//! The procedure replaces each atom by the atoms that imply it under an applicable
//! inclusion, unifies pairs of atoms, and repeats until no new query appears. `A(x)` is
//! implied through `B ⊑ A`, `P(x, _)` through `B ⊑ ∃P`, `P(_, x)` through `B ⊑ ∃P⁻` and
//! `P(x, y)` through `R ⊑ P`. Two atoms carry what a triple pattern cannot state: the
//! individual atom `owl:Thing(t)`, which `owl:Thing ⊑ B` and a reflexive property, whose
//! two terms are unified, make, and the datatype atom `∃v. P(t, v) ∧ D(v)`, which a data
//! existential on the left makes. A distinguished variable that a unification binds to a
//! constant or to another distinguished variable is bound again in the branch, with
//! `LET`, so that every branch gives the same variables. `LET` tests a value the
//! variable already has, from the row of an enclosing `EXISTS` or `LATERAL`, where `BIND`
//! would not.
//!
//! **The result.** A rewritten pattern is `DISTINCT` over the projection of its variables
//! of the union of its branches, each read in the query's default graph and the named
//! input graphs. A branch that leaves a variable to an unnamed individual adds a row only
//! where one anti-join finds no branch that names more of them with the same values, or,
//! when the statistics give it far fewer rows than those branches, where `NOT EXISTS`
//! finds none for the row. A
//! pattern that no inclusion changes is left as it is. A pattern that the procedure cannot
//! express, such as one with a variable predicate or class, a predicate or class of the
//! RDF, RDFS or OWL vocabularies, or an RDF-star term, is left for a demand program whose
//! rules are the OWL 2 QL inclusions (`FallbackRules`), and so is a pattern whose
//! rewriting passes the bound on branches. The union streams as the planner plans any
//! union.

use crate::inputs::{self, Inputs};
use oxrdf::{NamedNode, Term, Variable};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::Query;
use spargebra::algebra::{
    AggregateExpression, Expression, Function, GraphPattern, OrderExpression,
};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};
use sparkles_core::error::Result;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::sparql::exec::PlanInfo;
use sparkles_core::sparql::reasoning::{GuardedRewritten, Rewritten, SessionRequest};
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_owl::model::{
    AxiomKind, ClassExpression as Ce, DataRange, ObjectPropertyExpression as Ope,
    SubObjectPropertyExpression,
};
use sparkles_owl::vocab::{
    OWL_EQUIVALENT_CLASS, OWL_EQUIVALENT_PROPERTY, OWL_INVERSE_OF, OWL_NAMED_INDIVIDUAL,
    OWL_REFLEXIVE_PROPERTY, OWL_SYMMETRIC_PROPERTY, RDF_TYPE, RDFS_DATATYPE, RDFS_DOMAIN,
    RDFS_RANGE, RDFS_SUB_CLASS_OF, RDFS_SUB_PROPERTY_OF, is_builtin_datatype as is_datatype,
};
use std::sync::Arc;

/// The most branches the rewriting of one basic graph pattern may have, by default
/// (`budget.maxUnion`, spec F17 §7).
pub const DEFAULT_MAX_UNION: usize = 1_024;

/// When at least two atoms in a basic graph pattern have named class or property
/// hierarchies whose product passes this bound, the rewriter factors homogeneous
/// named subclasses and subproperties into `VALUES` bindings before combinatorial
/// `UNION` expansion.
const FLAT_MULTI_ATOM_LIMIT: usize = 16;

#[cfg(test)]
thread_local! {
    /// Turns `VALUES` factoring off in tests to differentially verify parity against flat
    /// `PerfectRef` on the exact same store and queries.
    static DISABLE_FACTORING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Fixes the check of the rows left to unnamed individuals, `Some(true)` the per-row
    /// `NOT EXISTS` and `Some(false)` the anti-join, for the tests and the measurement
    /// that compare them. `None` leaves the choice to the statistics.
    static WITNESS_CHECK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn fixed_witness_check() -> Option<bool> {
    #[cfg(test)]
    {
        WITNESS_CHECK.get()
    }
    #[cfg(not(test))]
    {
        None
    }
}

/// A group left to unnamed individuals checks its rows one by one with `NOT EXISTS` when
/// the statistics give it fewer rows than this fraction of its wider groups' rows, and
/// with one anti-join otherwise. On 200,000 stored subjects and a union of three wider
/// branches, 16 such rows took 5.4 ms per row against 11.0 ms with the anti-join, and
/// 200,000 took 73.3 ms against 12.0 ms, so a probe costs about ten times a row of the
/// anti-join's key set.
const PER_ROW_FRACTION: f64 = 0.1;

fn factoring_enabled() -> bool {
    #[cfg(test)]
    {
        !DISABLE_FACTORING.get()
    }
    #[cfg(not(test))]
    {
        true
    }
}

/// An estimate of the bytes one terminology triple takes while the axioms are parsed: the
/// triple, its parsed structure and its share of the ontology's indexes.
const TRIPLE_BYTES: usize = 512;

/// The most axioms outside the profile that a TBox names in its warnings.
const MAX_LISTED: usize = 20;

/// An estimate of the bytes one rule of the fallback program takes, as text and parsed.
const FALLBACK_RULE_BYTES: usize = 768;

const OWL: &str = "http://www.w3.org/2002/07/owl#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const RDFS_LITERAL: &str = "http://www.w3.org/2000/01/rdf-schema#Literal";

/// A property or the inverse of one, by symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Role {
    p: u32,
    inv: bool,
}

impl Role {
    fn inverse(self) -> Role {
        Role {
            p: self.p,
            inv: !self.inv,
        }
    }
}

/// A basic concept of DL-Lite: a class, or the domain of a role. `Top` is `owl:Thing`,
/// which only the left of an inclusion holds, and `DataExists(u, d)` is the domain of a
/// data property `u` restricted to the values of the datatype `d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Basic {
    Class(u32),
    Exists(Role),
    Top,
    DataExists(u32, u32),
}

/// The positive inclusions of an OWL 2 QL ontology in DL-Lite_R form (see the module
/// documentation).
#[derive(Debug, Default)]
pub struct Tbox {
    /// the IRI of each symbol; `None` for a property made by normalization
    names: Vec<Option<String>>,
    index: FxHashMap<String, u32>,
    /// for a basic concept, the basic concepts it directly subsumes (`B ⊑ key`)
    concepts: FxHashMap<Basic, Vec<Basic>>,
    /// for a named property `p`, the roles `R` with `R ⊑ p`
    roles: FxHashMap<u32, Vec<Role>>,
    /// the reflexive properties
    reflexive: FxHashSet<u32>,
    /// the properties known to be object properties, whose values are individuals: those
    /// an object property axiom names, and those declared or typed as object properties
    objects: FxHashSet<u32>,
    /// for a data property `p` and a datatype `d`, the datatypes `d'` within `d` whose
    /// existential `∃p.d'` some basic concept implies: `∃p.d' ⊑ ∃p.d`
    narrower: FxHashMap<(u32, u32), Vec<u32>>,
    /// whether an inclusion has `owl:Thing` or a datatype existential on its left, or a
    /// property is reflexive: the rewriting then makes atoms that the factored rewriting
    /// does not hold
    extended: bool,
    /// the rules of the inclusions for the `owl-rl` demand program of a pattern the
    /// rewriting leaves, made when a session first needs them
    fallback: std::sync::OnceLock<Arc<FallbackRules>>,
    /// the commit whose terminology these axioms were read from, by the cache, which
    /// reads them again on a commit that changes a terminology triple of an input graph
    pub checked_at: u64,
    /// the length of that commit's delta vocabulary: an earlier commit with a shorter
    /// one may not know the terms of a terminology triple that differs
    dvocab_len: u64,
    /// the axioms of the terminology the profile allows
    pub axioms: usize,
    /// the axioms outside OWL 2 QL, as messages, at most [`MAX_LISTED`]
    pub outside: Vec<String>,
    /// the number of axioms outside OWL 2 QL
    pub outside_count: usize,
    /// the axioms of OWL 2 QL that the rewriting does not use, as messages
    pub unused: Vec<String>,
    /// the terminology triples that map to no OWL axiom and state no inclusion the
    /// rewriting reads, such as a triple of a restriction without its property
    pub unmapped: usize,
    /// the terminology triples that the OWL reader left unmapped because a property or
    /// class they name is undeclared, and that the rewriting reads after the parse as the
    /// inclusion they state. A triple whose undeclared terms the lenient reader typed
    /// itself maps to an axiom and is not counted, and neither is one whose terms are
    /// declared with conflicting kinds, which the rewriting does not read.
    pub untyped: usize,
}

impl Tbox {
    fn sym(&mut self, iri: &str) -> u32 {
        if let Some(&s) = self.index.get(iri) {
            return s;
        }
        let s = self.names.len() as u32;
        self.names.push(Some(iri.to_string()));
        self.index.insert(iri.to_string(), s);
        s
    }

    fn fresh(&mut self) -> u32 {
        self.names.push(None);
        (self.names.len() - 1) as u32
    }

    fn lookup(&self, iri: &str) -> Option<u32> {
        self.index.get(iri).copied()
    }

    fn is_aux(&self, s: u32) -> bool {
        self.names.get(s as usize).is_some_and(|n| n.is_none())
    }

    /// Whether any inclusion has `p` on its right: a pattern on `p` can change.
    fn affects_role(&self, p: u32) -> bool {
        self.roles.get(&p).is_some_and(|v| !v.is_empty())
            || self.reflexive.contains(&p)
            || [false, true].into_iter().any(|inv| {
                self.concepts
                    .get(&Basic::Exists(Role { p, inv }))
                    .is_some_and(|v| !v.is_empty())
            })
    }

    fn affects_class(&self, a: u32) -> bool {
        self.concepts
            .get(&Basic::Class(a))
            .is_some_and(|v| !v.is_empty())
    }

    fn add_concept(&mut self, sub: Basic, sup: Basic) {
        if sub != sup {
            self.extended |= matches!(sub, Basic::Top | Basic::DataExists(..));
            let v = self.concepts.entry(sup).or_default();
            if !v.contains(&sub) {
                v.push(sub);
            }
        }
    }

    /// `sub ⊑ sup` between roles.
    fn add_role(&mut self, sub: Role, sup: Role) {
        let (sub, sup) = if sup.inv {
            (sub.inverse(), sup.inverse())
        } else {
            (sub, sup)
        };
        if sub != sup {
            let v = self.roles.entry(sup.p).or_default();
            if !v.contains(&sub) {
                v.push(sub);
            }
        }
    }

    /// The role of an object property expression, whose property is an object property.
    fn role(&mut self, r: &Ope) -> Role {
        let role = match r {
            Ope::Property(p) => Role {
                p: self.sym(p.as_str()),
                inv: false,
            },
            Ope::InverseOf(p) => Role {
                p: self.sym(p.as_str()),
                inv: true,
            },
        };
        self.objects.insert(role.p);
        role
    }

    /// The basic concept of a subclass expression, if OWL 2 QL allows it there and the
    /// rewriting uses it. `owl:Thing` is [`Basic::Top`], and a data existential whose
    /// range is a datatype other than `rdfs:Literal` is [`Basic::DataExists`].
    fn sub_basic(&mut self, c: &Ce) -> Option<Basic> {
        match c {
            Ce::Class(a) if a.as_str() == OWL_THING => Some(Basic::Top),
            Ce::Class(a) => Some(Basic::Class(self.sym(a.as_str()))),
            Ce::ObjectSomeValuesFrom(r, f) if matches!(&**f, Ce::Class(t) if t.as_str() == OWL_THING) => {
                Some(Basic::Exists(self.role(r)))
            }
            Ce::DataSomeValuesFrom(us, DataRange::Datatype(t)) if us.len() == 1 => {
                let p = self.sym(us[0].as_str());
                Some(if t.as_str() == RDFS_LITERAL {
                    Basic::Exists(Role { p, inv: false })
                } else {
                    Basic::DataExists(p, self.sym(t.as_str()))
                })
            }
            _ => None,
        }
    }

    /// `sub ⊑ sup` for a superclass expression `sup`. Returns whether it was used.
    fn add_super(&mut self, sub: Basic, sup: &Ce) -> bool {
        match sup {
            Ce::Class(a) if a.as_str() == OWL_THING => true,
            Ce::Class(a) => {
                let a = self.sym(a.as_str());
                self.add_concept(sub, Basic::Class(a));
                true
            }
            Ce::ObjectIntersectionOf(cs) => {
                let mut used = true;
                for c in cs {
                    used &= self.add_super(sub, c);
                }
                used
            }
            // a negative inclusion: no answer of a consistent ontology changes
            Ce::ObjectComplementOf(_) => true,
            Ce::ObjectSomeValuesFrom(r, f) => {
                let r = self.role(r);
                match &**f {
                    Ce::Class(t) if t.as_str() == OWL_THING => {
                        self.add_concept(sub, Basic::Exists(r));
                        true
                    }
                    Ce::Class(a) => {
                        // B ⊑ ∃R.A as Q ⊑ R, B ⊑ ∃Q and ∃Q⁻ ⊑ A
                        let a = self.sym(a.as_str());
                        let q = Role {
                            p: self.fresh(),
                            inv: false,
                        };
                        self.add_role(q, r);
                        self.add_concept(sub, Basic::Exists(q));
                        self.add_concept(Basic::Exists(q.inverse()), Basic::Class(a));
                        true
                    }
                    _ => false,
                }
            }
            // a value of the data property, and one in each datatype of its range, which a
            // data existential with that datatype on the left of an inclusion reads
            Ce::DataSomeValuesFrom(us, range) if us.len() == 1 => {
                let p = self.sym(us[0].as_str());
                self.add_concept(sub, Basic::Exists(Role { p, inv: false }));
                let mut datatypes = Vec::new();
                fn collect<'a>(r: &'a DataRange, out: &mut Vec<&'a str>) {
                    match r {
                        DataRange::Datatype(t) => out.push(t.as_str()),
                        DataRange::IntersectionOf(rs) => rs.iter().for_each(|r| collect(r, out)),
                        _ => {}
                    }
                }
                collect(range, &mut datatypes);
                for d in datatypes {
                    if d != RDFS_LITERAL {
                        let d = self.sym(d);
                        self.add_concept(sub, Basic::DataExists(p, d));
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn add_axiom(&mut self, ax: &AxiomKind) {
        use AxiomKind as K;
        let used = match ax {
            K::SubClassOf(sub, sup) => match self.sub_basic(sub) {
                Some(b) => self.add_super(b, sup),
                None => false,
            },
            K::EquivalentClasses(cs) => {
                let cs: Vec<&Ce> = cs.iter().collect();
                let mut used = true;
                for (i, a) in cs.iter().enumerate() {
                    for (j, b) in cs.iter().enumerate() {
                        if i != j {
                            used &= match self.sub_basic(a) {
                                Some(x) => self.add_super(x, b),
                                None => false,
                            };
                        }
                    }
                }
                used
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                let (a, b) = (self.role(a), self.role(b));
                self.add_role(a, b);
                true
            }
            K::EquivalentObjectProperties(rs) => {
                let rs: Vec<Role> = rs.iter().map(|r| self.role(r)).collect();
                for &a in &rs {
                    for &b in &rs {
                        self.add_role(a, b);
                    }
                }
                true
            }
            K::InverseObjectProperties(a, b) => {
                let (a, b) = (self.role(a), self.role(b));
                self.add_role(a, b.inverse());
                self.add_role(b, a.inverse());
                true
            }
            K::SymmetricObjectProperty(r) => {
                let r = self.role(r);
                self.add_role(r, r.inverse());
                true
            }
            // every individual is related to itself, which the rewriting answers with the
            // individuals of the data (`Atom::Top`)
            K::ReflexiveObjectProperty(r) => {
                let r = self.role(r);
                self.reflexive.insert(r.p);
                self.extended = true;
                true
            }
            K::ObjectPropertyDomain(r, c) => {
                let r = self.role(r);
                self.add_super(Basic::Exists(r), c)
            }
            K::ObjectPropertyRange(r, c) => {
                let r = self.role(r);
                self.add_super(Basic::Exists(r.inverse()), c)
            }
            K::SubDataPropertyOf(a, b) => {
                let (a, b) = (self.sym(a.as_str()), self.sym(b.as_str()));
                self.add_role(Role { p: a, inv: false }, Role { p: b, inv: false });
                true
            }
            K::EquivalentDataProperties(us) => {
                let us: Vec<u32> = us.iter().map(|u| self.sym(u.as_str())).collect();
                for &a in &us {
                    for &b in &us {
                        self.add_role(Role { p: a, inv: false }, Role { p: b, inv: false });
                    }
                }
                true
            }
            K::DataPropertyDomain(u, c) => {
                let u = Role {
                    p: self.sym(u.as_str()),
                    inv: false,
                };
                self.add_super(Basic::Exists(u), c)
            }
            // negative inclusions, datatypes of values, declarations and annotations change
            // no answer of a consistent ontology; assertions are data, which the rewritten
            // query reads where it is stored
            K::DisjointClasses(_)
            | K::DisjointObjectProperties(_)
            | K::DisjointDataProperties(_)
            | K::IrreflexiveObjectProperty(_)
            | K::AsymmetricObjectProperty(_)
            | K::DataPropertyRange(..)
            | K::DatatypeDefinition(..)
            | K::Declaration(_)
            | K::DifferentIndividuals(_)
            | K::ClassAssertion(..)
            | K::ObjectPropertyAssertion(..)
            | K::DataPropertyAssertion(..)
            | K::NegativeObjectPropertyAssertion(..)
            | K::NegativeDataPropertyAssertion(..)
            | K::AnnotationAssertion(..)
            | K::SubAnnotationPropertyOf(..)
            | K::AnnotationPropertyDomain(..)
            | K::AnnotationPropertyRange(..) => true,
            _ => false,
        };
        if !used && self.unused.len() < MAX_LISTED {
            self.unused.push(format!("{ax:?}"));
        }
    }

    /// The TBox of the OWL 2 QL axioms among `triples`, the terminology of an ontology.
    pub fn from_triples(triples: Vec<oxrdf::Triple>) -> Tbox {
        Tbox::from_triples_checked(triples, &|| Ok(())).expect("no stop function fails")
    }

    /// [`from_triples`](Self::from_triples), which checks `stop` between its phases and
    /// while it maps the axioms.
    fn from_triples_checked(
        triples: Vec<oxrdf::Triple>,
        stop: &dyn Fn() -> Result<()>,
    ) -> Result<Tbox> {
        stop()?;
        let ontology = sparkles_owl::read::read_graph(
            triples,
            sparkles_owl::ReadOptions {
                terminology_only: true,
                ..Default::default()
            },
        );
        stop()?;
        let part =
            sparkles_owl::profiles::partition(&ontology, sparkles_owl::profiles::Profile::Ql);
        stop()?;
        let mut t = Tbox {
            unmapped: ontology.unmapped.len(),
            ..Default::default()
        };
        let outside = part.outside_axioms();
        t.outside_count = outside.len();
        for v in part.outside.iter().take(MAX_LISTED) {
            t.outside.push(v.message.clone());
        }
        for (i, ax) in part.inside.iter().enumerate() {
            if i % 256 == 255 {
                stop()?;
            }
            t.axioms += 1;
            t.add_axiom(&ax.kind);
        }
        stop()?;
        // a triple that maps to no axiom, such as the subproperty triple of an undeclared
        // property, still states a DL-Lite inclusion between named classes or properties
        let datatypes: FxHashSet<&str> = ontology
            .triples
            .iter()
            .filter(|x| {
                x.predicate.as_ref() == oxrdf::vocab::rdf::TYPE
                    && matches!(&x.object, Term::NamedNode(c) if c.as_str() == RDFS_DATATYPE)
            })
            .filter_map(|x| match &x.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        let candidates: Vec<Untyped<'_>> = ontology
            .unmapped
            .iter()
            .filter_map(|&ix| ontology.triples.get(ix))
            .filter_map(|x| Untyped::of(x, &datatypes))
            .collect();
        // the kinds the recovered triples give their terms, with those the reader knows:
        // a triple is read only when no term of it has kinds that conflict
        let mut kinds = UntypedKinds::new(&ontology.typing);
        for c in &candidates {
            c.imply(&mut kinds);
        }
        for (i, c) in candidates.iter().enumerate() {
            if i % 256 == 255 {
                stop()?;
            }
            if c.consistent(&kinds) {
                for p in c.object_properties().into_iter().flatten() {
                    let p = t.sym(p);
                    t.objects.insert(p);
                }
                t.add_untyped(c);
                t.unmapped -= 1;
                t.untyped += 1;
            }
        }
        stop()?;
        // the object properties the declarations and the lenient reader's typing name,
        // among the properties of the inclusions
        for (iri, k) in ontology
            .typing
            .declared
            .iter()
            .chain(&ontology.typing.inferred)
        {
            if k.has(sparkles_owl::EntityKind::ObjectProperty)
                && !ontology
                    .typing
                    .kinds(iri)
                    .has(sparkles_owl::EntityKind::DataProperty)
                && let Some(p) = t.lookup(iri)
            {
                t.objects.insert(p);
            }
        }
        t.close_datatypes();
        stop()?;
        Ok(t)
    }

    /// `∃p.d' ⊑ ∃p.d` for each datatype `d'` within a datatype `d` of a data existential
    /// on the left of an inclusion, where some basic concept implies `∃p.d'`
    /// ([`Tbox::narrower`]).
    fn close_datatypes(&mut self) {
        let mut left: Vec<u32> = self
            .concepts
            .values()
            .flatten()
            .filter_map(|b| match *b {
                Basic::DataExists(_, d) => Some(d),
                _ => None,
            })
            .collect();
        left.sort_unstable();
        left.dedup();
        let implied: Vec<(u32, u32)> = self
            .concepts
            .iter()
            .filter(|(_, subs)| !subs.is_empty())
            .filter_map(|(k, _)| match *k {
                Basic::DataExists(p, d) => Some((p, d)),
                _ => None,
            })
            .collect();
        for (p, narrow) in implied {
            let Some(sub) = self.names[narrow as usize].clone() else {
                continue;
            };
            for &d in &left {
                if d == narrow {
                    continue;
                }
                if let Some(sup) = self.names[d as usize].as_deref()
                    && datatype_within(&sub, sup)
                {
                    let v = self.narrower.entry((p, d)).or_default();
                    if !v.contains(&narrow) {
                        v.push(narrow);
                    }
                }
            }
        }
    }

    /// The inclusion of a terminology triple that maps to no OWL axiom because a term of
    /// it is not declared, read as OWL 2 QL reads the axiom it would be with a
    /// declaration. A range that is a datatype makes the property a data property, whose
    /// range changes no answer.
    fn add_untyped(&mut self, c: &Untyped<'_>) {
        let role = |t: &mut Tbox, iri: &str| Role {
            p: t.sym(iri),
            inv: false,
        };
        match *c {
            Untyped::SubProperty(s, o) => {
                let (a, b) = (role(self, s), role(self, o));
                self.add_role(a, b);
            }
            Untyped::EquivalentProperty(s, o) => {
                let (a, b) = (role(self, s), role(self, o));
                self.add_role(a, b);
                self.add_role(b, a);
            }
            Untyped::Inverse(s, o) => {
                let (a, b) = (role(self, s), role(self, o));
                self.add_role(a, b.inverse());
                self.add_role(b, a.inverse());
            }
            Untyped::Domain(s, o) => {
                let r = role(self, s);
                if o != OWL_THING {
                    let c = self.sym(o);
                    self.add_concept(Basic::Exists(r), Basic::Class(c));
                }
            }
            Untyped::DataRange(_) => {}
            Untyped::Range(s, o) => {
                let r = role(self, s);
                if o != OWL_THING {
                    let c = self.sym(o);
                    self.add_concept(Basic::Exists(r.inverse()), Basic::Class(c));
                }
            }
            Untyped::SubClass(s, o) => {
                let c = self.sym(s);
                if o != OWL_THING {
                    let d = self.sym(o);
                    self.add_concept(Basic::Class(c), Basic::Class(d));
                }
            }
            Untyped::EquivalentClass(s, o) => {
                let (c, d) = (self.sym(s), self.sym(o));
                self.add_concept(Basic::Class(c), Basic::Class(d));
                self.add_concept(Basic::Class(d), Basic::Class(c));
            }
            Untyped::Symmetric(s) => {
                let r = role(self, s);
                self.add_role(r, r.inverse());
            }
            Untyped::Reflexive(s) => {
                let r = role(self, s);
                self.reflexive.insert(r.p);
                self.extended = true;
            }
        }
    }

    /// The TBox of the terminology in `graphs` of `snap`: the triples of the structural
    /// predicates of OWL and RDFS and the `rdf:type` triples of their structural types.
    /// The triples read, about [`TRIPLE_BYTES`] each while the axioms are parsed, are
    /// charged to `budget`.
    pub(crate) fn read(
        snap: &Snapshot,
        graphs: &[Id],
        stop: &dyn Fn() -> Result<()>,
        budget: &Arc<crate::budget::Budget>,
    ) -> Result<Tbox> {
        // Declared before `triples` so payload drops before held credit returns.
        let mut held = crate::budget::Held::new(budget);
        let mut triples = Vec::new();
        let (mut visited, mut kept) = (0usize, 0usize);
        // each key as the scan visits it: the stop function and the budget are checked
        // as the scan goes, and only the triples of the input graphs are charged
        let mut each = |k: sparkles_core::index::Key| -> Result<()> {
            visited += 1;
            if visited.is_multiple_of(4096) {
                stop()?;
            }
            let q = Perm::Pos.to_quad(&k);
            if !graphs.contains(&q[3]) {
                return Ok(());
            }
            if kept.is_multiple_of(1024) {
                held.try_grow(1024 * TRIPLE_BYTES)
                    .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL axioms"))?;
            }
            kept += 1;
            let (Some(s), Some(Term::NamedNode(p)), Some(o)) =
                (snap.term(q[0]), snap.term(q[1]), snap.term(q[2]))
            else {
                return Ok(());
            };
            let s = match s {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => return Ok(()),
            };
            triples.push(oxrdf::Triple::new(s, p, o));
            Ok(())
        };
        let mut scan = |prefix: &[u64]| -> Result<()> {
            snap.scan(Perm::Pos, prefix, |c| {
                match c {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            each(b.key(i))?;
                        }
                    }
                    Chunk::Row(k) => each(k)?,
                }
                Ok(true)
            })
        };
        for p in sparkles_owl::vocab::STRUCTURAL_PREDICATES {
            if let Some(id) = snap.lookup_iri(p) {
                scan(&[id.0])?;
            }
        }
        if let Some(ty) = snap.lookup_iri(oxrdf::vocab::rdf::TYPE.as_str()) {
            for c in sparkles_owl::vocab::STRUCTURAL_TYPES {
                if let Some(id) = snap.lookup_iri(c) {
                    scan(&[ty.0, id.0])?;
                }
            }
        }
        stop()?;
        Tbox::from_triples_checked(triples, stop)
    }

    /// An estimate of the bytes the TBox holds.
    fn approx_bytes(&self) -> usize {
        let names: usize = self
            .names
            .iter()
            .map(|n| 2 * n.as_ref().map_or(0, |s| s.len()) + 64)
            .sum();
        let lists: usize = self
            .concepts
            .values()
            .map(|v| v.len() * 12 + 48)
            .sum::<usize>()
            + self.roles.values().map(|v| v.len() * 8 + 40).sum::<usize>();
        names
            + lists
            + self.reflexive.len() * 16
            + self.objects.len() * 16
            + self
                .narrower
                .values()
                .map(|v| v.len() * 4 + 48)
                .sum::<usize>()
            + self
                .outside
                .iter()
                .chain(&self.unused)
                .map(|m| m.len())
                .sum::<usize>()
    }

    /// The warnings a query under the TBox carries: the axioms it does not use.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.outside_count > 0 {
            out.push(format!(
                "{} axioms of the ontology are outside OWL 2 QL and are ignored by the \
                 rewriting{}",
                self.outside_count,
                match self.outside.first() {
                    Some(m) => format!(", such as: {m}"),
                    None => String::new(),
                }
            ));
        }
        if self.unmapped > 0 {
            out.push(format!(
                "{} triples of the terminology are not OWL axioms and are ignored by the \
                 rewriting, such as a triple of a restriction without its property",
                self.unmapped
            ));
        }
        if !self.unused.is_empty() {
            out.push(format!(
                "{} axioms of OWL 2 QL are not used by the rewriting, such as: {}",
                self.unused.len(),
                self.unused[0]
            ));
        }
        out
    }
}

/// A terminology triple that the OWL reader left unmapped and that states a DL-Lite
/// inclusion between named classes or properties, as [`Tbox::add_untyped`] reads it.
#[derive(Clone, Copy, Debug)]
enum Untyped<'a> {
    SubProperty(&'a str, &'a str),
    EquivalentProperty(&'a str, &'a str),
    Inverse(&'a str, &'a str),
    Domain(&'a str, &'a str),
    /// a range that is a datatype, which makes the property a data property
    DataRange(&'a str),
    Range(&'a str, &'a str),
    SubClass(&'a str, &'a str),
    EquivalentClass(&'a str, &'a str),
    Symmetric(&'a str),
    Reflexive(&'a str),
}

/// The kinds of a term that [`UntypedKinds`] tracks, as bits.
const K_OBJECT: u8 = 1;
const K_DATA: u8 = 2;
const K_ANNOTATION: u8 = 4;
const K_DATATYPE: u8 = 8;

/// The kinds of the terms of the unmapped triples: those the reader's declarations and
/// lenient typing give, and those the triples themselves imply, such as an object
/// property for each side of `owl:inverseOf`.
struct UntypedKinds<'a> {
    typing: &'a sparkles_owl::read::Typing,
    implied: FxHashMap<&'a str, u8>,
}

impl<'a> UntypedKinds<'a> {
    fn new(typing: &'a sparkles_owl::read::Typing) -> Self {
        UntypedKinds {
            typing,
            implied: FxHashMap::default(),
        }
    }

    fn get(&self, iri: &str) -> u8 {
        use sparkles_owl::EntityKind as E;
        let k = self.typing.kinds(iri);
        let mut out = self.implied.get(iri).copied().unwrap_or(0);
        for (kind, bit) in [
            (E::ObjectProperty, K_OBJECT),
            (E::DataProperty, K_DATA),
            (E::AnnotationProperty, K_ANNOTATION),
            (E::Datatype, K_DATATYPE),
        ] {
            if k.has(kind) {
                out |= bit;
            }
        }
        out
    }

    fn imply(&mut self, iri: &'a str, bit: u8) {
        *self.implied.entry(iri).or_default() |= bit;
    }

    /// Whether terms of the kinds `k` can be one property of the inclusions: no
    /// annotation property or datatype, and not both an object and a data property.
    fn property(k: u8) -> bool {
        k & (K_ANNOTATION | K_DATATYPE) == 0 && k & (K_OBJECT | K_DATA) != (K_OBJECT | K_DATA)
    }
}

impl<'a> Untyped<'a> {
    fn of(x: &'a oxrdf::Triple, datatypes: &FxHashSet<&str>) -> Option<Untyped<'a>> {
        use Untyped as U;
        let oxrdf::NamedOrBlankNode::NamedNode(s) = &x.subject else {
            return None;
        };
        let Term::NamedNode(o) = &x.object else {
            return None;
        };
        let (s, o) = (s.as_str(), o.as_str());
        let named = |iri: &str| !reserved(iri);
        let class = |iri: &str| named(iri) || iri == OWL_THING;
        let datatype = |iri: &str| datatypes.contains(iri) || is_datatype(iri);
        Some(match x.predicate.as_str() {
            RDFS_SUB_PROPERTY_OF if named(s) && named(o) => U::SubProperty(s, o),
            OWL_EQUIVALENT_PROPERTY if named(s) && named(o) => U::EquivalentProperty(s, o),
            OWL_INVERSE_OF if named(s) && named(o) => U::Inverse(s, o),
            RDFS_DOMAIN if named(s) && class(o) => U::Domain(s, o),
            RDFS_RANGE if named(s) && datatype(o) => U::DataRange(s),
            RDFS_RANGE if named(s) && class(o) => U::Range(s, o),
            RDFS_SUB_CLASS_OF if named(s) && class(o) => U::SubClass(s, o),
            OWL_EQUIVALENT_CLASS if named(s) && named(o) => U::EquivalentClass(s, o),
            RDF_TYPE if named(s) && o == OWL_SYMMETRIC_PROPERTY => U::Symmetric(s),
            RDF_TYPE if named(s) && o == OWL_REFLEXIVE_PROPERTY => U::Reflexive(s),
            _ => return None,
        })
    }

    /// The properties the triple makes object properties.
    fn object_properties(&self) -> [Option<&'a str>; 2] {
        match *self {
            Untyped::Inverse(s, o) => [Some(s), Some(o)],
            Untyped::Range(s, _) | Untyped::Symmetric(s) | Untyped::Reflexive(s) => [Some(s), None],
            _ => [None, None],
        }
    }

    /// Record the kinds the triple gives its terms.
    fn imply(&self, kinds: &mut UntypedKinds<'a>) {
        for p in self.object_properties().into_iter().flatten() {
            kinds.imply(p, K_OBJECT);
        }
        if let Untyped::DataRange(s) = *self {
            kinds.imply(s, K_DATA);
        }
    }

    /// Whether the kinds of the triple's terms, declared, typed by the reader or implied
    /// by the unmapped triples, agree with the inclusion it states: a triple whose
    /// mapping a declaration of a conflicting kind blocked is not read.
    fn consistent(&self, kinds: &UntypedKinds<'_>) -> bool {
        use UntypedKinds as K;
        let not_datatype = |iri: &str| kinds.get(iri) & K_DATATYPE == 0;
        match *self {
            Untyped::SubProperty(s, o) | Untyped::EquivalentProperty(s, o) => {
                K::property(kinds.get(s) | kinds.get(o))
            }
            Untyped::Inverse(s, o) => K::property(kinds.get(s) | kinds.get(o) | K_OBJECT),
            Untyped::Domain(s, o) => K::property(kinds.get(s)) && not_datatype(o),
            Untyped::DataRange(s) => K::property(kinds.get(s) | K_DATA),
            Untyped::Range(s, o) => K::property(kinds.get(s) | K_OBJECT) && not_datatype(o),
            Untyped::SubClass(s, o) | Untyped::EquivalentClass(s, o) => {
                not_datatype(s) && not_datatype(o)
            }
            Untyped::Symmetric(s) | Untyped::Reflexive(s) => K::property(kinds.get(s) | K_OBJECT),
        }
    }
}

/// The `owl-rl`-style rules of a TBox's inclusions, which derive a pattern that the
/// rewriting leaves (decision 4 of F17's OWL 2 QL rewriting). Each inclusion `B ⊑ A` with a
/// class `A` and each `R ⊑ P` between properties is a rule, so the program reads the OWL 2
/// QL axioms and no axiom outside the profile. An inclusion whose right side is an
/// existential has no rule, since a rule cannot name the unnamed individual, and neither
/// has one with `owl:Thing` on the left or a reflexive property. A data existential on
/// the left reads its values with the `inValueSpace` builtin, which tests the value space
/// of the datatype as the rewritten query's filter does ([`in_value_space`]).
#[derive(Debug)]
pub(crate) struct FallbackRules {
    /// the rule text, which the digest of the program's tables names
    pub(crate) text: String,
    pub(crate) rules: Vec<crate::parser::Rule>,
}

impl FallbackRules {
    fn of(t: &Tbox) -> FallbackRules {
        let name = |s: u32| t.names.get(s as usize).and_then(|n| n.as_deref());
        let mut lines: Vec<String> = Vec::new();
        for (sup, subs) in &t.concepts {
            let Basic::Class(a) = *sup else { continue };
            let Some(a) = name(a) else { continue };
            for &sub in subs {
                let body = match sub {
                    Basic::Class(c) => name(c).map(|c| format!("(?x rdf:type <{c}>)")),
                    Basic::Exists(Role { p, inv: false }) => {
                        name(p).map(|p| format!("(?x <{p}> ?y)"))
                    }
                    Basic::Exists(Role { p, inv: true }) => {
                        name(p).map(|p| format!("(?y <{p}> ?x)"))
                    }
                    Basic::DataExists(p, d) => name(p)
                        .zip(name(d))
                        .map(|(p, d)| format!("(?x <{p}> ?y), inValueSpace(?y, <{d}>)")),
                    Basic::Top => None,
                };
                if let Some(body) = body {
                    lines.push(format!("{body} -> (?x rdf:type <{a}>)"));
                }
            }
        }
        for (&p, subs) in &t.roles {
            let Some(p) = name(p) else { continue };
            for r in subs {
                let Some(q) = name(r.p) else { continue };
                lines.push(if r.inv {
                    format!("(?x <{q}> ?y) -> (?y <{p}> ?x)")
                } else {
                    format!("(?x <{q}> ?y) -> (?x <{p}> ?y)")
                });
            }
        }
        lines.sort_unstable();
        lines.dedup();
        let mut text = String::new();
        for (i, l) in lines.iter().enumerate() {
            text.push_str(&format!("[ql{i}: {l}]\n"));
        }
        // the IRIs come from the parsed ontology and the rules use only parsed syntax
        let rules = crate::parser::parse_rules(&text).unwrap_or_default();
        FallbackRules { text, rules }
    }
}

impl Tbox {
    /// An estimate of the bytes of the fallback program's rules, as text and parsed,
    /// which a session admits before it makes or reads them.
    pub(crate) fn fallback_bytes(&self) -> usize {
        let inclusions = self.concepts.values().map(Vec::len).sum::<usize>()
            + self.roles.values().map(Vec::len).sum::<usize>();
        inclusions.saturating_mul(FALLBACK_RULE_BYTES)
    }

    /// The rules of the fallback program, made once per TBox.
    pub(crate) fn fallback_rules(&self) -> Arc<FallbackRules> {
        self.fallback
            .get_or_init(|| Arc::new(FallbackRules::of(self)))
            .clone()
    }
}

/// The bounds of an integer datatype's values, each when it has one.
type Bounds = Option<(Option<i128>, Option<i128>)>;

const XSD_INTEGERS: [&str; 13] = [
    "integer",
    "nonNegativeInteger",
    "positiveInteger",
    "nonPositiveInteger",
    "negativeInteger",
    "long",
    "int",
    "short",
    "byte",
    "unsignedLong",
    "unsignedInt",
    "unsignedShort",
    "unsignedByte",
];

/// The datatypes whose literals can hold a value of the datatype `dt`, with the bounds of
/// an integer datatype's values, for the filter of a data existential: a value of
/// `xsd:int` is one of `xsd:integer` and of `xsd:decimal`, and `"5"^^xsd:integer` one of
/// `xsd:nonNegativeInteger`. An integer datatype also holds the integral values of
/// `xsd:decimal` literals ([`integral`]), which no datatype tag names.
fn datatype_members(dt: &str) -> (Vec<String>, Bounds) {
    let xsd = |l: &str| format!("{XSD}{l}");
    let ints = || XSD_INTEGERS.iter().map(|&l| xsd(l)).collect::<Vec<_>>();
    let Some(local) = dt.strip_prefix(XSD).or_else(|| {
        dt.strip_prefix(OWL)
            .filter(|l| matches!(*l, "real" | "rational"))
    }) else {
        return match dt.strip_prefix(RDF) {
            Some("PlainLiteral") => {
                let mut v = datatype_members(&xsd("string")).0;
                v.push(format!("{RDF}langString"));
                (v, None)
            }
            _ => (vec![dt.to_string()], None),
        };
    };
    let range = |lo: Option<i128>, hi: Option<i128>| (ints(), Some((lo, hi)));
    match local {
        "real" | "rational" | "decimal" => {
            let mut v = vec![xsd("decimal")];
            if local != "decimal" {
                v.push(format!("{OWL}rational"));
                if local == "real" {
                    v.push(format!("{OWL}real"));
                }
            }
            v.extend(ints());
            (v, None)
        }
        "integer" => (ints(), None),
        "nonNegativeInteger" => range(Some(0), None),
        "positiveInteger" => range(Some(1), None),
        "nonPositiveInteger" => range(None, Some(0)),
        "negativeInteger" => range(None, Some(-1)),
        "long" => range(Some(i64::MIN as i128), Some(i64::MAX as i128)),
        "int" => range(Some(i32::MIN as i128), Some(i32::MAX as i128)),
        "short" => range(Some(i16::MIN as i128), Some(i16::MAX as i128)),
        "byte" => range(Some(i8::MIN as i128), Some(i8::MAX as i128)),
        "unsignedLong" => range(Some(0), Some(u64::MAX as i128)),
        "unsignedInt" => range(Some(0), Some(u32::MAX as i128)),
        "unsignedShort" => range(Some(0), Some(u16::MAX as i128)),
        "unsignedByte" => range(Some(0), Some(u8::MAX as i128)),
        "string" | "normalizedString" | "token" => {
            let chain = ["string", "normalizedString", "token"];
            let at = chain.iter().position(|c| *c == local).unwrap_or(0);
            let mut v: Vec<String> = chain[at..].iter().map(|&l| xsd(l)).collect();
            v.extend(["language", "Name", "NCName", "NMTOKEN"].map(xsd));
            (v, None)
        }
        "Name" => (vec![xsd("Name"), xsd("NCName")], None),
        "dateTime" => (vec![xsd("dateTime"), xsd("dateTimeStamp")], None),
        _ => (vec![dt.to_string()], None),
    }
}

/// Whether `dt` is `xsd:integer` or a datatype derived from it, whose value space holds
/// the integral values of `xsd:decimal`, such as `"5.0"^^xsd:decimal`.
fn integral(dt: &str) -> bool {
    dt.strip_prefix(XSD)
        .is_some_and(|l| XSD_INTEGERS.contains(&l))
}

/// The integer of the lexical form of an `xsd:integer` or, with `decimal`, of an
/// integral `xsd:decimal`, and `None` for another form. A value past `i128` saturates,
/// which keeps its comparison with the bounds of every integer datatype.
fn integer_value(lexical: &str, decimal: bool) -> Option<i128> {
    let (negative, digits) = match lexical.as_bytes().first() {
        Some(b'-') => (true, &lexical[1..]),
        Some(b'+') => (false, &lexical[1..]),
        _ => (false, lexical),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((w, f)) if decimal => (w, Some(f)),
        Some(_) => return None,
        None => (digits, None),
    };
    let all_digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(whole)
        || (whole.is_empty() && fraction.is_none_or(str::is_empty))
        || fraction.is_some_and(|f| !all_digits(f) || f.bytes().any(|b| b != b'0'))
    {
        return None;
    }
    let mut n: i128 = 0;
    for b in whole.bytes() {
        n = n.saturating_mul(10).saturating_add(i128::from(b - b'0'));
    }
    Some(if negative { -n } else { n })
}

/// Whether the literal `l` holds a value of the datatype `dt` as the OWL 2 QL rewriting
/// reads a data existential: its datatype is one of the datatypes whose literals can hold
/// such a value, or it is an integral `xsd:decimal` for an integer datatype, and an
/// integer datatype's value is within its bounds. The rewritten query's filter
/// ([`datatype_filter`]) and the fallback program's `inValueSpace` builtin both test this.
pub(crate) fn in_value_space(l: &oxrdf::Literal, dt: &str) -> bool {
    if dt == RDFS_LITERAL {
        return true;
    }
    let (members, bounds) = datatype_members(dt);
    let ldt = l.datatype().as_str();
    let decimal = ldt == oxrdf::vocab::xsd::DECIMAL.as_str();
    let member = members.iter().any(|m| m == ldt)
        || (decimal && integral(dt) && integer_value(l.value(), true).is_some());
    if !member {
        return false;
    }
    match bounds {
        None => true,
        Some((lo, hi)) => integer_value(l.value(), decimal)
            .is_some_and(|n| lo.is_none_or(|lo| n >= lo) && hi.is_none_or(|hi| n <= hi)),
    }
}

/// Whether the value space of the datatype `sub` is within that of `sup`, as
/// [`in_value_space`] reads them: `xsd:nonNegativeInteger` is within `xsd:integer` and
/// `xsd:decimal`, and `xsd:string` within `rdf:PlainLiteral`.
fn datatype_within(sub: &str, sup: &str) -> bool {
    if sub == sup || sup == RDFS_LITERAL {
        return true;
    }
    let (sub_members, sub_bounds) = datatype_members(sub);
    let (sup_members, sup_bounds) = datatype_members(sup);
    if !sub_members.iter().all(|m| sup_members.contains(m)) {
        return false;
    }
    // the integral decimal values of an integer datatype
    let decimal = oxrdf::vocab::xsd::DECIMAL.as_str();
    if integral(sub) && !integral(sup) && !sup_members.iter().any(|m| m == decimal) {
        return false;
    }
    match sup_bounds {
        None => true,
        Some((lo, hi)) => {
            let (slo, shi) = sub_bounds.unwrap_or((None, None));
            lo.is_none_or(|lo| slo.is_some_and(|s| s >= lo))
                && hi.is_none_or(|hi| shi.is_some_and(|s| s <= hi))
        }
    }
}

/// `DATATYPE(?v) IN (…)`, or for an integer datatype an `xsd:decimal` whose value is
/// integral, with the bounds of an integer datatype, for a data existential with the
/// datatype `dt`. It holds of a literal exactly where [`in_value_space`] does.
fn datatype_filter(v: &Variable, dt: &str) -> Expression {
    let (members, range) = datatype_members(dt);
    let var = || Box::new(Expression::Variable(v.clone()));
    let datatype = || Box::new(Expression::FunctionCall(Function::Datatype, vec![*var()]));
    let mut e = Expression::In(
        datatype(),
        members
            .into_iter()
            .map(|m| Expression::NamedNode(NamedNode::new_unchecked(m)))
            .collect(),
    );
    if integral(dt) {
        e = Expression::Or(
            Box::new(e),
            Box::new(Expression::And(
                Box::new(Expression::SameTerm(
                    datatype(),
                    Box::new(Expression::NamedNode(oxrdf::vocab::xsd::DECIMAL.into())),
                )),
                Box::new(Expression::Equal(
                    var(),
                    Box::new(Expression::FunctionCall(Function::Floor, vec![*var()])),
                )),
            )),
        );
    }
    let int = |n: i128| {
        Box::new(Expression::Literal(oxrdf::Literal::new_typed_literal(
            n.to_string(),
            oxrdf::vocab::xsd::INTEGER,
        )))
    };
    if let Some((lo, hi)) = range {
        if let Some(lo) = lo {
            e = Expression::And(
                Box::new(e),
                Box::new(Expression::GreaterOrEqual(var(), int(lo))),
            );
        }
        if let Some(hi) = hi {
            e = Expression::And(
                Box::new(e),
                Box::new(Expression::LessOrEqual(var(), int(hi))),
            );
        }
    }
    e
}

/// `STRSTARTS(STR(?v), ns)` for the RDF, RDFS and OWL namespaces, or'ed.
fn reserved_test(v: &Variable) -> Expression {
    [OWL, RDF, RDFS]
        .into_iter()
        .map(|ns| {
            Expression::FunctionCall(
                Function::StrStarts,
                vec![
                    Expression::FunctionCall(Function::Str, vec![Expression::Variable(v.clone())]),
                    Expression::Literal(oxrdf::Literal::new_simple_literal(ns)),
                ],
            )
        })
        .reduce(|a, b| Expression::Or(Box::new(a), Box::new(b)))
        .expect("three namespaces")
}

/// A pattern over the stored facts of the query's default graph and of the named input
/// graphs `graphs`, as demand derivation reads the input graphs: each triple pattern is
/// matched in each of them. A named input graph is read with its graph name of
/// [`INPUT_GRAPH_PREFIX`](sparkles_core::sparql::reasoning::INPUT_GRAPH_PREFIX), which
/// the planner reads whatever the query's `FROM NAMED` holds, and only when the rewriting
/// lists the graph in `Rewritten::inputs` and the caller may read it.
fn read_in(patterns: Vec<TriplePattern>, graphs: &[NamedNode]) -> GraphPattern {
    if graphs.is_empty() || patterns.is_empty() {
        return GraphPattern::Bgp { patterns };
    }
    patterns
        .into_iter()
        .map(|tp| {
            let one = || GraphPattern::Bgp {
                patterns: vec![tp.clone()],
            };
            graphs
                .iter()
                .map(|g| GraphPattern::Graph {
                    name: NamedNodePattern::NamedNode(
                        sparkles_core::sparql::reasoning::input_graph_name(g.as_str()),
                    ),
                    inner: Box::new(one()),
                })
                .fold(one(), |l, r| GraphPattern::Union {
                    left: Box::new(l),
                    right: Box::new(r),
                })
        })
        .reduce(|l, r| GraphPattern::Join {
            left: Box::new(l),
            right: Box::new(r),
        })
        .expect("a pattern")
}

/// The individuals of the stored facts, each once, as `x`: the subjects and the objects
/// other than literals of the triples whose property is outside the RDF, RDFS and OWL
/// vocabularies, and the members of the classes outside them, of `owl:Thing` and of
/// `owl:NamedIndividual`. `fresh` names the pattern's other variables.
fn individuals(
    x: &Variable,
    graphs: &[NamedNode],
    mut fresh: impl FnMut() -> Variable,
) -> GraphPattern {
    let (p, o, s, c) = (fresh(), fresh(), fresh(), fresh());
    let not = |e: Expression| Expression::Not(Box::new(e));
    let var = |v: &Variable| TermPattern::Variable(v.clone());
    let subjects = GraphPattern::Filter {
        expr: not(reserved_test(&p)),
        inner: Box::new(read_in(
            vec![TriplePattern {
                subject: var(x),
                predicate: NamedNodePattern::Variable(p.clone()),
                object: var(&o),
            }],
            graphs,
        )),
    };
    let objects = GraphPattern::Filter {
        expr: Expression::And(
            Box::new(not(reserved_test(&p))),
            Box::new(not(Expression::FunctionCall(
                Function::IsLiteral,
                vec![Expression::Variable(x.clone())],
            ))),
        ),
        inner: Box::new(read_in(
            vec![TriplePattern {
                subject: var(&s),
                predicate: NamedNodePattern::Variable(p.clone()),
                object: var(x),
            }],
            graphs,
        )),
    };
    let members = GraphPattern::Filter {
        expr: Expression::Or(
            Box::new(not(reserved_test(&c))),
            Box::new(Expression::In(
                Box::new(Expression::Variable(c.clone())),
                [OWL_THING, OWL_NAMED_INDIVIDUAL]
                    .map(|i| Expression::NamedNode(NamedNode::new_unchecked(i)))
                    .to_vec(),
            )),
        ),
        inner: Box::new(read_in(
            vec![TriplePattern {
                subject: var(x),
                predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::TYPE.into()),
                object: var(&c),
            }],
            graphs,
        )),
    };
    let union = [subjects, objects, members]
        .into_iter()
        .reduce(|l, r| GraphPattern::Union {
            left: Box::new(l),
            right: Box::new(r),
        })
        .expect("three parts");
    GraphPattern::Distinct {
        inner: Box::new(GraphPattern::Project {
            inner: Box::new(union),
            variables: vec![x.clone()],
        }),
    }
}

/// An estimate of the bytes of the algebra of [`individuals`] over `graphs` named graphs.
const INDIVIDUALS_BYTES: usize = 4096;

/// A TBox kept for queries on a view: its key without the commit, the commit and delta
/// of the snapshot it was last checked against, and the TBox.
#[derive(Clone)]
struct Kept {
    key: String,
    commit: u64,
    delta: sparkles_core::store::Delta,
    tbox: Arc<Tbox>,
}

/// The TBoxes of recent views. A TBox serves every commit of its view whose terminology
/// triples in the input graphs are those of the commit it was read at.
static TBOXES: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
const KEPT_TBOXES: usize = 8;

/// Drop the kept TBoxes.
pub fn clear() {
    let dropped = std::mem::take(&mut *TBOXES.lock());
    drop(dropped);
}

/// Keep `e` for its key and drop the oldest entries past [`KEPT_TBOXES`]. An entry of
/// the key anchored at an earlier commit gives way to `e`, and one anchored at the same
/// or a later commit, which a concurrent query kept, stays. The entries dropped are
/// freed after the lock.
fn keep(e: Kept) {
    let evicted: Vec<Kept> = {
        let mut kept = TBOXES.lock();
        match kept.iter_mut().find(|k| k.key == e.key) {
            Some(k) => {
                if e.commit > k.commit {
                    *k = e;
                }
                Vec::new()
            }
            None => {
                kept.push(e);
                let past = kept.len().saturating_sub(KEPT_TBOXES);
                kept.drain(..past).collect()
            }
        }
    };
    drop(evicted);
}

/// Held by a test that reads the kept TBoxes across several calls, which a test that
/// drops them waits for.
#[cfg(test)]
pub(crate) static KEPT_TEST_LOCK: Mutex<()> = Mutex::new(());

/// [`clear`] for a test, once no test reads the kept TBoxes.
#[cfg(test)]
pub(crate) fn clear_for_test() {
    let _held = KEPT_TEST_LOCK.lock();
    clear();
}

/// An active OWL 2 QL TBox whose estimated memory stays charged to the calling budget
/// until this guard drops. Declared with `tbox` before `_held` so payload drops first.
pub struct ChargedTbox {
    pub(crate) tbox: Arc<Tbox>,
    /// the named input graphs the caller reads, whose stored facts the rewritten
    /// patterns read beside the query's default graph, as demand derivation reads its
    /// premises from them
    pub(crate) graphs: Vec<NamedNode>,
    _held: crate::budget::Held,
}

impl std::ops::Deref for ChargedTbox {
    type Target = Tbox;

    fn deref(&self) -> &Tbox {
        &self.tbox
    }
}

/// Whether a quad that differs between `snap` and the snapshot a kept TBox was checked
/// against is a terminology triple of the input graphs `graphs`: a triple of a
/// structural predicate or an `rdf:type` triple of a structural type. `None` when the
/// walk passes [`crate::reuse::MAX_CHANGES`] or the query stops, which reads the TBox
/// again.
fn terminology_changed(
    kept: &Kept,
    snap: &Snapshot,
    graphs: &[Id],
    stop: &dyn Fn() -> Result<()>,
) -> Option<bool> {
    let preds: FxHashSet<Id> = sparkles_owl::vocab::STRUCTURAL_PREDICATES
        .iter()
        .filter_map(|p| snap.lookup_iri(p))
        .collect();
    let types: FxHashSet<Id> = sparkles_owl::vocab::STRUCTURAL_TYPES
        .iter()
        .filter_map(|c| snap.lookup_iri(c))
        .collect();
    let ty = snap.lookup_iri(oxrdf::vocab::rdf::TYPE.as_str());
    let (mut n, mut changed, mut gave_up) = (0usize, false, false);
    let whole = snap.delta.changes_since(&kept.delta, |q| {
        n += 1;
        if n > crate::reuse::MAX_CHANGES || (n.is_multiple_of(4096) && stop().is_err()) {
            gave_up = true;
            return false;
        }
        if graphs.contains(&q[3])
            && (preds.contains(&q[1]) || (Some(q[1]) == ty && types.contains(&q[2])))
        {
            changed = true;
            return false;
        }
        true
    });
    if gave_up || (!whole && !changed) {
        return None;
    }
    Some(changed)
}

/// The TBox of the input graphs of `inputs` that the caller of `req` reads, admitted
/// against `budget` on both cache hits and misses. A TBox kept for the same generation,
/// view and input graphs answers every commit whose terminology triples in those graphs
/// are the ones it was read from. A commit that changes one reads the axioms again and
/// runs the profile check of F17 §7 on them, which records the commit in
/// [`Tbox::checked_at`] and logs the axioms outside OWL 2 QL.
pub(crate) fn tbox_charged(
    req: &SessionRequest,
    inputs: &Inputs,
    budget: &Arc<crate::budget::Budget>,
) -> Result<ChargedTbox> {
    let snap = &req.snap;
    let readable = |g: &inputs::GraphRef| match &req.readable {
        Some(access) if !access.reads_all() => match g {
            inputs::GraphRef::Default => access.read.default_graph(),
            inputs::GraphRef::Named(iri) => access.read.allows_named_iri(iri),
        },
        _ => true,
    };
    let resolved = match &req.readable {
        Some(access) if !access.reads_all() => {
            inputs::resolve_readable_iri(snap, inputs, &readable)
        }
        _ => inputs::resolve(snap, inputs),
    };
    let ids = match &req.readable {
        Some(access) if !access.reads_all() => resolved.readable_ids(snap, &readable),
        _ => resolved.ids(snap),
    };
    let named: Vec<NamedNode> = resolved
        .graph_set()
        .into_iter()
        .filter(|g| readable(g) && g.id(snap).is_some())
        .filter_map(|g| match g {
            inputs::GraphRef::Named(iri) => Some(NamedNode::new_unchecked(iri)),
            inputs::GraphRef::Default => None,
        })
        .collect();
    let key = (snap.cacheable && !req.no_cache).then(|| {
        format!(
            "{}|{}|{:?}",
            snap.generation.uid,
            snap.mask_key().unwrap_or(""),
            ids
        )
    });
    let mut replaced = false;
    if let Some(k) = &key {
        // a copy of the entry is checked outside the lock, and the entry stays kept
        // meanwhile, so concurrent queries neither miss it nor keep it twice
        let found = TBOXES.lock().iter().find(|e| e.key == *k).cloned();
        if let Some(mut e) = found {
            let same = e.commit == snap.commit
                || (snap.dvocab_len >= e.tbox.dvocab_len
                    && terminology_changed(&e, snap, &ids, &*req.stop) == Some(false));
            if same {
                // the anchor moves to the latest commit, whose delta later walks start at
                let t = e.tbox.clone();
                if snap.commit > e.commit {
                    e.commit = snap.commit;
                    e.delta = snap.delta.clone();
                    keep(e);
                } else {
                    drop(e);
                }
                let _held = crate::budget::Held::try_new(budget, t.approx_bytes())
                    .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL axioms"))?;
                return Ok(ChargedTbox {
                    tbox: t,
                    graphs: named,
                    _held,
                });
            }
            replaced = true;
        }
    }
    // the TBox and the triples it is read from live while the query plans, so the
    // query's memory budget bounds them
    let mut t = Tbox::read(snap, &ids, &*req.stop, budget)?;
    t.checked_at = snap.commit;
    t.dvocab_len = snap.dvocab_len;
    let t = Arc::new(t);
    if replaced {
        if t.outside_count > 0 {
            tracing::warn!(
                target: "sparkles_reasoner::owl_ql",
                commit = snap.commit,
                outside = t.outside_count,
                "the ontology changed: {} axioms are outside OWL 2 QL and the rewriting \
                 ignores them{}",
                t.outside_count,
                t.outside.first().map(|m| format!(", such as: {m}")).unwrap_or_default()
            );
        } else {
            tracing::info!(
                target: "sparkles_reasoner::owl_ql",
                commit = snap.commit,
                axioms = t.axioms,
                "the ontology changed: its {} axioms are in OWL 2 QL",
                t.axioms
            );
        }
    }
    let _held = crate::budget::Held::try_new(budget, t.approx_bytes())
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL axioms"))?;
    if let Some(k) = key {
        keep(Kept {
            key: k,
            commit: snap.commit,
            delta: snap.delta.clone(),
            tbox: t.clone(),
        });
    }
    Ok(ChargedTbox {
        tbox: t,
        graphs: named,
        _held,
    })
}

// ------------------------------------------------------------------ the queries ------

/// A term of an atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum T {
    Var(u32),
    Const(u32),
    /// a non-distinguished variable that occurs once
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Atom {
    C(u32, T),
    R(u32, T, T),
    /// `t` is an individual: `owl:Thing(t)`, which an inclusion with `owl:Thing` on its
    /// left or a reflexive property makes, and which the individuals of the stored facts
    /// answer
    Top(T),
    /// `∃v. P(t, v) ∧ v ∈ D` for a data property `P` and a datatype `D`, which a data
    /// existential on the left of an inclusion makes, and which a datatype filter on the
    /// value answers
    Rd(u32, T, u32),
}

impl Atom {
    fn terms(&self) -> impl Iterator<Item = T> {
        let (a, b) = match *self {
            Atom::C(_, t) | Atom::Top(t) | Atom::Rd(_, t, _) => (t, None),
            Atom::R(_, s, o) => (s, Some(o)),
        };
        std::iter::once(a).chain(b)
    }

    fn map(&self, f: impl Fn(T) -> T) -> Atom {
        match *self {
            Atom::C(a, t) => Atom::C(a, f(t)),
            Atom::R(p, s, o) => Atom::R(p, f(s), f(o)),
            Atom::Top(t) => Atom::Top(f(t)),
            Atom::Rd(p, t, d) => Atom::Rd(p, f(t), d),
        }
    }

    /// Whether `t` is an individual wherever the atom holds: the term of a class atom, the
    /// subject of a property atom, which a literal cannot be, and the object of a property
    /// atom whose property `objects` says is an object property. The object of a data
    /// property, or of a property the TBox does not type, may be a literal.
    fn names_individual(&self, t: T, objects: &FxHashSet<u32>) -> bool {
        match *self {
            Atom::C(_, x) | Atom::Rd(_, x, _) => x == t,
            Atom::R(p, s, o) => s == t || (o == t && objects.contains(&p)),
            Atom::Top(_) => false,
        }
    }
}

/// A conjunctive query of the rewriting: its atoms, and the distinguished variables that
/// unification bound, each to a constant or to another distinguished variable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Cq {
    atoms: Vec<Atom>,
    binds: Vec<(u32, T)>,
}

impl Cq {
    /// The variables of the pattern that the query gives a value: those its atoms hold,
    /// and those bound to a constant or to a variable its atoms hold.
    fn bound_vars(&self) -> FxHashSet<u32> {
        let mut out: FxHashSet<u32> = FxHashSet::default();
        for a in &self.atoms {
            for t in a.terms() {
                if let T::Var(v) = t {
                    out.insert(v);
                }
            }
        }
        let held = out.clone();
        for &(v, t) in &self.binds {
            match t {
                T::Const(_) => {
                    out.insert(v);
                }
                T::Var(w) if held.contains(&w) => {
                    out.insert(v);
                }
                _ => {}
            }
        }
        out
    }
}

/// A substitution of variables and the bindings of a query under it.
type Unifier = (FxHashMap<u32, T>, Vec<(u32, T)>);

/// The term a substitution gives `t`.
fn find(sub: &FxHashMap<u32, T>, mut t: T) -> T {
    while let T::Var(v) = t {
        match sub.get(&v) {
            Some(&n) => t = n,
            None => break,
        }
    }
    t
}

/// The variables and constants of one basic graph pattern.
struct Bgp<'a> {
    tbox: &'a Tbox,
    /// each variable as the query wrote it, and whether it is distinguished
    vars: Vec<(TermPattern, bool)>,
    consts: Vec<Term>,
    /// the values of the variables of the query's initial bindings
    values: FxHashMap<u32, Term>,
}

impl Bgp<'_> {
    /// Atoms and bindings sorted and each once. A variable keeps its name, so a branch
    /// gives the query's variables the values its stored facts bind them to.
    /// An individual atom that adds nothing is left out: one of `_`, of an IRI, or of a
    /// term that another atom names as an individual. The individual atom of a variable
    /// that occurs nowhere else is kept, since each named individual is a solution of its
    /// own, and [`Bgp::unnamed_witness`] makes the branch of an unnamed one.
    fn normalize(&self, mut q: Cq) -> Cq {
        if q.atoms.iter().any(|a| matches!(a, Atom::Top(_))) {
            let all = q.atoms.clone();
            q.atoms.retain(|a| match *a {
                Atom::Top(T::Free) => false,
                Atom::Top(T::Const(c)) => !matches!(self.consts[c as usize], Term::NamedNode(_)),
                Atom::Top(t @ T::Var(_)) => !all
                    .iter()
                    .any(|b| b.names_individual(t, &self.tbox.objects)),
                _ => true,
            });
        }
        q.atoms.sort_unstable();
        q.atoms.dedup();
        q.binds.sort_unstable();
        q.binds.dedup();
        q
    }

    /// `q` without the individual atoms of its variables that are not distinguished and
    /// occur nowhere else, if it has any: the branch of an unnamed individual, which the
    /// domain always holds. It gives a row only where no named individual does, since its
    /// group takes the anti-join against the wider group of `q`.
    fn unnamed_witness(&self, q: &Cq) -> Option<Cq> {
        let lone = |t: T| match t {
            T::Var(v) => {
                q.atoms.iter().filter(|b| b.terms().any(|x| x == t)).count() == 1
                    && !q.binds.iter().any(|&(w, x)| w == v || x == t)
                    && !self.vars[v as usize].1
            }
            _ => false,
        };
        let atoms: Vec<Atom> = q
            .atoms
            .iter()
            .copied()
            .filter(|a| !matches!(*a, Atom::Top(t) if lone(t)))
            .collect();
        (atoms.len() < q.atoms.len()).then(|| Cq {
            atoms,
            binds: q.binds.clone(),
        })
    }

    /// The terms of `q` that an existential inclusion can stand for (`_` of PerfectRef):
    /// an unnamed term, or a non-distinguished variable that one atom of `q` holds once.
    fn unbound_terms(&self, q: &Cq) -> FxHashSet<T> {
        let mut count: FxHashMap<u32, u32> = FxHashMap::default();
        for a in &q.atoms {
            for t in a.terms() {
                if let T::Var(v) = t {
                    *count.entry(v).or_default() += 1;
                }
            }
        }
        let mut out: FxHashSet<T> = count
            .into_iter()
            .filter(|&(v, n)| n == 1 && !self.vars[v as usize].1)
            .map(|(v, _)| T::Var(v))
            .collect();
        out.insert(T::Free);
        out
    }

    /// The atoms that imply `a` under one inclusion (`gr` of PerfectRef), where `unbound`
    /// holds the terms of the query that an existential can stand for.
    fn implied(&self, a: Atom, unbound: &FxHashSet<T>, out: &mut Vec<Atom>) {
        let t = self.tbox;
        let from_basic = |b: Basic, x: T, out: &mut Vec<Atom>| match b {
            Basic::Class(c) => out.push(Atom::C(c, x)),
            Basic::Exists(Role { p, inv: false }) => out.push(Atom::R(p, x, T::Free)),
            Basic::Exists(Role { p, inv: true }) => out.push(Atom::R(p, T::Free, x)),
            Basic::DataExists(p, d) => out.push(Atom::Rd(p, x, d)),
            Basic::Top => out.push(Atom::Top(x)),
        };
        match a {
            Atom::C(c, x) => {
                for &b in t.concepts.get(&Basic::Class(c)).into_iter().flatten() {
                    from_basic(b, x, out);
                }
            }
            // a value of a subproperty in the datatype, or an inclusion into the
            // restricted existential
            Atom::Rd(p, x, d) => {
                for &r in t.roles.get(&p).into_iter().flatten() {
                    if !r.inv {
                        out.push(Atom::Rd(r.p, x, d));
                    }
                }
                for &b in t
                    .concepts
                    .get(&Basic::DataExists(p, d))
                    .into_iter()
                    .flatten()
                {
                    from_basic(b, x, out);
                }
                // what implies a value in a datatype within `d` implies one in `d`
                for &narrow in t.narrower.get(&(p, d)).into_iter().flatten() {
                    for &b in t
                        .concepts
                        .get(&Basic::DataExists(p, narrow))
                        .into_iter()
                        .flatten()
                    {
                        from_basic(b, x, out);
                    }
                }
            }
            // no inclusion has owl:Thing on its right
            Atom::Top(_) => {}
            Atom::R(p, s, o) => {
                for &r in t.roles.get(&p).into_iter().flatten() {
                    out.push(if r.inv {
                        Atom::R(r.p, o, s)
                    } else {
                        Atom::R(r.p, s, o)
                    });
                }
                if unbound.contains(&o) {
                    let e = Basic::Exists(Role { p, inv: false });
                    for &b in t.concepts.get(&e).into_iter().flatten() {
                        from_basic(b, s, out);
                    }
                }
                if unbound.contains(&s) {
                    let e = Basic::Exists(Role { p, inv: true });
                    for &b in t.concepts.get(&e).into_iter().flatten() {
                        from_basic(b, o, out);
                    }
                }
            }
        }
    }

    /// The most general unifier of the pairs of terms, as a substitution and the bindings
    /// of `q` with the distinguished variables it binds, if the pairs unify.
    fn unify(&self, q: &Cq, pairs: &[(T, T)]) -> Option<Unifier> {
        let mut sub: FxHashMap<u32, T> = FxHashMap::default();
        let mut binds = q.binds.clone();
        for &(x, y) in pairs {
            let (x, y) = (find(&sub, x), find(&sub, y));
            match (x, y) {
                _ if x == y => {}
                (T::Free, _) | (_, T::Free) => {}
                (T::Const(_), T::Const(_)) => return None,
                (T::Var(v), c @ T::Const(k)) | (c @ T::Const(k), T::Var(v)) => {
                    // a variable of the initial bindings unifies only with its own value,
                    // which the planner substitutes, so it needs no binding
                    if let Some(value) = self.values.get(&v) {
                        if *value != self.consts[k as usize] {
                            return None;
                        }
                        sub.insert(v, c);
                        continue;
                    }
                    // every variable of the query keeps its value in the branch
                    sub.insert(v, c);
                    binds.push((v, c));
                }
                (T::Var(v), T::Var(w)) => {
                    let (bv, bw) = (self.values.get(&v), self.values.get(&w));
                    if let (Some(a), Some(b)) = (bv, bw) {
                        if a != b {
                            return None;
                        }
                        // both take the same value from the planner
                        sub.insert(v, T::Var(w));
                        continue;
                    }
                    // bind a variable without an initial value to one with it, and a
                    // non-distinguished variable rather than a distinguished one
                    let (from, to) = if bw.is_some() {
                        (v, w)
                    } else if bv.is_some() || !self.vars[w as usize].1 {
                        (w, v)
                    } else {
                        (v, w)
                    };
                    sub.insert(from, T::Var(to));
                    binds.push((from, T::Var(to)));
                }
            }
        }
        Some((sub, binds))
    }

    /// `q` with atom `i` replaced by `unified` and atom `j`, if any, left out, under the
    /// substitution `sub` and with the bindings `binds`.
    fn substituted(
        &self,
        q: &Cq,
        i: usize,
        j: Option<usize>,
        unified: Atom,
        sub: &FxHashMap<u32, T>,
        binds: Vec<(u32, T)>,
    ) -> Cq {
        let mut atoms: Vec<Atom> = Vec::with_capacity(q.atoms.len());
        for (k, at) in q.atoms.iter().enumerate() {
            if k == i {
                atoms.push(unified);
            } else if Some(k) != j {
                atoms.push(at.map(|t| find(sub, t)));
            }
        }
        let binds = binds.into_iter().map(|(v, t)| (v, find(sub, t))).collect();
        self.normalize(Cq { atoms, binds })
    }

    /// The query with atoms `i` and `j` unified by their most general unifier, if they
    /// unify (`reduce` of PerfectRef). Individual and datatype atoms are not unified:
    /// no inclusion reads a term of theirs as one an existential can stand for.
    fn reduce(&self, q: &Cq, i: usize, j: usize) -> Option<Cq> {
        let (a, b) = (q.atoms[i], q.atoms[j]);
        let pairs: Vec<(T, T)> = match (a, b) {
            (Atom::C(x, s), Atom::C(y, t)) if x == y => vec![(s, t)],
            (Atom::R(x, s1, o1), Atom::R(y, s2, o2)) if x == y => vec![(s1, s2), (o1, o2)],
            _ => return None,
        };
        let (sub, binds) = self.unify(q, &pairs)?;
        // the unified atom: a `_` gives way to the other side's term
        let merge = |x: T, y: T| {
            let (x, y) = (find(&sub, x), find(&sub, y));
            if x == T::Free { y } else { x }
        };
        let unified = match (a, b) {
            (Atom::C(c, s), Atom::C(_, t)) => Atom::C(c, merge(s, t)),
            (Atom::R(p, s1, o1), Atom::R(_, s2, o2)) => Atom::R(p, merge(s1, s2), merge(o1, o2)),
            _ => unreachable!("atoms of different kinds do not unify"),
        };
        Some(self.substituted(q, i, Some(j), unified, &sub, binds))
    }

    /// The query with atom `i`, `P(s, o)` of a reflexive property `P`, replaced by
    /// `owl:Thing(s)` with `s` and `o` unified, if they unify: every individual is
    /// related to itself.
    fn reflexive(&self, q: &Cq, i: usize) -> Option<Cq> {
        let Atom::R(_, s, o) = q.atoms[i] else {
            return None;
        };
        let (sub, binds) = self.unify(q, &[(s, o)])?;
        let (x, y) = (find(&sub, s), find(&sub, o));
        let t = if x == T::Free { y } else { x };
        Some(self.substituted(q, i, None, Atom::Top(t), &sub, binds))
    }

    /// PerfectRef from `q0`, or `None` when the rewriting passes `max` queries. The
    /// queries it keeps are charged to `budget` while it runs; on success the surviving
    /// queries' credit is returned in `Held` so they stay charged while rendered, and on
    /// bound overflow or error all credit is released on unwind/return.
    fn perfect_ref(
        &self,
        q0: Cq,
        max: usize,
        stop: &dyn Fn() -> Result<()>,
        budget: &Arc<crate::budget::Budget>,
    ) -> Result<Option<(Vec<Cq>, crate::budget::Held)>> {
        let mut held = crate::budget::Held::new(budget);
        let Some(out) = self.perfect_ref_charged(q0, max, stop, &mut held)? else {
            return Ok(None);
        };
        let kept_bytes = out
            .iter()
            .fold(0usize, |acc, q| acc.saturating_add(cq_bytes(q)));
        held.shrink(held.bytes().saturating_sub(kept_bytes));
        Ok(Some((out, held)))
    }

    fn perfect_ref_charged(
        &self,
        q0: Cq,
        max: usize,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<Option<Vec<Cq>>> {
        let q0 = self.normalize(q0);
        let mut seen: FxHashSet<Cq> = FxHashSet::default();
        let mut order: Vec<Cq> = Vec::new();
        let n = 2 * cq_bytes(&q0);
        held.try_grow(n)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        seen.insert(q0.clone());
        order.push(q0);
        let mut next = 0;
        let mut implied = Vec::new();
        while next < order.len() {
            if next % 64 == 0 {
                stop()?;
            }
            let q = order[next].clone();
            next += 1;
            // each query is kept as it is made, so the bound and the stop function hold
            // while one query's replacements and reductions are made
            // a query kept twice, in `seen` and `order`, is charged to the query's memory
            let mut add = |f: Cq, order: &mut Vec<Cq>| -> Result<bool> {
                let witness = self.unnamed_witness(&f);
                for f in std::iter::once(f).chain(witness) {
                    if !seen.contains(&f) {
                        let n = 2 * cq_bytes(&f);
                        held.try_grow(n)
                            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                        seen.insert(f.clone());
                        order.push(f);
                        if order.len() > max {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            };
            // every replacement and pair tried counts, unified or not
            let mut tried = 0usize;
            let mut attempt = || -> Result<()> {
                tried += 1;
                if tried.is_multiple_of(256) {
                    stop()?;
                }
                Ok(())
            };
            let unbound = self.unbound_terms(&q);
            for i in 0..q.atoms.len() {
                implied.clear();
                self.implied(q.atoms[i], &unbound, &mut implied);
                for &a in &implied {
                    attempt()?;
                    let mut atoms = q.atoms.clone();
                    atoms[i] = a;
                    let f = self.normalize(Cq {
                        atoms,
                        binds: q.binds.clone(),
                    });
                    if !add(f, &mut order)? {
                        return Ok(None);
                    }
                }
            }
            for i in 0..q.atoms.len() {
                if let Atom::R(p, ..) = q.atoms[i]
                    && self.tbox.reflexive.contains(&p)
                {
                    attempt()?;
                    if let Some(r) = self.reflexive(&q, i)
                        && !add(r, &mut order)?
                    {
                        return Ok(None);
                    }
                }
            }
            for i in 0..q.atoms.len() {
                for j in i + 1..q.atoms.len() {
                    attempt()?;
                    if let Some(r) = self.reduce(&q, i, j)
                        && !add(r, &mut order)?
                    {
                        return Ok(None);
                    }
                }
            }
        }
        // a branch that names a property of the normalization matches no stored fact, nor
        // does one that takes a literal for an individual, and a branch whose atoms hold
        // another's, with the same bindings and the same variables, adds no answer
        order.retain(|q| {
            !q.atoms.iter().any(|a| match *a {
                Atom::C(..) | Atom::Rd(..) => false,
                Atom::R(p, ..) => self.tbox.is_aux(p),
                Atom::Top(T::Const(c)) => !matches!(self.consts[c as usize], Term::NamedNode(_)),
                Atom::Top(_) => false,
            })
        });
        let sets: Vec<FxHashSet<Atom>> = order
            .iter()
            .map(|q| q.atoms.iter().copied().collect())
            .collect();
        let vars: Vec<FxHashSet<u32>> = order.iter().map(|q| q.bound_vars()).collect();
        let keep: Vec<bool> = (0..order.len())
            .map(|i| {
                !(0..order.len()).any(|j| {
                    j != i
                        && order[j].binds == order[i].binds
                        && vars[j] == vars[i]
                        && sets[j].len() < sets[i].len()
                        && sets[j].is_subset(&sets[i])
                })
            })
            .collect();
        let mut out: Vec<Cq> = Vec::new();
        for (q, k) in order.into_iter().zip(keep) {
            if k {
                out.push(q);
            }
        }
        Ok(Some(out))
    }
}

/// An estimate of the bytes one query of the rewriting holds.
fn cq_bytes(q: &Cq) -> usize {
    q.atoms.len() * std::mem::size_of::<Atom>()
        + q.binds.len() * std::mem::size_of::<(u32, T)>()
        + std::mem::size_of::<Cq>()
        + 32
}

// ------------------------------------------------------ pre-expansion VALUES factoring

/// A factored atom whose named class or role represents the union of its homogeneous
/// named subclasses or subproperties (rendered as a `VALUES` binding when it has more
/// than one named alternative).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum FAtom {
    /// Named class `c` and all named classes `c'` with `T ⊨ c' ⊑ c`.
    C(u32, T),
    /// Named property `p` and all named forward subproperties `q` with `T ⊨ q ⊑ p`.
    R(u32, T, T),
    /// All named inverse subproperties `q` with `T ⊨ q⁻ ⊑ p`, stored as `(o, q, s)` where
    /// the tuple fields here are already oriented as `(subject_in_data, object_in_data)`.
    InvR(u32, T, T),
    /// An unfactored auxiliary property created by normalizing `B ⊑ ∃R.A`; used during
    /// rewriting for qualified existentials and dropped before rendering.
    AuxR(u32, T, T),
}

impl FAtom {
    fn terms(&self) -> impl Iterator<Item = T> {
        let (a, b) = match *self {
            FAtom::C(_, t) => (t, None),
            FAtom::R(_, s, o) | FAtom::InvR(_, s, o) | FAtom::AuxR(_, s, o) => (s, Some(o)),
        };
        std::iter::once(a).chain(b)
    }

    fn map(&self, f: impl Fn(T) -> T) -> FAtom {
        match *self {
            FAtom::C(a, t) => FAtom::C(a, f(t)),
            FAtom::R(p, s, o) => FAtom::R(p, f(s), f(o)),
            FAtom::InvR(p, s, o) => FAtom::InvR(p, f(s), f(o)),
            FAtom::AuxR(p, s, o) => FAtom::AuxR(p, f(s), f(o)),
        }
    }
}

/// A conjunctive query of the hierarchy-factored rewriting.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FCq {
    atoms: Vec<FAtom>,
    binds: Vec<(u32, T)>,
}

impl FCq {
    fn bound_vars(&self) -> FxHashSet<u32> {
        let mut out: FxHashSet<u32> = FxHashSet::default();
        for a in &self.atoms {
            for t in a.terms() {
                if let T::Var(v) = t {
                    out.insert(v);
                }
            }
        }
        let held = out.clone();
        for &(v, t) in &self.binds {
            match t {
                T::Const(_) => {
                    out.insert(v);
                }
                T::Var(w) if held.contains(&w) => {
                    out.insert(v);
                }
                _ => {}
            }
        }
        out
    }
}

fn fcq_bytes(q: &FCq) -> usize {
    q.atoms.len() * std::mem::size_of::<FAtom>()
        + q.binds.len() * std::mem::size_of::<(u32, T)>()
        + std::mem::size_of::<FCq>()
        + 32
}

/// Reflexive-transitive subrole closure of a named property `p`.
struct RoleClosure {
    /// Sorted, deduplicated named properties `q` with `q ⊑ p`.
    fwd_named: Vec<u32>,
    /// Sorted, deduplicated named properties `q` with `q⁻ ⊑ p`.
    inv_named: Vec<u32>,
    /// Sorted, deduplicated auxiliary roles `r` with `r ⊑ p`.
    aux: Vec<Role>,
    /// Named subroles `r ⊑ p` whose property appears in `tbox.concepts` as `∃r` or `∃r⁻`.
    witness_subroles: Vec<Role>,
    /// Full reflexive-transitive set of roles `r ⊑ p`.
    all: FxHashSet<Role>,
}

fn role_closure_bytes(rc: &RoleClosure) -> usize {
    std::mem::size_of::<RoleClosure>()
        + 64
        + rc.fwd_named.capacity() * std::mem::size_of::<u32>()
        + rc.inv_named.capacity() * std::mem::size_of::<u32>()
        + rc.aux.capacity() * std::mem::size_of::<Role>()
        + rc.witness_subroles.capacity() * std::mem::size_of::<Role>()
        + sparkles_budget::sizes::table_bytes_for::<Role>(rc.all.capacity())
}

/// Closure of a basic concept under concept and role inclusions.
#[derive(Default)]
struct BasicClosure {
    /// For a class closure: all named subclasses `c'` with `T ⊨ c' ⊑ c` (sorted).
    /// For an existential closure: maximal named classes `c'` with `T ⊨ c' ⊑ ∃r` (sorted).
    classes: Vec<u32>,
    /// All auxiliary existential roles `r'` with `∃r' ⊑ target`.
    exists_aux: Vec<Role>,
    /// Maximal named existential roles `r'` with `∃r' ⊑ target`.
    exists_named: Vec<Role>,
}

fn basic_closure_bytes(bc: &BasicClosure) -> usize {
    std::mem::size_of::<BasicClosure>()
        + 64
        + bc.classes.capacity() * std::mem::size_of::<u32>()
        + bc.exists_aux.capacity() * std::mem::size_of::<Role>()
        + bc.exists_named.capacity() * std::mem::size_of::<Role>()
}

/// Admit `FxHashSet` growth against `held` before allocating, using exact `hashbrown`
/// table sizing (`table_grown` + `table_bytes_for`) and tracking exact held bytes in
/// `charged`. Returns `Ok(false)` without allocating when `value` is already present.
fn admit_hashset_insert<T: Eq + std::hash::Hash>(
    set: &mut FxHashSet<T>,
    value: T,
    held: &mut crate::budget::Held,
    charged: &mut usize,
) -> Result<bool> {
    if set.contains(&value) {
        return Ok(false);
    }
    let old_cap = set.capacity();
    if set.len() >= old_cap {
        let add_items = if old_cap == 0 { 8 } else { 1 };
        let next_cap = sparkles_budget::sizes::table_grown(old_cap, set.len(), add_items);
        let add_bytes = sparkles_budget::sizes::table_bytes_for::<T>(next_cap);
        held.try_grow(add_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        set.reserve(add_items);
        let actual_bytes = sparkles_budget::sizes::table_bytes_for::<T>(set.capacity());
        let total = charged.saturating_add(add_bytes);
        if actual_bytes > total {
            held.try_grow(actual_bytes - total)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(total - actual_bytes);
        }
        *charged = actual_bytes;
    }
    set.insert(value);
    Ok(true)
}

/// Admit `Vec` growth against `held` before pushing, tracking exact held bytes in `charged`.
fn admit_vec_push<T>(
    vec: &mut Vec<T>,
    value: T,
    held: &mut crate::budget::Held,
    charged: &mut usize,
) -> Result<()> {
    let old = vec.capacity();
    let elem = size_of::<T>();
    let next = sparkles_budget::sizes::vec_grown(old, vec.len(), 1, elem);
    if next > old {
        let add = next.saturating_mul(elem);
        held.try_grow(add)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        vec.reserve_exact(next - vec.len());
        let release = old.saturating_mul(elem);
        held.shrink(release);
        *charged = charged.saturating_add(add).saturating_sub(release);
    }
    vec.push(value);
    Ok(())
}

#[derive(Debug)]
struct ExpandedBasics {
    classes: Vec<u32>,
    exists_aux: Vec<Role>,
    exists_named: Vec<Role>,
    charged: usize,
}

/// Stream seed basics into an admitted, deduplicating BFS over `tbox.concepts` and
/// `tbox.roles`, returning the three output vectors already admitted and charged in `held`.
/// `feed_seeds` may perform its own outer polling (for empty lookups) before pushing each
/// discovered seed.
fn expand_basics_with<F>(
    tbox: &Tbox,
    feed_seeds: F,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<ExpandedBasics>
where
    F: FnOnce(&mut dyn FnMut(Basic) -> Result<()>) -> Result<()>,
{
    let mut all: FxHashSet<Basic> = FxHashSet::default();
    let mut queue: Vec<Basic> = Vec::new();
    let mut all_charged = 0usize;
    let mut queue_charged = 0usize;
    let mut steps = 0usize;
    {
        let mut push_seed = |s: Basic| -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            if admit_hashset_insert(&mut all, s, held, &mut all_charged)? {
                admit_vec_push(&mut queue, s, held, &mut queue_charged)?;
            }
            Ok(())
        };
        feed_seeds(&mut push_seed)?;
    }
    let mut poll = || -> Result<()> {
        steps += 1;
        if steps.is_multiple_of(256) {
            stop()?;
        }
        Ok(())
    };
    if all.is_empty() {
        return Ok(ExpandedBasics {
            classes: Vec::new(),
            exists_aux: Vec::new(),
            exists_named: Vec::new(),
            charged: 0,
        });
    }
    while let Some(cur) = queue.pop() {
        poll()?;
        if let Some(subs) = tbox.concepts.get(&cur) {
            for &sub in subs {
                poll()?;
                if admit_hashset_insert(&mut all, sub, held, &mut all_charged)? {
                    admit_vec_push(&mut queue, sub, held, &mut queue_charged)?;
                }
            }
        }
        if let Basic::Exists(Role { p, inv }) = cur
            && let Some(rsubs) = tbox.roles.get(&p)
        {
            for &sub in rsubs {
                poll()?;
                let r = if inv { sub.inverse() } else { sub };
                let eb = Basic::Exists(r);
                if admit_hashset_insert(&mut all, eb, held, &mut all_charged)? {
                    admit_vec_push(&mut queue, eb, held, &mut queue_charged)?;
                }
            }
        }
    }
    drop(queue);
    held.shrink(queue_charged);
    let (mut class_cnt, mut aux_cnt, mut named_cnt) = (0usize, 0usize, 0usize);
    for &b in &all {
        poll()?;
        match b {
            Basic::Class(_) => class_cnt += 1,
            Basic::Exists(r) if tbox.is_aux(r.p) => aux_cnt += 1,
            Basic::Exists(_) => named_cnt += 1,
            // an extended TBox is never factored
            Basic::Top | Basic::DataExists(..) => {}
        }
    }
    let result_bytes = class_cnt.saturating_mul(size_of::<u32>()).saturating_add(
        aux_cnt
            .saturating_add(named_cnt)
            .saturating_mul(size_of::<Role>()),
    );
    held.try_grow(result_bytes)
        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    let mut classes = Vec::with_capacity(class_cnt);
    let mut exists_aux = Vec::with_capacity(aux_cnt);
    let mut exists_named = Vec::with_capacity(named_cnt);
    for b in all {
        poll()?;
        match b {
            Basic::Class(c) => classes.push(c),
            Basic::Exists(r) if tbox.is_aux(r.p) => exists_aux.push(r),
            Basic::Exists(r) => exists_named.push(r),
            Basic::Top | Basic::DataExists(..) => {}
        }
    }
    held.shrink(all_charged);
    classes.sort_unstable();
    classes.dedup();
    exists_aux.sort_unstable();
    exists_aux.dedup();
    exists_named.sort_unstable();
    exists_named.dedup();
    let actual_result = classes
        .capacity()
        .saturating_mul(size_of::<u32>())
        .saturating_add(
            exists_aux
                .capacity()
                .saturating_add(exists_named.capacity())
                .saturating_mul(size_of::<Role>()),
        );
    if actual_result > result_bytes {
        held.try_grow(actual_result - result_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
    } else {
        held.shrink(result_bytes - actual_result);
    }
    Ok(ExpandedBasics {
        classes,
        exists_aux,
        exists_named,
        charged: actual_result,
    })
}

fn expand_basics_iter(
    tbox: &Tbox,
    seeds: impl IntoIterator<Item = Basic>,
    stop: &dyn Fn() -> Result<()>,
    held: &mut crate::budget::Held,
) -> Result<ExpandedBasics> {
    expand_basics_with(
        tbox,
        |push_seed| {
            for s in seeds {
                push_seed(s)?;
            }
            Ok(())
        },
        stop,
        held,
    )
}

/// Lazily memoized, budget-charged TBox hierarchy closures for one BGP rewriting.
struct Hierarchy<'a> {
    tbox: &'a Tbox,
    base: u32,
    /// Named properties `p` that appear directly as `Basic::Exists(Role { p, .. })` on the
    /// right-hand side of at least one concept inclusion in `tbox.concepts`.
    witness_roles: FxHashSet<u32>,
    roles: FxHashMap<u32, RoleClosure>,
    class_closures: FxHashMap<u32, BasicClosure>,
    exists_closures: FxHashMap<Role, BasicClosure>,
}

impl<'a> Hierarchy<'a> {
    fn new(
        tbox: &'a Tbox,
        base: u32,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<Self> {
        let mut witness_count = 0usize;
        for (i, (k, v)) in tbox.concepts.iter().enumerate() {
            if i.is_multiple_of(256) {
                stop()?;
            }
            if !v.is_empty()
                && let Basic::Exists(r) = k
                && !tbox.is_aux(r.p)
            {
                witness_count += 1;
            }
        }
        let witness_bytes = witness_count
            .saturating_mul(std::mem::size_of::<u32>() + 8)
            .saturating_add(64);
        held.try_grow(witness_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut witness_roles =
            FxHashSet::with_capacity_and_hasher(witness_count, Default::default());
        for (i, (k, v)) in tbox.concepts.iter().enumerate() {
            if i.is_multiple_of(256) {
                stop()?;
            }
            if !v.is_empty()
                && let Basic::Exists(r) = k
                && !tbox.is_aux(r.p)
            {
                witness_roles.insert(r.p);
            }
        }
        Ok(Self {
            tbox,
            base,
            witness_roles,
            roles: FxHashMap::default(),
            class_closures: FxHashMap::default(),
            exists_closures: FxHashMap::default(),
        })
    }

    fn role_closure(
        &mut self,
        p: u32,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<&RoleClosure> {
        if self.roles.contains_key(&p) {
            return Ok(&self.roles[&p]);
        }
        if p >= self.base {
            let est = std::mem::size_of::<RoleClosure>()
                + 64
                + std::mem::size_of::<u32>()
                + std::mem::size_of::<Role>()
                + 8;
            held.try_grow(est)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let mut all = FxHashSet::with_capacity_and_hasher(1, Default::default());
            all.insert(Role { p, inv: false });
            let rc = RoleClosure {
                fwd_named: vec![p],
                inv_named: Vec::new(),
                aux: Vec::new(),
                witness_subroles: Vec::new(),
                all,
            };
            let actual = role_closure_bytes(&rc);
            if actual > est {
                held.try_grow(actual - est)
                    .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            } else {
                held.shrink(est - actual);
            }
            self.roles.insert(p, rc);
            return Ok(&self.roles[&p]);
        }
        let mut all: FxHashSet<Role> = FxHashSet::default();
        let mut queue: Vec<Role> = Vec::new();
        let mut all_charged = 0usize;
        let mut queue_charged = 0usize;
        let seed = Role { p, inv: false };
        admit_hashset_insert(&mut all, seed, held, &mut all_charged)?;
        admit_vec_push(&mut queue, seed, held, &mut queue_charged)?;
        let mut steps = 0usize;
        let mut poll = || -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(256) {
                stop()?;
            }
            Ok(())
        };
        while let Some(cur) = queue.pop() {
            poll()?;
            if let Some(subs) = self.tbox.roles.get(&cur.p) {
                for &sub in subs {
                    poll()?;
                    let r = if cur.inv { sub.inverse() } else { sub };
                    if admit_hashset_insert(&mut all, r, held, &mut all_charged)? {
                        admit_vec_push(&mut queue, r, held, &mut queue_charged)?;
                    }
                }
            }
        }
        drop(queue);
        held.shrink(queue_charged);
        let (mut fwd_cnt, mut inv_cnt, mut aux_cnt, mut wit_cnt) = (0usize, 0usize, 0usize, 0usize);
        for &r in &all {
            poll()?;
            if self.tbox.is_aux(r.p) {
                aux_cnt += 1;
            } else {
                if r.inv {
                    inv_cnt += 1;
                } else {
                    fwd_cnt += 1;
                }
                if self.witness_roles.contains(&r.p) {
                    wit_cnt += 1;
                }
            }
        }
        let vecs_est = std::mem::size_of::<RoleClosure>()
            + 64
            + (fwd_cnt + inv_cnt) * std::mem::size_of::<u32>()
            + (aux_cnt + wit_cnt) * std::mem::size_of::<Role>();
        held.try_grow(vecs_est)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut fwd_named = Vec::with_capacity(fwd_cnt);
        let mut inv_named = Vec::with_capacity(inv_cnt);
        let mut aux = Vec::with_capacity(aux_cnt);
        let mut witness_subroles = Vec::with_capacity(wit_cnt);
        for &r in &all {
            poll()?;
            if self.tbox.is_aux(r.p) {
                aux.push(r);
            } else {
                if r.inv {
                    inv_named.push(r.p);
                } else {
                    fwd_named.push(r.p);
                }
                if self.witness_roles.contains(&r.p) {
                    witness_subroles.push(r);
                }
            }
        }
        fwd_named.sort_unstable();
        fwd_named.dedup();
        inv_named.sort_unstable();
        inv_named.dedup();
        aux.sort_unstable();
        aux.dedup();
        witness_subroles.sort_unstable();
        witness_subroles.dedup();
        let rc = RoleClosure {
            fwd_named,
            inv_named,
            aux,
            witness_subroles,
            all,
        };
        let actual = role_closure_bytes(&rc);
        let total = all_charged.saturating_add(vecs_est);
        if actual > total {
            held.try_grow(actual - total)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(total - actual);
        }
        self.roles.insert(p, rc);
        Ok(&self.roles[&p])
    }

    /// Whether `T ⊨ sub ⊑ sup`.
    fn role_implies(
        &mut self,
        sub: Role,
        sup: Role,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<bool> {
        let target = if sup.inv { sub.inverse() } else { sub };
        Ok(self.role_closure(sup.p, stop, held)?.all.contains(&target))
    }

    /// Prune a sorted, deduplicated list of named roles to its maximal elements under
    /// `T ⊨ r1 ⊑ r2`, breaking equivalence ties by keeping the smallest `Role`.
    /// `roles` must already be accounted for in `result_charged`.
    fn maximal_roles(
        &mut self,
        roles: Vec<Role>,
        result_charged: &mut usize,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<Vec<Role>> {
        if roles.len() <= 1 {
            return Ok(roles);
        }
        let in_bytes = roles.capacity().saturating_mul(size_of::<Role>());
        let mut out: Vec<Role> = Vec::new();
        let mut out_charged = 0usize;
        let mut checks = 0usize;
        'outer: for &r1 in &roles {
            for &r2 in &roles {
                checks += 1;
                if checks.is_multiple_of(256) {
                    stop()?;
                }
                if r1 != r2
                    && self.role_implies(r1, r2, stop, held)?
                    && (!self.role_implies(r2, r1, stop, held)? || r2 < r1)
                {
                    continue 'outer;
                }
            }
            admit_vec_push(&mut out, r1, held, &mut out_charged)?;
        }
        drop(roles);
        let release = in_bytes.min(*result_charged);
        held.shrink(release);
        *result_charged = result_charged
            .saturating_sub(release)
            .saturating_add(out_charged);
        Ok(out)
    }

    /// Prune a sorted, deduplicated list of named classes to its maximal elements under
    /// `T ⊨ c1 ⊑ c2`, breaking equivalence ties by keeping the smallest symbol ID.
    /// `classes` must already be accounted for in `result_charged`.
    fn maximal_classes(
        &mut self,
        classes: Vec<u32>,
        result_charged: &mut usize,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<Vec<u32>> {
        if classes.len() <= 1 {
            return Ok(classes);
        }
        let in_bytes = classes.capacity().saturating_mul(size_of::<u32>());
        let mut out: Vec<u32> = Vec::new();
        let mut out_charged = 0usize;
        let mut checks = 0usize;
        'outer: for &c1 in &classes {
            for &c2 in &classes {
                checks += 1;
                if checks.is_multiple_of(256) {
                    stop()?;
                }
                if c1 != c2 {
                    let c1_in_c2 = self
                        .class_closure(c2, stop, held)?
                        .classes
                        .binary_search(&c1)
                        .is_ok();
                    if c1_in_c2 {
                        let c2_in_c1 = self
                            .class_closure(c1, stop, held)?
                            .classes
                            .binary_search(&c2)
                            .is_ok();
                        if !c2_in_c1 || c2 < c1 {
                            continue 'outer;
                        }
                    }
                }
            }
            admit_vec_push(&mut out, c1, held, &mut out_charged)?;
        }
        drop(classes);
        let release = in_bytes.min(*result_charged);
        held.shrink(release);
        *result_charged = result_charged
            .saturating_sub(release)
            .saturating_add(out_charged);
        Ok(out)
    }

    fn class_closure(
        &mut self,
        c: u32,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<&BasicClosure> {
        if self.class_closures.contains_key(&c) {
            return Ok(&self.class_closures[&c]);
        }
        if c >= self.base {
            let est = std::mem::size_of::<BasicClosure>() + 64 + std::mem::size_of::<u32>();
            held.try_grow(est)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let bc = BasicClosure {
                classes: vec![c],
                exists_aux: Vec::new(),
                exists_named: Vec::new(),
            };
            let actual = basic_closure_bytes(&bc);
            if actual > est {
                held.try_grow(actual - est)
                    .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            } else {
                held.shrink(est - actual);
            }
            self.class_closures.insert(c, bc);
            return Ok(&self.class_closures[&c]);
        }
        let ExpandedBasics {
            classes,
            exists_aux,
            exists_named: all_exists_named,
            charged: mut result_charged,
        } = expand_basics_iter(self.tbox, std::iter::once(Basic::Class(c)), stop, held)?;
        let exists_named = self.maximal_roles(all_exists_named, &mut result_charged, stop, held)?;
        let bc = BasicClosure {
            classes,
            exists_aux,
            exists_named,
        };
        let actual = basic_closure_bytes(&bc);
        if actual > result_charged {
            held.try_grow(actual - result_charged)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(result_charged - actual);
        }
        self.class_closures.insert(c, bc);
        Ok(&self.class_closures[&c])
    }

    /// Existential concept inclusions `B ⊑ ∃r0` (only concepts reachable through at least
    /// one concept inclusion in `tbox.concepts`, never pure role inclusions alone).
    /// Streams seeds directly into the admitted deduplicating BFS without materializing
    /// an intermediate `N × M` seed vector.
    fn exists_closure(
        &mut self,
        r0: Role,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<&BasicClosure> {
        if self.exists_closures.contains_key(&r0) {
            return Ok(&self.exists_closures[&r0]);
        }
        if r0.p >= self.base {
            let bc = BasicClosure::default();
            held.try_grow(basic_closure_bytes(&bc))
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            self.exists_closures.insert(r0, bc);
            return Ok(&self.exists_closures[&r0]);
        }
        let tbox = self.tbox;
        self.role_closure(r0.p, stop, held)?;
        let ExpandedBasics {
            classes: all_classes,
            exists_aux,
            exists_named: all_exists_named,
            charged: mut result_charged,
        } = {
            let rc = &self.roles[&r0.p];
            expand_basics_with(
                tbox,
                |push_seed| {
                    for (i, &r) in rc.all.iter().enumerate() {
                        if i.is_multiple_of(256) {
                            stop()?;
                        }
                        let sub = if r0.inv { r.inverse() } else { r };
                        if let Some(cs) = tbox.concepts.get(&Basic::Exists(sub)) {
                            for &b in cs {
                                push_seed(b)?;
                            }
                        }
                    }
                    Ok(())
                },
                stop,
                held,
            )?
        };
        let classes = self.maximal_classes(all_classes, &mut result_charged, stop, held)?;
        let exists_named = self.maximal_roles(all_exists_named, &mut result_charged, stop, held)?;
        let bc = BasicClosure {
            classes,
            exists_aux,
            exists_named,
        };
        let actual = basic_closure_bytes(&bc);
        if actual > result_charged {
            held.try_grow(actual - result_charged)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        } else {
            held.shrink(result_charged - actual);
        }
        self.exists_closures.insert(r0, bc);
        Ok(&self.exists_closures[&r0])
    }

    /// Named class alternatives for a factored class atom (already populated during rewriting).
    fn class_values(&self, c: u32) -> &[u32] {
        &self.class_closures[&c].classes
    }

    /// Named forward property alternatives for a factored role atom.
    fn fwd_values(&self, p: u32) -> &[u32] {
        &self.roles[&p].fwd_named
    }

    /// Named inverse property alternatives for a factored inverse role atom.
    fn inv_values(&self, p: u32) -> &[u32] {
        &self.roles[&p].inv_named
    }
}

impl Bgp<'_> {
    fn normalize_factored(&self, mut q: FCq) -> FCq {
        q.atoms.sort_unstable();
        q.atoms.dedup();
        q.binds.sort_unstable();
        q.binds.dedup();
        q
    }

    fn unbound_terms_factored(&self, q: &FCq) -> FxHashSet<T> {
        let mut count: FxHashMap<u32, u32> = FxHashMap::default();
        for a in &q.atoms {
            for t in a.terms() {
                if let T::Var(v) = t {
                    *count.entry(v).or_default() += 1;
                }
            }
        }
        let mut out: FxHashSet<T> = count
            .into_iter()
            .filter(|&(v, n)| n == 1 && !self.vars[v as usize].1)
            .map(|(v, _)| T::Var(v))
            .collect();
        out.insert(T::Free);
        out
    }

    /// Atoms that structurally imply `a` beyond the homogeneous named hierarchy already
    /// factored into `a`'s `VALUES` set.
    fn implied_factored(
        &self,
        a: FAtom,
        unbound: &FxHashSet<T>,
        hier: &mut Hierarchy<'_>,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
        out: &mut Vec<FAtom>,
    ) -> Result<()> {
        let from_exists_role = |r: Role, x: T, aux: bool, out: &mut Vec<FAtom>| match (aux, r.inv) {
            (true, false) => out.push(FAtom::AuxR(r.p, x, T::Free)),
            (true, true) => out.push(FAtom::AuxR(r.p, T::Free, x)),
            (false, false) => out.push(FAtom::R(r.p, x, T::Free)),
            (false, true) => out.push(FAtom::R(r.p, T::Free, x)),
        };
        match a {
            FAtom::C(c, x) => {
                let cc = hier.class_closure(c, stop, held)?;
                for &r in &cc.exists_aux {
                    from_exists_role(r, x, true, out);
                }
                for &r in &cc.exists_named {
                    from_exists_role(r, x, false, out);
                }
            }
            FAtom::R(p, s, o) => {
                {
                    let rc = hier.role_closure(p, stop, held)?;
                    if !rc.inv_named.is_empty() {
                        let redundant_self = s == o
                            && rc
                                .inv_named
                                .iter()
                                .all(|q| rc.fwd_named.binary_search(q).is_ok());
                        if !redundant_self {
                            out.push(FAtom::InvR(p, o, s));
                        }
                    }
                    for &r in &rc.aux {
                        out.push(if r.inv {
                            FAtom::AuxR(r.p, o, s)
                        } else {
                            FAtom::AuxR(r.p, s, o)
                        });
                    }
                }
                if unbound.contains(&o) {
                    let ec = hier.exists_closure(Role { p, inv: false }, stop, held)?;
                    for &c in &ec.classes {
                        out.push(FAtom::C(c, s));
                    }
                    for &r in &ec.exists_aux {
                        from_exists_role(r, s, true, out);
                    }
                    for &r in &ec.exists_named {
                        from_exists_role(r, s, false, out);
                    }
                }
                if unbound.contains(&s) {
                    let ec = hier.exists_closure(Role { p, inv: true }, stop, held)?;
                    for &c in &ec.classes {
                        out.push(FAtom::C(c, o));
                    }
                    for &r in &ec.exists_aux {
                        from_exists_role(r, o, true, out);
                    }
                    for &r in &ec.exists_named {
                        from_exists_role(r, o, false, out);
                    }
                }
            }
            // All subroles, auxiliary roles, and existential rewrites of `p` are already
            // generated from `FAtom::R(p, ..)`; `InvR` only captures stored inverse triples.
            FAtom::InvR(..) => {}
            FAtom::AuxR(q, s, o) => {
                let t = self.tbox;
                for &r in t.roles.get(&q).into_iter().flatten() {
                    let (a_s, a_o) = if r.inv { (o, s) } else { (s, o) };
                    out.push(if t.is_aux(r.p) {
                        FAtom::AuxR(r.p, a_s, a_o)
                    } else {
                        FAtom::R(r.p, a_s, a_o)
                    });
                }
                let from_basic = |b: Basic, x: T, out: &mut Vec<FAtom>| match b {
                    Basic::Class(c) => out.push(FAtom::C(c, x)),
                    Basic::Exists(r) => from_exists_role(r, x, t.is_aux(r.p), out),
                    Basic::Top | Basic::DataExists(..) => {}
                };
                if unbound.contains(&o) {
                    let e = Basic::Exists(Role { p: q, inv: false });
                    for &b in t.concepts.get(&e).into_iter().flatten() {
                        from_basic(b, s, out);
                    }
                }
                if unbound.contains(&s) {
                    let e = Basic::Exists(Role { p: q, inv: true });
                    for &b in t.concepts.get(&e).into_iter().flatten() {
                        from_basic(b, o, out);
                    }
                }
            }
        }
        Ok(())
    }

    /// Unify atoms `i` and `j` of `q` using `(lhs.0, rhs.0)` and `(lhs.1, rhs.1)` into `make_atom`.
    fn unify_factored_pair(
        &self,
        q: &FCq,
        i: usize,
        j: usize,
        lhs: (T, T),
        rhs: (T, T),
        make_atom: impl FnOnce(T, T) -> FAtom,
    ) -> Option<FCq> {
        let (s1, o1) = lhs;
        let (s2, o2) = rhs;
        let mut sub: FxHashMap<u32, T> = FxHashMap::default();
        let mut binds = q.binds.clone();
        let find = |sub: &FxHashMap<u32, T>, mut t: T| {
            while let T::Var(v) = t {
                match sub.get(&v) {
                    Some(&n) => t = n,
                    None => break,
                }
            }
            t
        };
        for (x, y) in [(s1, s2), (o1, o2)] {
            let (x, y) = (find(&sub, x), find(&sub, y));
            match (x, y) {
                _ if x == y => {}
                (T::Free, _) | (_, T::Free) => {}
                (T::Const(_), T::Const(_)) => return None,
                (T::Var(v), c @ T::Const(k)) | (c @ T::Const(k), T::Var(v)) => {
                    if let Some(value) = self.values.get(&v) {
                        if *value != self.consts[k as usize] {
                            return None;
                        }
                        sub.insert(v, c);
                        continue;
                    }
                    sub.insert(v, c);
                    binds.push((v, c));
                }
                (T::Var(v), T::Var(w)) => {
                    let (bv, bw) = (self.values.get(&v), self.values.get(&w));
                    if let (Some(a), Some(b)) = (bv, bw) {
                        if a != b {
                            return None;
                        }
                        sub.insert(v, T::Var(w));
                        continue;
                    }
                    let (from, to) = if bw.is_some() {
                        (v, w)
                    } else if bv.is_some() || !self.vars[w as usize].1 {
                        (w, v)
                    } else {
                        (v, w)
                    };
                    sub.insert(from, T::Var(to));
                    binds.push((from, T::Var(to)));
                }
            }
        }
        let merge = |x: T, y: T| {
            let (x, y) = (find(&sub, x), find(&sub, y));
            if x == T::Free { y } else { x }
        };
        let unified = make_atom(merge(s1, s2), merge(o1, o2));
        let mut atoms: Vec<FAtom> = Vec::with_capacity(q.atoms.len() - 1);
        for (k, at) in q.atoms.iter().enumerate() {
            if k == i {
                atoms.push(unified);
            } else if k != j {
                atoms.push(at.map(|t| find(&sub, t)));
            }
        }
        let binds = binds.into_iter().map(|(v, t)| (v, find(&sub, t))).collect();
        Some(self.normalize_factored(FCq { atoms, binds }))
    }

    /// Hierarchy-factored PerfectRef from `q0`, or `None` when the rewriting passes `max`
    /// branches. Every closure and intermediate query is charged to `budget`.
    fn factored_perfect_ref(
        &self,
        q0: FCq,
        max: usize,
        hier: &mut Hierarchy<'_>,
        hier_held: &mut crate::budget::Held,
        stop: &dyn Fn() -> Result<()>,
        budget: &Arc<crate::budget::Budget>,
    ) -> Result<Option<(Vec<FCq>, crate::budget::Held)>> {
        let mut held = crate::budget::Held::new(budget);
        let Some(out) =
            self.factored_perfect_ref_charged(q0, max, hier, hier_held, stop, &mut held)?
        else {
            return Ok(None);
        };
        let kept_bytes = out
            .iter()
            .fold(0usize, |acc, q| acc.saturating_add(fcq_bytes(q)));
        held.shrink(held.bytes().saturating_sub(kept_bytes));
        Ok(Some((out, held)))
    }

    fn factored_perfect_ref_charged(
        &self,
        q0: FCq,
        max: usize,
        hier: &mut Hierarchy<'_>,
        hier_held: &mut crate::budget::Held,
        stop: &dyn Fn() -> Result<()>,
        held: &mut crate::budget::Held,
    ) -> Result<Option<Vec<FCq>>> {
        let q0 = self.normalize_factored(q0);
        let mut seen: FxHashSet<FCq> = FxHashSet::default();
        let mut order: Vec<FCq> = Vec::new();
        let n = 2 * fcq_bytes(&q0);
        held.try_grow(n)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        seen.insert(q0.clone());
        order.push(q0);
        let mut next = 0;
        let mut implied = Vec::new();
        while next < order.len() {
            if next % 64 == 0 {
                stop()?;
            }
            let q = order[next].clone();
            next += 1;
            let mut add = |f: FCq, order: &mut Vec<FCq>| -> Result<bool> {
                if !seen.contains(&f) {
                    let n = 2 * fcq_bytes(&f);
                    held.try_grow(n)
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    seen.insert(f.clone());
                    order.push(f);
                    if order.len() > max {
                        return Ok(false);
                    }
                }
                Ok(true)
            };
            let mut tried = 0usize;
            let mut attempt = || -> Result<()> {
                tried += 1;
                if tried.is_multiple_of(256) {
                    stop()?;
                }
                Ok(())
            };
            let unbound = self.unbound_terms_factored(&q);
            for i in 0..q.atoms.len() {
                implied.clear();
                self.implied_factored(q.atoms[i], &unbound, hier, stop, hier_held, &mut implied)?;
                for &a in &implied {
                    attempt()?;
                    let mut atoms = q.atoms.clone();
                    atoms[i] = a;
                    let f = self.normalize_factored(FCq {
                        atoms,
                        binds: q.binds.clone(),
                    });
                    if !add(f, &mut order)? {
                        return Ok(None);
                    }
                }
            }
            // Unify pairs that can unlock existential witnesses: auxiliary roles from
            // qualified existentials, and named roles sharing a direct existential-target
            // subrole (including forward/inverse combinations).
            for i in 0..q.atoms.len() {
                for j in i + 1..q.atoms.len() {
                    attempt()?;
                    match (q.atoms[i], q.atoms[j]) {
                        (FAtom::AuxR(q1, s1, o1), FAtom::AuxR(q2, s2, o2)) if q1 == q2 => {
                            if let Some(r) =
                                self.unify_factored_pair(&q, i, j, (s1, o1), (s2, o2), |s, o| {
                                    FAtom::AuxR(q1, s, o)
                                })
                                && !add(r, &mut order)?
                            {
                                return Ok(None);
                            }
                        }
                        (FAtom::R(p1, s1, o1), FAtom::R(p2, s2, o2)) => {
                            hier.role_closure(p1, stop, hier_held)?;
                            hier.role_closure(p2, stop, hier_held)?;
                            let ws1 = &hier.roles[&p1].witness_subroles;
                            let ws2 = &hier.roles[&p2].witness_subroles;
                            // Intersect the sorted witness subrole lists in O(|ws1| + |ws2|)
                            // without cloning, retaining both forward and inverse orientations
                            // for every matching property ID.
                            let (mut a, mut b) = (0usize, 0usize);
                            while a < ws1.len() && b < ws2.len() {
                                attempt()?;
                                let p1_id = ws1[a].p;
                                let p2_id = ws2[b].p;
                                match p1_id.cmp(&p2_id) {
                                    std::cmp::Ordering::Less => a += 1,
                                    std::cmp::Ordering::Greater => b += 1,
                                    std::cmp::Ordering::Equal => {
                                        let a_end = a
                                            + 1
                                            + usize::from(
                                                ws1.get(a + 1).is_some_and(|r| r.p == p1_id),
                                            );
                                        let b_end = b
                                            + 1
                                            + usize::from(
                                                ws2.get(b + 1).is_some_and(|r| r.p == p2_id),
                                            );
                                        for r1 in &ws1[a..a_end] {
                                            for r2 in &ws2[b..b_end] {
                                                attempt()?;
                                                let lhs = if r1.inv { (o1, s1) } else { (s1, o1) };
                                                let rhs = if r2.inv { (o2, s2) } else { (s2, o2) };
                                                if let Some(r) = self.unify_factored_pair(
                                                    &q,
                                                    i,
                                                    j,
                                                    lhs,
                                                    rhs,
                                                    |s, o| FAtom::R(r1.p, s, o),
                                                ) && !add(r, &mut order)?
                                                {
                                                    return Ok(None);
                                                }
                                            }
                                        }
                                        a = a_end;
                                        b = b_end;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // Drop auxiliary-role branches and ensure every surviving atom's closure is populated.
        order.retain(|q| !q.atoms.iter().any(|a| matches!(a, FAtom::AuxR(..))));
        let mut checks = 0usize;
        for q in &order {
            for &a in &q.atoms {
                checks += 1;
                if checks.is_multiple_of(256) {
                    stop()?;
                }
                match a {
                    FAtom::C(c, _) => {
                        hier.class_closure(c, stop, hier_held)?;
                    }
                    FAtom::R(p, _, _) | FAtom::InvR(p, _, _) => {
                        hier.role_closure(p, stop, hier_held)?;
                    }
                    FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
                }
            }
        }
        order.retain(|q| {
            q.atoms.iter().all(|a| match *a {
                FAtom::C(c, _) => !hier.class_values(c).is_empty(),
                FAtom::R(p, _, _) => !hier.fwd_values(p).is_empty(),
                FAtom::InvR(p, _, _) => !hier.inv_values(p).is_empty(),
                FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
            })
        });
        let sets: Vec<FxHashSet<FAtom>> = order
            .iter()
            .map(|q| q.atoms.iter().copied().collect())
            .collect();
        let vars: Vec<FxHashSet<u32>> = order.iter().map(|q| q.bound_vars()).collect();
        let mut keep = Vec::with_capacity(order.len());
        let mut sub_checks = 0usize;
        for i in 0..order.len() {
            let mut subsumed = false;
            for j in 0..order.len() {
                sub_checks += 1;
                if sub_checks.is_multiple_of(256) {
                    stop()?;
                }
                if j != i
                    && order[j].binds == order[i].binds
                    && vars[j] == vars[i]
                    && sets[j].len() < sets[i].len()
                    && sets[j].is_subset(&sets[i])
                {
                    subsumed = true;
                    break;
                }
            }
            keep.push(!subsumed);
        }
        let mut out: Vec<FCq> = Vec::new();
        for (q, k) in order.into_iter().zip(keep) {
            if k {
                out.push(q);
            }
        }
        Ok(Some(out))
    }
}

/// The count of each variable and blank node in the SSE form of `text`, by name with its
/// sigil. A name inside a string literal counts too, which errs towards distinguished.
fn count_names(
    text: &str,
    out: &mut FxHashMap<String, i64>,
    held: &mut crate::budget::Held,
) -> Result<()> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let sigil = if b[i] == b'?' {
            1
        } else if b[i] == b'_' && b.get(i + 1) == Some(&b':') {
            2
        } else {
            i += 1;
            continue;
        };
        i += sigil;
        while i < b.len() && !b[i].is_ascii_whitespace() && !b"()[]{}\"'".contains(&b[i]) {
            i += 1;
        }
        if i > start + sigil {
            count_name(&text[start..i], out, held)?;
        }
    }
    Ok(())
}

fn count_name(
    name: &str,
    out: &mut FxHashMap<String, i64>,
    held: &mut crate::budget::Held,
) -> Result<()> {
    if let Some(n) = out.get_mut(name) {
        *n += 1;
    } else {
        held.try_grow(name.len() + 96)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        out.insert(name.to_owned(), 1);
    }
    Ok(())
}

fn name_of(t: &TermPattern) -> Option<String> {
    match t {
        TermPattern::Variable(v) => Some(format!("?{}", v.as_str())),
        TermPattern::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        _ => None,
    }
}

fn reserved(iri: &str) -> bool {
    [OWL, RDF, RDFS, XSD].iter().any(|ns| iri.starts_with(ns))
}

/// One branch of a rewritten pattern: its triple patterns, any factored `VALUES` tables,
/// and the values unification gave the pattern's variables.
struct Rendered {
    patterns: Vec<TriplePattern>,
    values: Vec<(Variable, Vec<NamedNode>)>,
    binds: Vec<(u32, Expression)>,
    /// the bytes of the names of the variables the bindings give a value
    bind_names: usize,
    /// the patterns of the individuals of its individual atoms, joined to the branch
    extra: Vec<GraphPattern>,
    /// the datatype filters of its datatype atoms
    filters: Vec<Expression>,
}

impl Rendered {
    /// An estimate of the bytes a copy of the branch holds, with its terms' strings.
    fn bytes(&self) -> usize {
        fn term(t: &TermPattern) -> usize {
            match t {
                TermPattern::NamedNode(n) => n.as_str().len(),
                TermPattern::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
                TermPattern::Variable(v) => v.as_str().len(),
                TermPattern::BlankNode(b) => b.as_str().len(),
                #[allow(unreachable_patterns)]
                _ => 64,
            }
        }
        fn expr(e: &Expression) -> usize {
            match e {
                Expression::NamedNode(n) => n.as_str().len(),
                Expression::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
                Expression::Variable(v) => v.as_str().len(),
                _ => 64,
            }
        }
        let patterns: usize = self
            .patterns
            .iter()
            .map(|t| {
                let p = match &t.predicate {
                    NamedNodePattern::NamedNode(n) => n.as_str().len(),
                    NamedNodePattern::Variable(v) => v.as_str().len(),
                };
                term(&t.subject) + p + term(&t.object) + 3 * 48
            })
            .sum();
        let row_slot = size_of::<Vec<Option<GroundTerm>>>()
            .saturating_add(size_of::<Option<GroundTerm>>().max(48));
        let values: usize = self.values.iter().fold(0usize, |acc, (var, vals)| {
            let table_bytes = var
                .as_str()
                .len()
                .saturating_add(size_of::<(Variable, Vec<NamedNode>)>())
                .saturating_add(64);
            let rows_bytes = vals.iter().fold(0usize, |racc, n| {
                racc.saturating_add(n.as_str().len().saturating_add(row_slot))
            });
            acc.saturating_add(table_bytes).saturating_add(rows_bytes)
        });
        let binds: usize = self.binds.iter().map(|(_, e)| expr(e) + 128).sum();
        patterns
            .saturating_add(values)
            .saturating_add(binds)
            .saturating_add(self.bind_names)
            .saturating_add(self.extra.len().saturating_mul(INDIVIDUALS_BYTES))
            .saturating_add(self.filters.len().saturating_mul(FILTER_BYTES))
            .saturating_add(64)
    }
}

// The prefix plus the largest decimal usize on supported targets.
const FRESH_NAME_BYTES: usize = "__ql".len() + 20;

/// An estimate of the bytes of a datatype filter, with the IRIs of its datatypes.
const FILTER_BYTES: usize = 1024;

/// Size the heap owned by a temporary branch and its group key, excluding the
/// slots in the group vectors.
fn estimate_rendered_bytes(
    q: &Cq,
    consts: &[Term],
    names: &[Variable],
    iri: impl Fn(u32) -> usize,
) -> usize {
    let term_len = |t: T| -> usize {
        match t {
            T::Const(c) => match &consts[c as usize] {
                Term::NamedNode(n) => n.as_str().len(),
                Term::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
                _ => 64,
            },
            T::Free => FRESH_NAME_BYTES,
            T::Var(v) => names[v as usize].as_str().len(),
        }
    };
    let pattern_slot = size_of::<TriplePattern>().max(3 * 48);
    let binding_slot = size_of::<(u32, Expression)>().max(128);
    let rdf_type_len = oxrdf::vocab::rdf::TYPE.as_str().len();
    let patterns: usize = q.atoms.iter().fold(0usize, |acc, a| {
        let atom_bytes = match *a {
            Atom::C(c, x) => term_len(x)
                .saturating_add(rdf_type_len)
                .saturating_add(iri(c))
                .saturating_add(pattern_slot),
            Atom::R(p, s, o) => term_len(s)
                .saturating_add(iri(p))
                .saturating_add(term_len(o))
                .saturating_add(pattern_slot),
            Atom::Rd(p, s, _) => term_len(s)
                .saturating_add(iri(p))
                .saturating_add(FRESH_NAME_BYTES)
                .saturating_add(pattern_slot)
                .saturating_add(FILTER_BYTES),
            Atom::Top(x) => term_len(x).saturating_add(INDIVIDUALS_BYTES),
        };
        acc.saturating_add(atom_bytes)
    });
    let mut binds: usize = 0;
    let mut bind_names: usize = 0;
    for &(v, t) in &q.binds {
        // The binding vector reserves a slot even for a binding that gives no value.
        binds = binds.saturating_add(binding_slot);
        if t != T::Free {
            binds = binds.saturating_add(term_len(t));
            bind_names = bind_names.saturating_add(names[v as usize].as_str().len());
        }
    }
    let set_bytes = q
        .atoms
        .len()
        .saturating_mul(2)
        .saturating_add(q.binds.len())
        .saturating_mul(size_of::<u32>());
    patterns
        .saturating_add(binds)
        .saturating_add(bind_names)
        .saturating_add(set_bytes)
}

/// Size the heap owned by a temporary factored branch (including its `VALUES` tables)
/// and its group key, excluding the slots in the group vectors.
fn estimate_factored_rendered_bytes(
    q: &FCq,
    hier: &Hierarchy<'_>,
    consts: &[Term],
    names: &[Variable],
    iri: impl Fn(u32) -> usize,
) -> usize {
    let term_len = |t: T| -> usize {
        match t {
            T::Const(c) => match &consts[c as usize] {
                Term::NamedNode(n) => n.as_str().len(),
                Term::Literal(l) => {
                    l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
                }
                _ => 64,
            },
            T::Free => FRESH_NAME_BYTES,
            T::Var(v) => names[v as usize].as_str().len(),
        }
    };
    let pattern_slot = size_of::<TriplePattern>().max(3 * 48);
    let binding_slot = size_of::<(u32, Expression)>().max(128);
    let value_slot = size_of::<NamedNode>().max(48);
    let value_table_overhead = size_of::<(Variable, Vec<NamedNode>)>()
        .saturating_add(FRESH_NAME_BYTES)
        .saturating_add(64);
    let rdf_type_len = oxrdf::vocab::rdf::TYPE.as_str().len();
    let mut patterns: usize = 0;
    let mut values: usize = 0;
    for &a in &q.atoms {
        let (atom_bytes, vals) = match a {
            FAtom::C(c, x) => {
                let vals = hier.class_values(c);
                let obj_len = if vals.len() > 1 {
                    FRESH_NAME_BYTES
                } else {
                    iri(vals[0])
                };
                (
                    term_len(x)
                        .saturating_add(rdf_type_len)
                        .saturating_add(obj_len)
                        .saturating_add(pattern_slot),
                    vals,
                )
            }
            FAtom::R(p, s, o) => {
                let vals = hier.fwd_values(p);
                let pred_len = if vals.len() > 1 {
                    FRESH_NAME_BYTES
                } else {
                    iri(vals[0])
                };
                (
                    term_len(s)
                        .saturating_add(pred_len)
                        .saturating_add(term_len(o))
                        .saturating_add(pattern_slot),
                    vals,
                )
            }
            FAtom::InvR(p, s, o) => {
                let vals = hier.inv_values(p);
                let pred_len = if vals.len() > 1 {
                    FRESH_NAME_BYTES
                } else {
                    iri(vals[0])
                };
                (
                    term_len(s)
                        .saturating_add(pred_len)
                        .saturating_add(term_len(o))
                        .saturating_add(pattern_slot),
                    vals,
                )
            }
            FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
        };
        patterns = patterns.saturating_add(atom_bytes);
        if vals.len() > 1 {
            values = values.saturating_add(value_table_overhead);
            for &sym in vals {
                values = values.saturating_add(iri(sym).saturating_add(value_slot));
            }
        }
    }
    let mut binds: usize = 0;
    let mut bind_names: usize = 0;
    for &(v, t) in &q.binds {
        binds = binds.saturating_add(binding_slot);
        if t != T::Free {
            binds = binds.saturating_add(term_len(t));
            bind_names = bind_names.saturating_add(names[v as usize].as_str().len());
        }
    }
    let set_bytes = q
        .atoms
        .len()
        .saturating_mul(2)
        .saturating_add(q.binds.len())
        .saturating_mul(size_of::<u32>());
    patterns
        .saturating_add(values)
        .saturating_add(binds)
        .saturating_add(bind_names)
        .saturating_add(set_bytes)
}

/// Admit the new buffer alongside the old one before growing a group vector.
fn reserve_group_slot<T>(vec: &mut Vec<T>, held: &mut crate::budget::Held) -> Result<()> {
    let old = vec.capacity();
    let elem = size_of::<T>();
    let next = sparkles_budget::sizes::vec_grown(old, vec.len(), 1, elem);
    if next > old {
        held.try_grow(next.saturating_mul(elem))
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        vec.reserve_exact(next - vec.len());
        held.shrink(old * elem);
    }
    Ok(())
}

/// Build the sorted, deduplicated list of bound variables of `q` into a pre-sized `Vec`
/// without allocating intermediate hash sets.
fn bound_vars_sorted(q: &Cq) -> Vec<u32> {
    let mut out = Vec::with_capacity(
        q.atoms
            .len()
            .saturating_mul(2)
            .saturating_add(q.binds.len()),
    );
    for a in &q.atoms {
        for t in a.terms() {
            if let T::Var(v) = t {
                out.push(v);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    let atom_var_count = out.len();
    for &(v, t) in &q.binds {
        match t {
            T::Const(_) => out.push(v),
            T::Var(w) if out[..atom_var_count].binary_search(&w).is_ok() => out.push(v),
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn bound_vars_sorted_factored(q: &FCq) -> Vec<u32> {
    let mut out = Vec::with_capacity(
        q.atoms
            .len()
            .saturating_mul(2)
            .saturating_add(q.binds.len()),
    );
    for a in &q.atoms {
        for t in a.terms() {
            if let T::Var(v) = t {
                out.push(v);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    let atom_var_count = out.len();
    for &(v, t) in &q.binds {
        match t {
            T::Const(_) => out.push(v),
            T::Var(w) if out[..atom_var_count].binary_search(&w).is_ok() => out.push(v),
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// What became of one basic graph pattern.
enum Outcome {
    /// no inclusion changes it
    Unchanged,
    /// the union of its branches
    Rewritten(GraphPattern),
    /// left for derivation, for the reason given
    Derive(String),
}

struct Rewriter<'a> {
    tbox: &'a Tbox,
    max_union: usize,
    stop: &'a dyn Fn() -> Result<()>,
    /// registered extension property functions (if any) that must stay constant predicates
    extensions: Option<&'a sparkles_core::sparql::extensions::ExtensionRegistry>,
    /// the values of the query's initial bindings, by variable name
    bound: FxHashMap<String, Term>,
    /// the occurrences of each name in the whole query, which generated names avoid
    counts: FxHashMap<String, i64>,
    /// the named input graphs whose stored facts the rewritten patterns read beside the
    /// query's default graph
    graphs: Vec<NamedNode>,
    fresh: usize,
    /// a property path's warning has been given
    path_warned: bool,
    derive: Vec<Vec<TriplePattern>>,
    nodes: Vec<PlanInfo>,
    warnings: Vec<String>,
    /// charge for emitted rewritten algebra (first branch copies and wider-group filters);
    /// drops before `budget`
    emitted_held: crate::budget::Held,
    /// the snapshot whose statistics choose how rows left to unnamed individuals are
    /// checked, when the caller gives one
    snap: Option<&'a Snapshot>,
    /// the query's memory budget, declared last so buffers and `Held` drop before parent credit returns
    budget: Arc<crate::budget::Budget>,
}

impl Rewriter<'_> {
    /// An estimate of the rows of a branch from the snapshot's index: the fewest stored
    /// triples of one of its triple patterns' predicate, or class for a type pattern, over
    /// every graph, each counted by a prefix of the index. `None` without a snapshot, and for a branch with a
    /// variable predicate or one that reads the individuals, which the statistics do not
    /// bound.
    fn estimate(&self, b: &Rendered) -> Option<f64> {
        let snap = self.snap?;
        if !b.extra.is_empty() {
            return None;
        }
        let ty = snap.lookup_iri(oxrdf::vocab::rdf::TYPE.as_str());
        let mut least: Option<f64> = None;
        for tp in &b.patterns {
            let NamedNodePattern::NamedNode(p) = &tp.predicate else {
                return None;
            };
            let n = match (snap.lookup_iri(p.as_str()), &tp.object) {
                (None, _) => 0,
                (Some(p), TermPattern::NamedNode(c)) if Some(p) == ty => {
                    match snap.lookup_iri(c.as_str()) {
                        Some(c) => snap.count(Perm::Pos, &[p.0, c.0]).ok()?,
                        None => 0,
                    }
                }
                (Some(p), _) => snap.count(Perm::Pos, &[p.0]).ok()?,
            } as f64;
            least = Some(least.map_or(n, |l| l.min(n)));
        }
        Some(least.unwrap_or(1.0))
    }

    /// Whether the rows of the group `own` that leaves variables to unnamed individuals
    /// are checked one by one against the wider groups `wider` with `NOT EXISTS`, which
    /// probes them, rather than with one anti-join, which reads all their rows: when the
    /// statistics give `own` fewer than [`PER_ROW_FRACTION`] of their rows.
    fn per_row_check(&self, own: &[Rendered], wider: &[&Rendered]) -> bool {
        if let Some(fixed) = fixed_witness_check() {
            return fixed;
        }
        let sum = |bs: &mut dyn Iterator<Item = &Rendered>| -> Option<f64> {
            bs.map(|b| self.estimate(b)).sum::<Option<f64>>()
        };
        match (sum(&mut own.iter()), sum(&mut wider.iter().copied())) {
            (Some(own), Some(wider)) => own < PER_ROW_FRACTION * wider,
            _ => false,
        }
    }
    /// Whether `iri` names a built-in ARQ/Sparkles property function (including legacy
    /// pre-Apache HPL ARQ namespaces recognized by `arqpf::PfKind::of`) or a registered
    /// application property function, which must remain a constant predicate for the
    /// planner to recognize it.
    fn is_property_function(&self, iri: &str) -> bool {
        static BUILTIN_PFS: std::sync::OnceLock<FxHashSet<String>> = std::sync::OnceLock::new();
        let builtins = BUILTIN_PFS.get_or_init(|| {
            sparkles_core::sparql::catalog::property_functions()
                .into_iter()
                .collect()
        });
        sparkles_core::sparql::arqpf::PfKind::of(iri).is_some()
            || builtins.contains(iri)
            || self
                .extensions
                .is_some_and(|ext| ext.property(iri).is_some())
    }

    /// A variable the query does not name.
    fn fresh_var(&mut self) -> Variable {
        loop {
            self.fresh += 1;
            let name = format!("__ql{}", self.fresh);
            if !self.counts.contains_key(&format!("?{name}")) {
                return Variable::new_unchecked(name);
            }
        }
    }

    /// The rewriting of one basic graph pattern, whose variables in `needed` are
    /// distinguished: the context of the pattern reads their values.
    fn bgp(&mut self, patterns: &[TriplePattern], needed: &Needed) -> Result<Outcome> {
        let t0 = std::time::Instant::now();
        let tbox = self.tbox;
        let mut bgp = Bgp {
            tbox,
            vars: Vec::new(),
            consts: Vec::new(),
            values: FxHashMap::default(),
        };
        let mut var_ix: FxHashMap<String, u32> = FxHashMap::default();
        let mut const_ix: FxHashMap<Term, u32> = FxHashMap::default();
        let mut term = |x: &TermPattern, bgp: &mut Bgp| -> Option<T> {
            match x {
                TermPattern::Variable(_) | TermPattern::BlankNode(_) => {
                    let n = name_of(x).expect("a variable or a blank node");
                    let distinguished = match x {
                        TermPattern::Variable(v) => {
                            needed.has(v.as_str()) || self.bound.contains_key(v.as_str())
                        }
                        _ => false,
                    };
                    let ix = *var_ix.entry(n).or_insert_with(|| {
                        bgp.vars.push((x.clone(), distinguished));
                        (bgp.vars.len() - 1) as u32
                    });
                    Some(T::Var(ix))
                }
                TermPattern::NamedNode(n) => {
                    let t = Term::NamedNode(n.clone());
                    Some(T::Const(*const_ix.entry(t.clone()).or_insert_with(|| {
                        bgp.consts.push(t);
                        (bgp.consts.len() - 1) as u32
                    })))
                }
                TermPattern::Literal(l) => {
                    let t = Term::Literal(l.clone());
                    Some(T::Const(*const_ix.entry(t.clone()).or_insert_with(|| {
                        bgp.consts.push(t);
                        (bgp.consts.len() - 1) as u32
                    })))
                }
                #[allow(unreachable_patterns)]
                _ => None,
            }
        };
        let mut atoms = Vec::with_capacity(patterns.len());
        let mut affected = false;
        for t in patterns {
            let NamedNodePattern::NamedNode(p) = &t.predicate else {
                return Ok(Outcome::Derive("a pattern has a variable predicate".into()));
            };
            let (Some(s), Some(o)) = (term(&t.subject, &mut bgp), term(&t.object, &mut bgp)) else {
                return Ok(Outcome::Derive("a pattern has an RDF-star term".into()));
            };
            if p.as_ref() == oxrdf::vocab::rdf::TYPE {
                let TermPattern::NamedNode(c) = &t.object else {
                    return Ok(Outcome::Derive(
                        "a type pattern has a variable or literal class".into(),
                    ));
                };
                if reserved(c.as_str()) {
                    return Ok(Outcome::Derive(format!(
                        "a type pattern names the class <{}> of the RDF, RDFS or OWL vocabulary",
                        c.as_str()
                    )));
                }
                let sym = tbox.lookup(c.as_str());
                affected |= sym.is_some_and(|a| tbox.affects_class(a));
                atoms.push(Atom::C(sym.unwrap_or(u32::MAX), s));
            } else {
                if reserved(p.as_str()) {
                    return Ok(Outcome::Derive(format!(
                        "a pattern names the property <{}> of the RDF, RDFS or OWL vocabulary",
                        p.as_str()
                    )));
                }
                let sym = tbox.lookup(p.as_str());
                affected |= sym.is_some_and(|r| tbox.affects_role(r));
                atoms.push(Atom::R(sym.unwrap_or(u32::MAX), s, o));
            }
        }
        if !affected {
            return Ok(Outcome::Unchanged);
        }
        for (i, (x, _)) in bgp.vars.iter().enumerate() {
            if let TermPattern::Variable(v) = x
                && let Some(value) = self.bound.get(v.as_str())
            {
                bgp.values.insert(i as u32, value.clone());
            }
        }
        // a symbol the TBox does not know has no inclusion, so each gets its own
        let mut unknown: FxHashMap<NamedNode, u32> = FxHashMap::default();
        let mut extra: Vec<NamedNode> = Vec::new();
        let base = tbox.names.len() as u32;
        for (a, t) in atoms.iter_mut().zip(patterns) {
            let iri = match a {
                Atom::C(c, _) if *c == u32::MAX => match &t.object {
                    TermPattern::NamedNode(n) => n.clone(),
                    _ => unreachable!("a class atom has a constant class"),
                },
                Atom::R(p, ..) if *p == u32::MAX => match &t.predicate {
                    NamedNodePattern::NamedNode(n) => n.clone(),
                    _ => unreachable!("a property atom has a constant predicate"),
                },
                _ => continue,
            };
            let s = *unknown.entry(iri.clone()).or_insert_with(|| {
                extra.push(iri);
                base + extra.len() as u32 - 1
            });
            match a {
                Atom::C(c, _) => *c = s,
                Atom::R(p, ..) => *p = s,
                _ => unreachable!("a pattern makes class and property atoms"),
            }
        }
        let q0 = Cq {
            atoms,
            binds: Vec::new(),
        };
        let to_factored = |q: &Cq| -> FCq {
            FCq {
                atoms: q
                    .atoms
                    .iter()
                    .map(|a| match *a {
                        Atom::C(c, x) => FAtom::C(c, x),
                        Atom::R(p, s, o) => FAtom::R(p, s, o),
                        _ => unreachable!("a pattern makes class and property atoms"),
                    })
                    .collect(),
                binds: q.binds.clone(),
            }
        };
        // Payload fields come before their `Held` guards so payloads drop before credit returns.
        enum PlanBranches<'a> {
            Flat {
                branches: Vec<Cq>,
                _branches_held: crate::budget::Held,
            },
            Factored {
                branches: Vec<FCq>,
                _branches_held: crate::budget::Held,
                hier: Hierarchy<'a>,
                _hier_held: crate::budget::Held,
            },
        }
        // Pre-expansion factoring check: factor homogeneous named subclass/subproperty
        // hierarchies into compact `VALUES` bindings BEFORE combinatorial `UNION`
        // expansion when their flat product (including role hierarchies exposed by domain,
        // range, or existential replacements) crosses `FLAT_MULTI_ATOM_LIMIT` (multi-atom)
        // or `max_union` (any pattern). Skip allocating closures on small single-atom
        // queries whose flat union cannot pass `max_union`. The factored rewriting holds
        // no individual or datatype atom, so a TBox that makes them is not factored.
        let factoring = factoring_enabled() && !tbox.extended;
        let may_pre_factor =
            factoring && (q0.atoms.len() > 1 || 3 * tbox.names.len() > self.max_union);
        let mut pre_hier: Option<(Hierarchy<'_>, crate::budget::Held)> = None;
        if may_pre_factor {
            let mut hier_held = crate::budget::Held::new(&self.budget);
            let mut hier = Hierarchy::new(tbox, base, self.stop, &mut hier_held)?;
            let q0_unbound = bgp.unbound_terms(&q0);
            let mut has_factorable = false;
            let mut expanding_atoms = 0usize;
            let mut flat_product = 1usize;
            let mut pre_steps = 0usize;
            for &a in &q0.atoms {
                pre_steps += 1;
                if pre_steps.is_multiple_of(256) {
                    (self.stop)()?;
                }
                let (width, atom_factorable) = match a {
                    Atom::C(c, _) => {
                        hier.class_closure(c, self.stop, &mut hier_held)?;
                        let class_len = hier.class_closures[&c].classes.len();
                        let exists_len = hier.class_closures[&c].exists_named.len();
                        let mut w = class_len;
                        let mut fac = class_len > 1;
                        for idx in 0..exists_len {
                            pre_steps += 1;
                            if pre_steps.is_multiple_of(256) {
                                (self.stop)()?;
                            }
                            let rp = hier.class_closures[&c].exists_named[idx].p;
                            let rc = hier.role_closure(rp, self.stop, &mut hier_held)?;
                            w = w.saturating_add(
                                rc.fwd_named.len().saturating_add(rc.inv_named.len()),
                            );
                            fac |= rc.fwd_named.len() > 1 || rc.inv_named.len() > 1;
                        }
                        (w, fac)
                    }
                    Atom::R(p, s, o) => {
                        let rc = hier.role_closure(p, self.stop, &mut hier_held)?;
                        let mut w = rc.fwd_named.len().saturating_add(rc.inv_named.len());
                        let mut fac = rc.fwd_named.len() > 1 || rc.inv_named.len() > 1;
                        for (term, inv) in [(o, false), (s, true)] {
                            if !q0_unbound.contains(&term) {
                                continue;
                            }
                            let r0 = Role { p, inv };
                            hier.exists_closure(r0, self.stop, &mut hier_held)?;
                            let ec_classes = hier.exists_closures[&r0].classes.len();
                            for idx in 0..ec_classes {
                                pre_steps += 1;
                                if pre_steps.is_multiple_of(256) {
                                    (self.stop)()?;
                                }
                                let ec_c = hier.exists_closures[&r0].classes[idx];
                                let cl = hier
                                    .class_closure(ec_c, self.stop, &mut hier_held)?
                                    .classes
                                    .len();
                                w = w.saturating_add(cl);
                                fac |= cl > 1;
                            }
                            let ec_roles = hier.exists_closures[&r0].exists_named.len();
                            for idx in 0..ec_roles {
                                pre_steps += 1;
                                if pre_steps.is_multiple_of(256) {
                                    (self.stop)()?;
                                }
                                let rp = hier.exists_closures[&r0].exists_named[idx].p;
                                let rc = hier.role_closure(rp, self.stop, &mut hier_held)?;
                                w = w.saturating_add(
                                    rc.fwd_named.len().saturating_add(rc.inv_named.len()),
                                );
                                fac |= rc.fwd_named.len() > 1 || rc.inv_named.len() > 1;
                            }
                        }
                        (w, fac)
                    }
                    Atom::Top(_) | Atom::Rd(..) => {
                        unreachable!("a pattern makes class and property atoms")
                    }
                };
                has_factorable |= atom_factorable;
                if width > 1 {
                    expanding_atoms += 1;
                    flat_product = flat_product.saturating_mul(width);
                }
            }
            if has_factorable
                && ((expanding_atoms >= 2 && flat_product > FLAT_MULTI_ATOM_LIMIT)
                    || flat_product > self.max_union)
            {
                pre_hier = Some((hier, hier_held));
            } else {
                drop(hier);
                drop(hier_held);
            }
        }
        let plan = if let Some((mut hier, mut hier_held)) = pre_hier {
            let fq0 = to_factored(&q0);
            let Some((branches, branches_held)) = bgp.factored_perfect_ref(
                fq0,
                self.max_union,
                &mut hier,
                &mut hier_held,
                self.stop,
                &self.budget,
            )?
            else {
                drop(hier);
                drop(hier_held);
                return Ok(Outcome::Derive(format!(
                    "its rewriting passed budget.maxUnion ({} branches)",
                    self.max_union
                )));
            };
            PlanBranches::Factored {
                branches,
                _branches_held: branches_held,
                hier,
                _hier_held: hier_held,
            }
        } else {
            let start = bgp.normalize(q0.clone());
            if let Some((branches, branches_held)) =
                bgp.perfect_ref(q0.clone(), self.max_union, self.stop, &self.budget)?
            {
                // no inclusion applied: the pattern keeps its own form and multiplicities
                if branches.len() == 1 && branches[0] == start {
                    drop(branches);
                    drop(branches_held);
                    return Ok(Outcome::Unchanged);
                }
                PlanBranches::Flat {
                    branches,
                    _branches_held: branches_held,
                }
            } else if factoring {
                // Flat expansion exceeded `max_union` (for instance through existentials
                // unlocking deeper hierarchies); try factored rewriting before falling back.
                let mut hier_held = crate::budget::Held::new(&self.budget);
                let mut hier = Hierarchy::new(tbox, base, self.stop, &mut hier_held)?;
                let fq0 = to_factored(&q0);
                let Some((branches, branches_held)) = bgp.factored_perfect_ref(
                    fq0,
                    self.max_union,
                    &mut hier,
                    &mut hier_held,
                    self.stop,
                    &self.budget,
                )?
                else {
                    drop(hier);
                    drop(hier_held);
                    return Ok(Outcome::Derive(format!(
                        "its rewriting passed budget.maxUnion ({} branches)",
                        self.max_union
                    )));
                };
                PlanBranches::Factored {
                    branches,
                    _branches_held: branches_held,
                    hier,
                    _hier_held: hier_held,
                }
            } else {
                return Ok(Outcome::Derive(format!(
                    "its rewriting passed budget.maxUnion ({} branches)",
                    self.max_union
                )));
            }
        };
        if let PlanBranches::Factored { branches, hier, .. } = &plan {
            let start_factored = bgp.normalize_factored(to_factored(&q0));
            let expanded_in_place = branches.iter().any(|q| {
                q.atoms.iter().any(|a| match *a {
                    FAtom::C(c, _) => hier.class_values(c) != [c],
                    FAtom::R(p, _, _) => hier.fwd_values(p) != [p],
                    FAtom::InvR(..) => true,
                    FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
                })
            });
            if branches.len() == 1 && branches[0] == start_factored && !expanded_in_place {
                drop(plan);
                return Ok(Outcome::Unchanged);
            }
        }
        let iri = |s: u32| -> &str {
            if s >= base {
                extra[(s - base) as usize].as_str()
            } else {
                tbox.names[s as usize]
                    .as_deref()
                    .expect("a branch names no property of the normalization")
            }
        };
        // The branches share names for the query's variables and for blank nodes.
        let names_bytes = bgp.vars.iter().fold(0usize, |bytes, (term, _)| {
            let len = match term {
                TermPattern::Variable(v) => v.as_str().len(),
                _ => FRESH_NAME_BYTES,
            };
            bytes.saturating_add(size_of::<Variable>().saturating_add(len))
        });
        let mut names_held = crate::budget::Held::try_new(&self.budget, names_bytes)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut names = Vec::with_capacity(bgp.vars.len());
        let mut visible_len = 0;
        let mut visible_bytes = 0usize;
        for (x, _) in &bgp.vars {
            names.push(match x {
                TermPattern::Variable(v) => {
                    visible_len += 1;
                    visible_bytes =
                        visible_bytes.saturating_add(size_of::<Variable>() + v.as_str().len());
                    v.clone()
                }
                _ => self.fresh_var(),
            });
        }
        // the branches grouped by the variables they give a value: a branch that gives
        // every variable one answers as the stored and derived facts would, and one that
        // leaves some to unnamed individuals answers only where no branch that names more
        // of them gives the same values to the ones it names.
        // `groups_held` is declared before `groups` so temporary rendered branches drop
        // before their credit returns.
        let mut groups_held = crate::budget::Held::new(&self.budget);
        let mut groups: Vec<(Vec<u32>, Vec<Rendered>)> = Vec::new();
        // each triple pattern is read in the default graph and each named input graph
        let graphs = self.graphs.clone();
        let graph_factor = 1 + graphs.len();
        let tp = |t: T, rw: &mut Self| -> TermPattern {
            match t {
                T::Const(c) => match &bgp.consts[c as usize] {
                    Term::NamedNode(n) => TermPattern::NamedNode(n.clone()),
                    Term::Literal(l) => TermPattern::Literal(l.clone()),
                    other => unreachable!("a constant of a pattern: {other}"),
                },
                T::Free => TermPattern::Variable(rw.fresh_var()),
                T::Var(v) => TermPattern::Variable(names[v as usize].clone()),
            }
        };
        let push_group = |groups: &mut Vec<(Vec<u32>, Vec<Rendered>)>,
                          groups_held: &mut crate::budget::Held,
                          set: Vec<u32>,
                          b: Rendered|
         -> Result<()> {
            match groups.iter_mut().find(|(s, _)| *s == set) {
                Some((_, g)) => {
                    let key_bytes = set.capacity() * size_of::<u32>();
                    drop(set);
                    groups_held.shrink(key_bytes);
                    reserve_group_slot(g, groups_held)?;
                    g.push(b);
                }
                None => {
                    reserve_group_slot(groups, groups_held)?;
                    groups_held
                        .try_grow(size_of::<Rendered>())
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    groups.push((set, vec![b]));
                }
            }
            Ok(())
        };
        match &plan {
            PlanBranches::Flat { branches, .. } => {
                for q in branches {
                    (self.stop)()?;
                    let est_bytes =
                        estimate_rendered_bytes(q, &bgp.consts, &names, |s| iri(s).len())
                            .saturating_mul(graph_factor);
                    groups_held
                        .try_grow(est_bytes)
                        .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                    let mut patterns = Vec::with_capacity(q.atoms.len());
                    let (mut tops, mut filters) = (Vec::new(), Vec::new());
                    for a in &q.atoms {
                        patterns.push(match *a {
                            Atom::C(c, x) => TriplePattern {
                                subject: tp(x, self),
                                predicate: NamedNodePattern::NamedNode(
                                    oxrdf::vocab::rdf::TYPE.into(),
                                ),
                                object: TermPattern::NamedNode(NamedNode::new_unchecked(iri(c))),
                            },
                            Atom::R(p, s, o) => TriplePattern {
                                subject: tp(s, self),
                                predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(
                                    iri(p),
                                )),
                                object: tp(o, self),
                            },
                            // a value of the property, in the datatype
                            Atom::Rd(p, s, d) => {
                                let v = self.fresh_var();
                                filters.push(datatype_filter(&v, iri(d)));
                                TriplePattern {
                                    subject: tp(s, self),
                                    predicate: NamedNodePattern::NamedNode(
                                        NamedNode::new_unchecked(iri(p)),
                                    ),
                                    object: TermPattern::Variable(v),
                                }
                            }
                            // an individual of the stored facts; normalization leaves no
                            // other individual atom in a branch
                            Atom::Top(T::Var(v)) => {
                                let x = names[v as usize].clone();
                                tops.push(individuals(&x, &graphs, || self.fresh_var()));
                                continue;
                            }
                            Atom::Top(_) => continue,
                        });
                    }
                    let mut binds: Vec<(u32, Expression)> = Vec::with_capacity(q.binds.len());
                    for &(v, t) in &q.binds {
                        let expression = match t {
                            T::Const(c) => match &bgp.consts[c as usize] {
                                Term::NamedNode(n) => Expression::NamedNode(n.clone()),
                                Term::Literal(l) => Expression::Literal(l.clone()),
                                other => unreachable!("a constant of a pattern: {other}"),
                            },
                            T::Var(w) => Expression::Variable(names[w as usize].clone()),
                            T::Free => continue,
                        };
                        binds.push((v, expression));
                    }
                    let set = bound_vars_sorted(q);
                    let bind_names = binds
                        .iter()
                        .map(|(v, _)| names[*v as usize].as_str().len())
                        .sum();
                    let b = Rendered {
                        patterns,
                        values: Vec::new(),
                        binds,
                        bind_names,
                        extra: tops,
                        filters,
                    };
                    push_group(&mut groups, &mut groups_held, set, b)?;
                }
            }
            PlanBranches::Factored { branches, hier, .. } => {
                enum AtomChoice<'h> {
                    Class(&'h [u32]),
                    ConstPred(u32),
                    ValuesPred(Vec<u32>),
                }
                let mut rendered_count = 0usize;
                for q in branches {
                    (self.stop)()?;
                    // Keep built-in ARQ/Sparkles and registered extension property function
                    // IRIs as constant predicates so the planner recognizes them as calls.
                    let mut has_pf_in_values = false;
                    let mut pf_checks = 0usize;
                    'pf_scan: for a in &q.atoms {
                        let vals = match *a {
                            FAtom::R(p, ..) => hier.fwd_values(p),
                            FAtom::InvR(p, ..) => hier.inv_values(p),
                            FAtom::C(..) => continue,
                            FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
                        };
                        if vals.len() <= 1 {
                            continue;
                        }
                        for &s in vals {
                            pf_checks += 1;
                            if pf_checks.is_multiple_of(256) {
                                (self.stop)()?;
                            }
                            if self.is_property_function(iri(s)) {
                                has_pf_in_values = true;
                                break 'pf_scan;
                            }
                        }
                    }
                    if !has_pf_in_values {
                        rendered_count = rendered_count.saturating_add(1);
                        if rendered_count > self.max_union {
                            drop(groups);
                            drop(groups_held);
                            drop(plan);
                            return Ok(Outcome::Derive(format!(
                                "its rewriting passed budget.maxUnion ({} branches)",
                                self.max_union
                            )));
                        }
                        let est_bytes =
                            estimate_factored_rendered_bytes(q, hier, &bgp.consts, &names, |s| {
                                iri(s).len()
                            })
                            .saturating_mul(graph_factor);
                        groups_held
                            .try_grow(est_bytes)
                            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                        let mut patterns = Vec::with_capacity(q.atoms.len());
                        let mut values: Vec<(Variable, Vec<NamedNode>)> = Vec::new();
                        for a in &q.atoms {
                            patterns.push(match *a {
                                FAtom::C(c, x) => {
                                    let vals = hier.class_values(c);
                                    let object = if vals.len() > 1 {
                                        let var = self.fresh_var();
                                        let nodes = vals
                                            .iter()
                                            .map(|&s| NamedNode::new_unchecked(iri(s)))
                                            .collect();
                                        values.push((var.clone(), nodes));
                                        TermPattern::Variable(var)
                                    } else {
                                        TermPattern::NamedNode(NamedNode::new_unchecked(iri(
                                            vals[0]
                                        )))
                                    };
                                    TriplePattern {
                                        subject: tp(x, self),
                                        predicate: NamedNodePattern::NamedNode(
                                            oxrdf::vocab::rdf::TYPE.into(),
                                        ),
                                        object,
                                    }
                                }
                                FAtom::R(p, s, o) => {
                                    let vals = hier.fwd_values(p);
                                    let predicate = if vals.len() > 1 {
                                        let var = self.fresh_var();
                                        let nodes = vals
                                            .iter()
                                            .map(|&sym| NamedNode::new_unchecked(iri(sym)))
                                            .collect();
                                        values.push((var.clone(), nodes));
                                        NamedNodePattern::Variable(var)
                                    } else {
                                        NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri(
                                            vals[0],
                                        )))
                                    };
                                    TriplePattern {
                                        subject: tp(s, self),
                                        predicate,
                                        object: tp(o, self),
                                    }
                                }
                                FAtom::InvR(p, s, o) => {
                                    let vals = hier.inv_values(p);
                                    let predicate = if vals.len() > 1 {
                                        let var = self.fresh_var();
                                        let nodes = vals
                                            .iter()
                                            .map(|&sym| NamedNode::new_unchecked(iri(sym)))
                                            .collect();
                                        values.push((var.clone(), nodes));
                                        NamedNodePattern::Variable(var)
                                    } else {
                                        NamedNodePattern::NamedNode(NamedNode::new_unchecked(iri(
                                            vals[0],
                                        )))
                                    };
                                    TriplePattern {
                                        subject: tp(s, self),
                                        predicate,
                                        object: tp(o, self),
                                    }
                                }
                                FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
                            });
                        }
                        let mut binds: Vec<(u32, Expression)> = Vec::with_capacity(q.binds.len());
                        for &(v, t) in &q.binds {
                            let expression = match t {
                                T::Const(c) => match &bgp.consts[c as usize] {
                                    Term::NamedNode(n) => Expression::NamedNode(n.clone()),
                                    Term::Literal(l) => Expression::Literal(l.clone()),
                                    other => unreachable!("a constant of a pattern: {other}"),
                                },
                                T::Var(w) => Expression::Variable(names[w as usize].clone()),
                                T::Free => continue,
                            };
                            binds.push((v, expression));
                        }
                        let set = bound_vars_sorted_factored(q);
                        let bind_names = binds
                            .iter()
                            .map(|(v, _)| names[*v as usize].as_str().len())
                            .sum();
                        let b = Rendered {
                            patterns,
                            values,
                            binds,
                            bind_names,
                            extra: Vec::new(),
                            filters: Vec::new(),
                        };
                        push_group(&mut groups, &mut groups_held, set, b)?;
                        continue;
                    }
                    // Partition property-function IRIs out of VALUES lists into constant-
                    // predicate alternatives while keeping non-call subproperties factored.
                    let mut choices_charged = 0usize;
                    let mut choices: Vec<Vec<AtomChoice<'_>>> = Vec::new();
                    let mut split_total = 1usize;
                    for &a in &q.atoms {
                        let mut atom_choices: Vec<AtomChoice<'_>> = Vec::new();
                        match a {
                            FAtom::C(c, _) => {
                                admit_vec_push(
                                    &mut atom_choices,
                                    AtomChoice::Class(hier.class_values(c)),
                                    &mut groups_held,
                                    &mut choices_charged,
                                )?;
                            }
                            FAtom::R(p, ..) | FAtom::InvR(p, ..) => {
                                let vals = match a {
                                    FAtom::R(..) => hier.fwd_values(p),
                                    FAtom::InvR(..) => hier.inv_values(p),
                                    _ => unreachable!(),
                                };
                                let mut normal: Vec<u32> = Vec::new();
                                for (idx, &sym) in vals.iter().enumerate() {
                                    if idx.is_multiple_of(256) {
                                        (self.stop)()?;
                                    }
                                    if self.is_property_function(iri(sym)) {
                                        admit_vec_push(
                                            &mut atom_choices,
                                            AtomChoice::ConstPred(sym),
                                            &mut groups_held,
                                            &mut choices_charged,
                                        )?;
                                    } else {
                                        admit_vec_push(
                                            &mut normal,
                                            sym,
                                            &mut groups_held,
                                            &mut choices_charged,
                                        )?;
                                    }
                                }
                                if normal.len() == 1 {
                                    let only = normal[0];
                                    let cap_bytes =
                                        normal.capacity().saturating_mul(size_of::<u32>());
                                    drop(normal);
                                    let rel = cap_bytes.min(choices_charged);
                                    groups_held.shrink(rel);
                                    choices_charged = choices_charged.saturating_sub(rel);
                                    admit_vec_push(
                                        &mut atom_choices,
                                        AtomChoice::ConstPred(only),
                                        &mut groups_held,
                                        &mut choices_charged,
                                    )?;
                                } else if normal.len() > 1 {
                                    admit_vec_push(
                                        &mut atom_choices,
                                        AtomChoice::ValuesPred(normal),
                                        &mut groups_held,
                                        &mut choices_charged,
                                    )?;
                                }
                            }
                            FAtom::AuxR(..) => unreachable!("aux atoms dropped"),
                        }
                        split_total = split_total.saturating_mul(atom_choices.len());
                        admit_vec_push(
                            &mut choices,
                            atom_choices,
                            &mut groups_held,
                            &mut choices_charged,
                        )?;
                    }
                    rendered_count = rendered_count.saturating_add(split_total);
                    if rendered_count > self.max_union {
                        drop(choices);
                        groups_held.shrink(choices_charged);
                        drop(groups);
                        drop(groups_held);
                        drop(plan);
                        return Ok(Outcome::Derive(format!(
                            "its rewriting passed budget.maxUnion ({} branches)",
                            self.max_union
                        )));
                    }
                    let mut odo = vec![0usize; choices.len()];
                    loop {
                        (self.stop)()?;
                        // Estimate exact heap for this combination before allocating patterns/fresh vars.
                        let est_bytes = {
                            let term_len = |t: T| -> usize {
                                match t {
                                    T::Const(c) => match &bgp.consts[c as usize] {
                                        Term::NamedNode(n) => n.as_str().len(),
                                        Term::Literal(l) => {
                                            l.value().len()
                                                + l.datatype().as_str().len()
                                                + l.language().map_or(0, str::len)
                                        }
                                        _ => 64,
                                    },
                                    T::Free => FRESH_NAME_BYTES,
                                    T::Var(v) => names[v as usize].as_str().len(),
                                }
                            };
                            let pattern_slot = size_of::<TriplePattern>().max(3 * 48);
                            let binding_slot = size_of::<(u32, Expression)>().max(128);
                            let value_slot = size_of::<NamedNode>().max(48);
                            let value_table_overhead = size_of::<(Variable, Vec<NamedNode>)>()
                                .saturating_add(FRESH_NAME_BYTES)
                                .saturating_add(64);
                            let rdf_type_len = oxrdf::vocab::rdf::TYPE.as_str().len();
                            let mut pat_bytes = 0usize;
                            let mut val_bytes = 0usize;
                            for (k, &a) in q.atoms.iter().enumerate() {
                                match (a, &choices[k][odo[k]]) {
                                    (FAtom::C(_, x), AtomChoice::Class(vals)) => {
                                        let obj_len = if vals.len() > 1 {
                                            val_bytes =
                                                val_bytes.saturating_add(value_table_overhead);
                                            for &sym in *vals {
                                                val_bytes = val_bytes.saturating_add(
                                                    iri(sym).len().saturating_add(value_slot),
                                                );
                                            }
                                            FRESH_NAME_BYTES
                                        } else {
                                            iri(vals[0]).len()
                                        };
                                        pat_bytes = pat_bytes.saturating_add(
                                            term_len(x)
                                                .saturating_add(rdf_type_len)
                                                .saturating_add(obj_len)
                                                .saturating_add(pattern_slot),
                                        );
                                    }
                                    (
                                        FAtom::R(_, s, o) | FAtom::InvR(_, s, o),
                                        AtomChoice::ConstPred(sym),
                                    ) => {
                                        pat_bytes = pat_bytes.saturating_add(
                                            term_len(s)
                                                .saturating_add(iri(*sym).len())
                                                .saturating_add(term_len(o))
                                                .saturating_add(pattern_slot),
                                        );
                                    }
                                    (
                                        FAtom::R(_, s, o) | FAtom::InvR(_, s, o),
                                        AtomChoice::ValuesPred(syms),
                                    ) => {
                                        val_bytes = val_bytes.saturating_add(value_table_overhead);
                                        for &sym in syms {
                                            val_bytes = val_bytes.saturating_add(
                                                iri(sym).len().saturating_add(value_slot),
                                            );
                                        }
                                        pat_bytes = pat_bytes.saturating_add(
                                            term_len(s)
                                                .saturating_add(FRESH_NAME_BYTES)
                                                .saturating_add(term_len(o))
                                                .saturating_add(pattern_slot),
                                        );
                                    }
                                    _ => unreachable!("matched atom choice"),
                                }
                            }
                            let mut bind_bytes = 0usize;
                            let mut bind_name_bytes = 0usize;
                            for &(v, t) in &q.binds {
                                bind_bytes = bind_bytes.saturating_add(binding_slot);
                                if t != T::Free {
                                    bind_bytes = bind_bytes.saturating_add(term_len(t));
                                    bind_name_bytes = bind_name_bytes
                                        .saturating_add(names[v as usize].as_str().len());
                                }
                            }
                            let set_bytes = q
                                .atoms
                                .len()
                                .saturating_mul(2)
                                .saturating_add(q.binds.len())
                                .saturating_mul(size_of::<u32>());
                            pat_bytes
                                .saturating_add(val_bytes)
                                .saturating_add(bind_bytes)
                                .saturating_add(bind_name_bytes)
                                .saturating_add(set_bytes)
                        };
                        groups_held
                            .try_grow(est_bytes)
                            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
                        let mut patterns = Vec::with_capacity(q.atoms.len());
                        let mut values: Vec<(Variable, Vec<NamedNode>)> = Vec::new();
                        for (k, &a) in q.atoms.iter().enumerate() {
                            patterns.push(match (a, &choices[k][odo[k]]) {
                                (FAtom::C(_, x), AtomChoice::Class(vals)) => {
                                    let object = if vals.len() > 1 {
                                        let var = self.fresh_var();
                                        let nodes = vals
                                            .iter()
                                            .map(|&s| NamedNode::new_unchecked(iri(s)))
                                            .collect();
                                        values.push((var.clone(), nodes));
                                        TermPattern::Variable(var)
                                    } else {
                                        TermPattern::NamedNode(NamedNode::new_unchecked(iri(
                                            vals[0]
                                        )))
                                    };
                                    TriplePattern {
                                        subject: tp(x, self),
                                        predicate: NamedNodePattern::NamedNode(
                                            oxrdf::vocab::rdf::TYPE.into(),
                                        ),
                                        object,
                                    }
                                }
                                (
                                    FAtom::R(_, s, o) | FAtom::InvR(_, s, o),
                                    AtomChoice::ConstPred(sym),
                                ) => TriplePattern {
                                    subject: tp(s, self),
                                    predicate: NamedNodePattern::NamedNode(
                                        NamedNode::new_unchecked(iri(*sym)),
                                    ),
                                    object: tp(o, self),
                                },
                                (
                                    FAtom::R(_, s, o) | FAtom::InvR(_, s, o),
                                    AtomChoice::ValuesPred(syms),
                                ) => {
                                    let var = self.fresh_var();
                                    let nodes = syms
                                        .iter()
                                        .map(|&sym| NamedNode::new_unchecked(iri(sym)))
                                        .collect();
                                    values.push((var.clone(), nodes));
                                    TriplePattern {
                                        subject: tp(s, self),
                                        predicate: NamedNodePattern::Variable(var),
                                        object: tp(o, self),
                                    }
                                }
                                _ => unreachable!("matched atom choice"),
                            });
                        }
                        let mut binds: Vec<(u32, Expression)> = Vec::with_capacity(q.binds.len());
                        for &(v, t) in &q.binds {
                            let expression = match t {
                                T::Const(c) => match &bgp.consts[c as usize] {
                                    Term::NamedNode(n) => Expression::NamedNode(n.clone()),
                                    Term::Literal(l) => Expression::Literal(l.clone()),
                                    other => unreachable!("a constant of a pattern: {other}"),
                                },
                                T::Var(w) => Expression::Variable(names[w as usize].clone()),
                                T::Free => continue,
                            };
                            binds.push((v, expression));
                        }
                        let set = bound_vars_sorted_factored(q);
                        let bind_names = binds
                            .iter()
                            .map(|(v, _)| names[*v as usize].as_str().len())
                            .sum();
                        let b = Rendered {
                            patterns,
                            values,
                            binds,
                            bind_names,
                            extra: Vec::new(),
                            filters: Vec::new(),
                        };
                        push_group(&mut groups, &mut groups_held, set, b)?;
                        // Advance odometer across atom choices.
                        let mut pos = odo.len();
                        while pos > 0 {
                            pos -= 1;
                            odo[pos] += 1;
                            if odo[pos] < choices[pos].len() {
                                break;
                            }
                            odo[pos] = 0;
                            if pos == 0 {
                                pos = usize::MAX;
                                break;
                            }
                        }
                        if odo.is_empty() || pos == usize::MAX {
                            break;
                        }
                    }
                    drop(choices);
                    groups_held.shrink(choices_charged);
                }
            }
        }
        let n: usize = groups.iter().map(|(_, g)| g.len()).sum();
        drop(plan);
        // a branch: its triple patterns read in the default graph and the named input
        // graphs, the individuals of its individual atoms, its `VALUES` tables, its datatype
        // filters and a `LET` for each variable unification gave a value
        let render = |b: &Rendered| -> GraphPattern {
            let mut gp = read_in(b.patterns.clone(), &graphs);
            for e in &b.extra {
                gp = if matches!(&gp, GraphPattern::Bgp { patterns } if patterns.is_empty()) {
                    e.clone()
                } else {
                    GraphPattern::Join {
                        left: Box::new(gp),
                        right: Box::new(e.clone()),
                    }
                };
            }
            for (var, vals) in &b.values {
                gp = GraphPattern::Join {
                    left: Box::new(gp),
                    right: Box::new(GraphPattern::Values {
                        variables: vec![var.clone()],
                        bindings: vals
                            .iter()
                            .map(|n| vec![Some(GroundTerm::NamedNode(n.clone()))])
                            .collect(),
                    }),
                };
            }
            for f in &b.filters {
                gp = GraphPattern::Filter {
                    expr: f.clone(),
                    inner: Box::new(gp),
                };
            }
            // `LET` rather than `BIND`: where the variable already has a value, from the
            // row of an enclosing `EXISTS` or `LATERAL`, the branch holds only when the
            // value is the same, and elsewhere it gives the variable its value
            for (v, e) in &b.binds {
                gp = GraphPattern::Assign {
                    inner: Box::new(gp),
                    variable: names[*v as usize].clone(),
                    expression: e.clone(),
                };
            }
            gp
        };
        let union_of = |ps: Vec<GraphPattern>| {
            ps.into_iter().reduce(|l, r| GraphPattern::Union {
                left: Box::new(l),
                right: Box::new(r),
            })
        };
        // the algebra the wider groups repeat is bounded like the branches: past
        // `budget.maxUnion` branch copies the pattern falls back, and each copy is charged
        let mut copies = 0usize;
        for (set, _) in &groups {
            for (s, g) in &groups {
                if s.len() > set.len() && set.iter().all(|v| s.contains(v)) {
                    copies += g.len();
                }
            }
        }
        if copies > self.max_union {
            return Ok(Outcome::Derive(format!(
                "the rows it leaves to unnamed individuals need {copies} copies of its \
                 branches, past budget.maxUnion ({})",
                self.max_union
            )));
        }
        // Admit both the first emitted copy of every branch and every wider-group
        // anti-join copy while `groups_held` stays charged for the overlapping temporary
        // `Rendered` state. A copy reads each triple pattern in every input graph.
        let mut bytes = 0usize;
        for (set, group) in &groups {
            bytes = bytes.saturating_add(group.iter().map(Rendered::bytes).sum::<usize>());
            for (s, g) in &groups {
                if s.len() > set.len() && set.iter().all(|v| s.contains(v)) {
                    bytes = bytes.saturating_add(g.iter().map(Rendered::bytes).sum::<usize>());
                }
            }
        }
        self.emitted_held
            .try_grow(bytes.saturating_mul(graph_factor))
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        let mut parts = Vec::with_capacity(groups.len());
        for (set, group) in &groups {
            (self.stop)()?;
            let own = union_of(group.iter().map(render).collect()).expect("a group has a branch");
            // the groups that name every variable of this one and more
            let wider_branches: Vec<&Rendered> = groups
                .iter()
                .filter(|(s, _)| s.len() > set.len() && set.iter().all(|v| s.contains(v)))
                .flat_map(|(_, g)| g.iter())
                .collect();
            let per_row = !wider_branches.is_empty() && self.per_row_check(group, &wider_branches);
            let wider: Vec<GraphPattern> = wider_branches.into_iter().map(render).collect();
            parts.push(match union_of(wider) {
                None => own,
                // few rows probe the wider branches one by one, with the values of the
                // row substituted in them
                Some(w) if per_row => GraphPattern::Filter {
                    expr: Expression::Not(Box::new(Expression::Exists(Box::new(w)))),
                    inner: Box::new(own),
                },
                // one anti-join against the values the wider groups give this group's
                // variables, each once: a row is kept only where no wider row has the
                // same values, and a row that names nothing is dropped whenever a wider
                // group has any row, since it shares no variable with them
                Some(w) => GraphPattern::AntiJoin {
                    left: Box::new(own),
                    right: Box::new(GraphPattern::Distinct {
                        inner: Box::new(GraphPattern::Project {
                            inner: Box::new(w),
                            variables: set.iter().map(|&v| names[v as usize].clone()).collect(),
                        }),
                    }),
                },
            });
        }
        drop(groups);
        drop(groups_held);
        let union = union_of(parts).expect("the rewriting keeps the query it starts from");
        self.emitted_held
            .try_merge(&mut names_held)
            .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
        drop(names_held);
        // each solution of the pattern's variables and blank nodes once, as matching the
        // stored and derived facts gives it, with the blank nodes then left out
        let mut gp = GraphPattern::Distinct {
            inner: Box::new(GraphPattern::Project {
                inner: Box::new(union),
                variables: names,
            }),
        };
        if visible_len < bgp.vars.len() {
            self.emitted_held
                .try_grow(visible_bytes)
                .map_err(|e| crate::query::memory_error(e, "the OWL 2 QL rewriting"))?;
            let mut visible = Vec::with_capacity(visible_len);
            visible.extend(bgp.vars.iter().filter_map(|(term, _)| match term {
                TermPattern::Variable(v) => Some(v.clone()),
                _ => None,
            }));
            gp = GraphPattern::Project {
                inner: Box::new(gp),
                variables: visible,
            };
        }
        let mut counters = serde_json::Map::new();
        counters.insert("patterns".into(), patterns.len().into());
        counters.insert("branches".into(), n.into());
        self.nodes.push(PlanInfo {
            operator: "Rewrite".into(),
            description: format!(
                "OWL 2 QL rewriting of {} pattern{} into {n} branch{}",
                patterns.len(),
                if patterns.len() == 1 { "" } else { "s" },
                if n == 1 { "" } else { "es" }
            ),
            time_ms: t0.elapsed().as_secs_f64() * 1000.0,
            actual_rows: -1,
            counters: Some(counters),
            ..Default::default()
        });
        Ok(Outcome::Rewritten(gp))
    }

    fn pattern(&mut self, gp: &GraphPattern, needed: &Needed) -> Result<GraphPattern> {
        use GraphPattern as G;
        let b = |x: GraphPattern| Box::new(x);
        Ok(match gp {
            G::Bgp { patterns } if patterns.is_empty() => gp.clone(),
            G::Bgp { patterns } => match self.bgp(patterns, needed)? {
                Outcome::Unchanged => gp.clone(),
                Outcome::Rewritten(r) => r,
                Outcome::Derive(why) => {
                    self.nodes.push(PlanInfo {
                        operator: "Rewrite".into(),
                        description: format!(
                            "not rewritten: {why}; the owl-rl demand program derives it"
                        ),
                        actual_rows: -1,
                        ..Default::default()
                    });
                    self.warnings.push(format!(
                        "a basic graph pattern was not rewritten under OWL 2 QL, since {why}, \
                         so the owl-rl demand program over the OWL 2 QL axioms answered it, \
                         which may miss answers that need unnamed individuals"
                    ));
                    self.derive.push(patterns.clone());
                    gp.clone()
                }
            },
            // a property path is derived by the owl-rl demand program
            G::Path { .. } => {
                if !self.path_warned {
                    self.path_warned = true;
                    self.warnings.push(
                        "a property path is not rewritten under OWL 2 QL, so the owl-rl \
                         demand program over the OWL 2 QL axioms answered it, which may miss \
                         answers that need unnamed individuals"
                            .into(),
                    );
                }
                gp.clone()
            }
            G::Values { .. } => gp.clone(),
            // the graph names of the input graphs are the rewriting's own, which the
            // planner reads past the query's dataset
            G::Graph {
                name: NamedNodePattern::NamedNode(n),
                ..
            } if n
                .as_str()
                .starts_with(sparkles_core::sparql::reasoning::INPUT_GRAPH_PREFIX) =>
            {
                return Err(sparkles_core::Error::invalid(format!(
                    "the graph name <{}> starts with {}, which OWL 2 QL rewriting reserves \
                     for the named input graphs it reads",
                    n.as_str(),
                    sparkles_core::sparql::reasoning::INPUT_GRAPH_PREFIX
                )));
            }
            // the facts of named graphs and of remote services are read as stored, as
            // query-time reasoning reads them
            G::Graph { .. } | G::Service { .. } => gp.clone(),
            // the variables two sides share are read by the join of their rows
            G::Join { left, right } => {
                let shared = in_scope(left).intersection(&in_scope(right));
                let n = needed.with(&shared);
                G::Join {
                    left: b(self.pattern(left, &n)?),
                    right: b(self.pattern(right, &n)?),
                }
            }
            // the right side reads the values of the left side's variables that are free in
            // it, and not those a subquery of it keeps to itself
            G::Lateral { left, right } => {
                let mut used = FxHashSet::default();
                mentioned_pattern(right, &mut used);
                let shared = in_scope(left).intersection(&Needed::of(used));
                let n = needed.with(&shared);
                G::Lateral {
                    left: b(self.pattern(left, &n)?),
                    right: b(self.pattern(right, &n.with(&in_scope(left)))?),
                }
            }
            G::Union { left, right } => G::Union {
                left: b(self.pattern(left, needed)?),
                right: b(self.pattern(right, needed)?),
            },
            // the right side of a difference gives no row, so only the variables it shares
            // with the left side are read of it
            G::Minus { left, right }
            | G::SemiJoin { left, right }
            | G::AntiJoin { left, right } => {
                let shared = in_scope(left).intersection(&in_scope(right));
                let l = b(self.pattern(left, &needed.with(&shared))?);
                let r = b(self.pattern(right, &shared)?);
                match gp {
                    G::Minus { .. } => G::Minus { left: l, right: r },
                    G::SemiJoin { .. } => G::SemiJoin { left: l, right: r },
                    _ => G::AntiJoin { left: l, right: r },
                }
            }
            G::LeftJoin {
                left,
                right,
                expression,
            } => {
                let (ls, rs) = (in_scope(left), in_scope(right));
                let mut used = FxHashSet::default();
                if let Some(e) = expression {
                    mentioned_expr(e, &mut used);
                }
                let n = needed.with(&ls.intersection(&rs)).with(&Needed::of(used));
                let e = match expression {
                    Some(e) => Some(self.expr(e, &needed.with(&ls).with(&rs))?),
                    None => None,
                };
                G::LeftJoin {
                    left: b(self.pattern(left, &n)?),
                    right: b(self.pattern(right, &n)?),
                    expression: e,
                }
            }
            G::Filter { expr, inner } => {
                let n = needed.with(&mentioned(expr));
                G::Filter {
                    expr: self.expr(expr, &needed.with(&in_scope(inner)))?,
                    inner: b(self.pattern(inner, &n)?),
                }
            }
            G::Extend {
                inner,
                variable,
                expression,
            } => {
                let n = needed.with(&mentioned(expression));
                G::Extend {
                    inner: b(self.pattern(inner, &n)?),
                    variable: variable.clone(),
                    expression: self.expr(expression, &needed.with(&in_scope(inner)))?,
                }
            }
            G::Assign {
                inner,
                variable,
                expression,
            } => {
                let n = needed.with(&mentioned(expression));
                G::Assign {
                    inner: b(self.pattern(inner, &n)?),
                    variable: variable.clone(),
                    expression: self.expr(expression, &needed.with(&in_scope(inner)))?,
                }
            }
            G::Unfold {
                inner,
                expression,
                variable,
                second,
            } => {
                let n = needed.with(&mentioned(expression));
                G::Unfold {
                    inner: b(self.pattern(inner, &n)?),
                    expression: self.expr(expression, &needed.with(&in_scope(inner)))?,
                    variable: variable.clone(),
                    second: second.clone(),
                }
            }
            G::OrderBy { inner, expression } => {
                let mut used = FxHashSet::default();
                for o in expression {
                    let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                    mentioned_expr(e, &mut used);
                }
                let n = needed.with(&Needed::of(used));
                let ne = needed.with(&in_scope(inner));
                G::OrderBy {
                    inner: b(self.pattern(inner, &n)?),
                    expression: expression
                        .iter()
                        .map(|o| {
                            Ok(match o {
                                OrderExpression::Asc(e) => OrderExpression::Asc(self.expr(e, &ne)?),
                                OrderExpression::Desc(e) => {
                                    OrderExpression::Desc(self.expr(e, &ne)?)
                                }
                            })
                        })
                        .collect::<Result<_>>()?,
                }
            }
            // a projection's other variables are out of scope above it
            G::Project { inner, variables } => G::Project {
                inner: b(self.pattern(inner, &needed.project(variables))?),
                variables: variables.clone(),
            },
            G::Distinct { inner } => G::Distinct {
                inner: b(self.pattern(inner, needed)?),
            },
            G::Reduced { inner } => G::Reduced {
                inner: b(self.pattern(inner, needed)?),
            },
            G::Slice {
                inner,
                start,
                length,
            } => G::Slice {
                inner: b(self.pattern(inner, needed)?),
                start: *start,
                length: *length,
            },
            // a group reads its keys and the variables of its aggregates, and `COUNT(*)`
            // counts the solutions of every variable
            G::Group {
                inner,
                variables,
                aggregates,
            } => {
                let mut used: FxHashSet<String> =
                    variables.iter().map(|v| v.as_str().to_owned()).collect();
                let mut all = false;
                for (_, a) in aggregates {
                    match a {
                        AggregateExpression::CountSolutions { .. } => all = true,
                        AggregateExpression::FunctionCall { expr, .. } => {
                            mentioned_expr(expr, &mut used)
                        }
                        AggregateExpression::Fold {
                            expr, value, order, ..
                        } => {
                            mentioned_expr(expr, &mut used);
                            if let Some(v) = value {
                                mentioned_expr(v, &mut used);
                            }
                            for o in order {
                                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                                mentioned_expr(e, &mut used);
                            }
                        }
                    }
                }
                let n = if all {
                    Needed::everything()
                } else {
                    Needed::of(used)
                };
                let ne = in_scope(inner);
                G::Group {
                    inner: b(self.pattern(inner, &n)?),
                    variables: variables.clone(),
                    aggregates: aggregates
                        .iter()
                        .map(|(v, a)| {
                            Ok((
                                v.clone(),
                                match a {
                                    AggregateExpression::CountSolutions { .. } => a.clone(),
                                    AggregateExpression::FunctionCall {
                                        name,
                                        expr,
                                        distinct,
                                    } => AggregateExpression::FunctionCall {
                                        name: name.clone(),
                                        expr: self.expr(expr, &ne)?,
                                        distinct: *distinct,
                                    },
                                    AggregateExpression::Fold { .. } => {
                                        let mut fold = a.clone();
                                        if let AggregateExpression::Fold { expr, value, .. } =
                                            &mut fold
                                        {
                                            *expr = self.expr(expr, &ne)?;
                                            if let Some(v) = value {
                                                *v = self.expr(v, &ne)?;
                                            }
                                        }
                                        fold
                                    }
                                },
                            ))
                        })
                        .collect::<Result<_>>()?,
                }
            }
        })
    }

    /// The expression with the patterns of its `EXISTS` rewritten. A pattern of `EXISTS`
    /// reads the values the row gives the variables in `needed`, so they are
    /// distinguished in it.
    fn expr(&mut self, e: &Expression, needed: &Needed) -> Result<Expression> {
        use Expression as E;
        let b = |x: Expression| Box::new(x);
        Ok(match e {
            E::Exists(p) => E::Exists(Box::new(self.pattern(p, needed)?)),
            E::Or(x, y) => E::Or(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::And(x, y) => E::And(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::Equal(x, y) => E::Equal(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::SameTerm(x, y) => E::SameTerm(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::Greater(x, y) => E::Greater(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::GreaterOrEqual(x, y) => {
                E::GreaterOrEqual(b(self.expr(x, needed)?), b(self.expr(y, needed)?))
            }
            E::Less(x, y) => E::Less(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::LessOrEqual(x, y) => {
                E::LessOrEqual(b(self.expr(x, needed)?), b(self.expr(y, needed)?))
            }
            E::Add(x, y) => E::Add(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::Subtract(x, y) => E::Subtract(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::Multiply(x, y) => E::Multiply(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::Divide(x, y) => E::Divide(b(self.expr(x, needed)?), b(self.expr(y, needed)?)),
            E::In(x, l) => E::In(
                b(self.expr(x, needed)?),
                l.iter()
                    .map(|y| self.expr(y, needed))
                    .collect::<Result<_>>()?,
            ),
            E::UnaryPlus(x) => E::UnaryPlus(b(self.expr(x, needed)?)),
            E::UnaryMinus(x) => E::UnaryMinus(b(self.expr(x, needed)?)),
            E::Not(x) => E::Not(b(self.expr(x, needed)?)),
            E::If(x, y, z) => E::If(
                b(self.expr(x, needed)?),
                b(self.expr(y, needed)?),
                b(self.expr(z, needed)?),
            ),
            E::Coalesce(l) => E::Coalesce(
                l.iter()
                    .map(|y| self.expr(y, needed))
                    .collect::<Result<_>>()?,
            ),
            E::FunctionCall(f, l) => E::FunctionCall(
                f.clone(),
                l.iter()
                    .map(|y| self.expr(y, needed))
                    .collect::<Result<_>>()?,
            ),
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => e.clone(),
        })
    }
}

/// The variables whose values the context of a pattern reads, which are distinguished in
/// its basic graph patterns (decision 2 of F17's OWL 2 QL rewriting): those a projection
/// above it keeps, a filter, a binding, an ordering or a group reads, a join shares with
/// its other side, or, under `COUNT(*)`, every variable.
#[derive(Clone, Debug, Default)]
struct Needed {
    all: bool,
    vars: FxHashSet<String>,
}

impl Needed {
    fn of(vars: FxHashSet<String>) -> Needed {
        Needed { all: false, vars }
    }

    fn everything() -> Needed {
        Needed {
            all: true,
            vars: FxHashSet::default(),
        }
    }

    fn has(&self, v: &str) -> bool {
        self.all || self.vars.contains(v)
    }

    /// These variables and those of `other`.
    fn with(&self, other: &Needed) -> Needed {
        if self.all || other.all {
            return Needed::everything();
        }
        let mut vars = self.vars.clone();
        vars.extend(other.vars.iter().cloned());
        Needed::of(vars)
    }

    /// The variables of both.
    fn intersection(&self, other: &Needed) -> Needed {
        match (self.all, other.all) {
            (true, _) => other.clone(),
            (_, true) => self.clone(),
            _ => Needed::of(self.vars.intersection(&other.vars).cloned().collect()),
        }
    }

    /// Below a projection on `variables`: the others are other variables there.
    fn project(&self, variables: &[Variable]) -> Needed {
        Needed::of(
            variables
                .iter()
                .filter(|v| self.has(v.as_str()))
                .map(|v| v.as_str().to_owned())
                .collect(),
        )
    }
}

/// The variables a pattern can bind, in scope above it.
fn in_scope(gp: &GraphPattern) -> Needed {
    let mut vars = FxHashSet::default();
    gp.on_in_scope_variable(|v| {
        vars.insert(v.as_str().to_owned());
    });
    Needed::of(vars)
}

/// The variables an expression reads, with those of the patterns of its `EXISTS`.
fn mentioned(e: &Expression) -> Needed {
    let mut vars = FxHashSet::default();
    mentioned_expr(e, &mut vars);
    Needed::of(vars)
}

fn mentioned_expr(e: &Expression, out: &mut FxHashSet<String>) {
    use Expression as E;
    match e {
        E::Variable(v) | E::Bound(v) => {
            out.insert(v.as_str().to_owned());
        }
        E::Exists(p) => mentioned_pattern(p, out),
        E::Or(x, y)
        | E::And(x, y)
        | E::Equal(x, y)
        | E::SameTerm(x, y)
        | E::Greater(x, y)
        | E::GreaterOrEqual(x, y)
        | E::Less(x, y)
        | E::LessOrEqual(x, y)
        | E::Add(x, y)
        | E::Subtract(x, y)
        | E::Multiply(x, y)
        | E::Divide(x, y) => {
            mentioned_expr(x, out);
            mentioned_expr(y, out);
        }
        E::In(x, l) => {
            mentioned_expr(x, out);
            l.iter().for_each(|y| mentioned_expr(y, out));
        }
        E::UnaryPlus(x) | E::UnaryMinus(x) | E::Not(x) => mentioned_expr(x, out),
        E::If(x, y, z) => {
            mentioned_expr(x, out);
            mentioned_expr(y, out);
            mentioned_expr(z, out);
        }
        E::Coalesce(l) | E::FunctionCall(_, l) => l.iter().for_each(|y| mentioned_expr(y, out)),
        E::NamedNode(_) | E::Literal(_) => {}
    }
}

/// Every variable a pattern names that a row around it can give a value: its variables,
/// in scope or not, which errs towards distinguished, except those of a subquery that
/// its projection or its grouping leaves out, which no outer row reaches (the right side
/// of `LATERAL` and the pattern of `EXISTS` read only their free variables).
fn mentioned_pattern(gp: &GraphPattern, out: &mut FxHashSet<String>) {
    use GraphPattern as G;
    let term = |t: &TermPattern, out: &mut FxHashSet<String>| {
        if let TermPattern::Variable(v) = t {
            out.insert(v.as_str().to_owned());
        }
    };
    let add = |v: &Variable, out: &mut FxHashSet<String>| {
        out.insert(v.as_str().to_owned());
    };
    match gp {
        G::Bgp { patterns } => {
            for t in patterns {
                term(&t.subject, out);
                term(&t.object, out);
                if let NamedNodePattern::Variable(v) = &t.predicate {
                    add(v, out);
                }
            }
        }
        G::Path {
            subject, object, ..
        } => {
            term(subject, out);
            term(object, out);
        }
        G::Join { left, right }
        | G::Lateral { left, right }
        | G::Union { left, right }
        | G::Minus { left, right }
        | G::SemiJoin { left, right }
        | G::AntiJoin { left, right } => {
            mentioned_pattern(left, out);
            mentioned_pattern(right, out);
        }
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            mentioned_pattern(left, out);
            mentioned_pattern(right, out);
            if let Some(e) = expression {
                mentioned_expr(e, out);
            }
        }
        G::Filter { expr, inner } => {
            mentioned_expr(expr, out);
            mentioned_pattern(inner, out);
        }
        G::Graph { name, inner } | G::Service { name, inner, .. } => {
            if let NamedNodePattern::Variable(v) = name {
                add(v, out);
            }
            mentioned_pattern(inner, out);
        }
        G::Extend {
            inner,
            variable,
            expression,
        }
        | G::Assign {
            inner,
            variable,
            expression,
        } => {
            add(variable, out);
            mentioned_expr(expression, out);
            mentioned_pattern(inner, out);
        }
        G::Unfold {
            inner,
            expression,
            variable,
            second,
        } => {
            add(variable, out);
            if let Some(w) = second {
                add(w, out);
            }
            mentioned_expr(expression, out);
            mentioned_pattern(inner, out);
        }
        G::Values { variables, .. } => variables.iter().for_each(|v| add(v, out)),
        G::OrderBy { inner, expression } => {
            for o in expression {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                mentioned_expr(e, out);
            }
            mentioned_pattern(inner, out);
        }
        // a subquery's other variables are its own
        G::Project { variables, .. } => variables.iter().for_each(|v| add(v, out)),
        G::Distinct { inner } | G::Reduced { inner } | G::Slice { inner, .. } => {
            mentioned_pattern(inner, out)
        }
        G::Group {
            variables,
            aggregates,
            ..
        } => {
            // a group gives its keys and its aggregates, and the variables it groups are
            // its own
            variables.iter().for_each(|v| add(v, out));
            for (v, _) in aggregates {
                add(v, out);
            }
        }
    }
}

/// `query` rewritten under `tbox`, with at most `max_union` branches per basic graph
/// pattern. A pattern that no inclusion changes stays as it is, and the result's
/// `derive` lists the patterns left for the `owl-rl` demand program. `None` for a
/// DESCRIBE, which query-time reasoning refuses before it rewrites.
pub fn rewrite_query(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    max_union: usize,
    max_memory: Option<u64>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<Rewritten>> {
    rewrite_query_with_parent(query, bound, tbox, max_union, max_memory, None, stop)
}

/// [`rewrite_query`], reserving from `memory_parent` during construction. The returned
/// algebra is caller-owned. Use [`rewrite_query_guarded_with_parent`] to keep its credit.
pub fn rewrite_query_with_parent(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    max_union: usize,
    max_memory: Option<u64>,
    memory_parent: Option<crate::ParentHandle>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<Rewritten>> {
    Ok(rewrite_query_guarded_with_parent(
        query,
        bound,
        tbox,
        max_union,
        max_memory,
        memory_parent,
        stop,
    )?
    .map(GuardedRewritten::into_rewritten))
}

/// [`rewrite_query_with_parent`], returning the rewritten query paired with its memory
/// guard so emitted algebra stays charged until the caller drops it.
pub fn rewrite_query_guarded_with_parent(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    max_union: usize,
    max_memory: Option<u64>,
    memory_parent: Option<crate::ParentHandle>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<GuardedRewritten>> {
    let budget = crate::budget::Budget::with_parent(
        max_memory.map(|m| m.min(usize::MAX as u64) as usize),
        memory_parent,
    );
    rewrite_query_in_budget(query, bound, tbox, max_union, &budget, stop)
}

/// [`rewrite_query`], sharing an existing `budget` (so an active [`ChargedTbox`] and the
/// rewriting buffers charge the same local and parent limits concurrently).
pub(crate) fn rewrite_query_in_budget(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    max_union: usize,
    budget: &Arc<crate::budget::Budget>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<GuardedRewritten>> {
    rewrite_query_in_budget_with_extensions(
        query,
        bound,
        tbox,
        &[],
        max_union,
        budget,
        None,
        None,
        stop,
    )
}

/// [`rewrite_query`] with the named input graphs `graphs`, whose stored facts each
/// rewritten triple pattern reads beside the query's default graph, as demand derivation
/// reads the input graphs.
pub fn rewrite_query_reading(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    graphs: &[NamedNode],
    max_union: usize,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<Rewritten>> {
    let budget = crate::budget::Budget::with_parent(None, None);
    Ok(rewrite_query_in_budget_with_extensions(
        query, bound, tbox, graphs, max_union, &budget, None, None, stop,
    )?
    .map(GuardedRewritten::into_rewritten))
}

/// [`rewrite_query_in_budget`], also supplying the named input graphs the rewritten
/// patterns read, any registered extension registry, so application property functions
/// remain constant predicates outside `VALUES` tables, and the snapshot whose statistics
/// choose how the rows left to unnamed individuals are checked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rewrite_query_in_budget_with_extensions(
    query: &Query,
    bound: &[(String, Term)],
    tbox: &Tbox,
    graphs: &[NamedNode],
    max_union: usize,
    budget: &Arc<crate::budget::Budget>,
    extensions: Option<&sparkles_core::sparql::extensions::ExtensionRegistry>,
    snap: Option<&Snapshot>,
    stop: &dyn Fn() -> Result<()>,
) -> Result<Option<GuardedRewritten>> {
    use std::fmt;
    use std::mem::size_of;

    #[derive(Default)]
    struct SyntaxSize {
        text: usize,
        lists: usize,
        unbound: usize,
    }
    impl fmt::Write for SyntaxSize {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.text = self.text.checked_add(text.len()).ok_or(fmt::Error)?;
            self.lists += text.bytes().filter(|&b| b == b'(').count();
            self.unbound += usize::from(text == "UNDEF ");
            Ok(())
        }
    }

    if matches!(query, Query::Describe { .. }) {
        return Ok(None);
    }
    stop()?;
    let overflow = |_| sparkles_core::Error::invalid("OWL 2 QL algebra size overflow");
    let memory_error = |e| crate::query::memory_error(e, "the OWL 2 QL rewriting");
    let mut syntax = SyntaxSize::default();
    query.fmt_sse(&mut syntax).map_err(overflow)?;
    let mut sparql = SyntaxSize::default();
    fmt::write(&mut sparql, format_args!("{query}")).map_err(overflow)?;
    // Each SSE list accounts for the algebra node or container it describes. SPARQL
    // also prints VALUES cells whose unbound slots are absent from SSE.
    let algebra_bytes = syntax
        .text
        .saturating_add(syntax.lists.saturating_mul(2 * size_of::<GraphPattern>()))
        .saturating_add(
            sparql
                .unbound
                .saturating_mul(size_of::<Option<spargebra::term::GroundTerm>>()),
        )
        .saturating_add(512);
    let emitted_held = crate::budget::Held::try_new(budget, algebra_bytes).map_err(memory_error)?;
    let binding_bytes = bound.iter().fold(0usize, |bytes, (name, term)| {
        bytes
            .saturating_add(96 + name.len() * 2)
            .saturating_add(sparkles_core::explain::term_bytes(term))
    });
    let mut names_held =
        crate::budget::Held::try_new(budget, binding_bytes).map_err(memory_error)?;
    // the names of the query, which generated variables do not take
    let mut counts = {
        let _text_held = crate::budget::Held::try_new(budget, syntax.text).map_err(memory_error)?;
        let mut sse = String::with_capacity(syntax.text);
        query
            .fmt_sse_without_ask_projection(&mut sse)
            .map_err(overflow)?;
        let mut counts = FxHashMap::default();
        count_names(&sse, &mut counts, &mut names_held)?;
        counts
    };
    // Initial bindings make their variables visible outside their patterns.
    for (name, _) in bound {
        count_name(&format!("?{name}"), &mut counts, &mut names_held)?;
    }
    let mut rw = Rewriter {
        tbox,
        max_union,
        stop,
        extensions,
        bound: bound.iter().cloned().collect(),
        counts,
        graphs: graphs.to_vec(),
        fresh: 0,
        path_warned: false,
        derive: Vec::new(),
        nodes: Vec::new(),
        warnings: tbox.warnings(),
        emitted_held,
        snap,
        budget: budget.clone(),
    };
    // the variables the result reads: those a SELECT projects, which its projection
    // names, none of an ASK, and those of a CONSTRUCT template
    let rewrite = |p: &GraphPattern, needed: Needed, rw: &mut Rewriter| rw.pattern(p, &needed);
    let query = match query {
        Query::Select {
            dataset,
            pattern,
            base_iri,
        } => Query::Select {
            dataset: dataset.clone(),
            pattern: rewrite(pattern, Needed::everything(), &mut rw)?,
            base_iri: base_iri.clone(),
        },
        Query::Ask {
            dataset,
            pattern,
            base_iri,
        } => Query::Ask {
            dataset: dataset.clone(),
            pattern: rewrite(pattern, Needed::default(), &mut rw)?,
            base_iri: base_iri.clone(),
        },
        Query::Construct {
            template,
            graph_templates,
            dataset,
            pattern,
            base_iri,
        } => {
            let mut used = FxHashSet::default();
            let mut term = |t: &TermPattern| {
                if let TermPattern::Variable(v) = t {
                    used.insert(v.as_str().to_owned());
                }
            };
            for t in template
                .iter()
                .chain(graph_templates.iter().flat_map(|g| &g.triples))
            {
                term(&t.subject);
                term(&t.object);
                if let NamedNodePattern::Variable(v) = &t.predicate {
                    term(&TermPattern::Variable(v.clone()));
                }
            }
            for g in graph_templates {
                term(&g.name);
            }
            Query::Construct {
                template: template.clone(),
                graph_templates: graph_templates.clone(),
                dataset: dataset.clone(),
                pattern: rewrite(pattern, Needed::of(used), &mut rw)?,
                base_iri: base_iri.clone(),
            }
        }
        // query-time reasoning refuses DESCRIBE before it rewrites
        Query::Describe { .. } => return Ok(None),
    };
    let memory_guard = (rw.emitted_held.bytes() > 0)
        .then(|| Arc::new(rw.emitted_held) as Arc<dyn std::any::Any + Send + Sync>);
    Ok(Some(GuardedRewritten::with_guard(
        Rewritten {
            query,
            derive: rw.derive,
            nodes: rw.nodes,
            warnings: rw.warnings,
            inputs: rw.graphs,
        },
        memory_guard,
    )))
}

#[cfg(test)]
mod tests;
