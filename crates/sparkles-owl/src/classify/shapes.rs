//! Bounds for an ontology with a literal, a datatype or a pattern that the datatype
//! checker does not read.
//!
//! The checker leaves out an axiom with a literal of a datatype outside the OWL 2
//! datatype map, with a datatype that is neither in the map nor defined, or with a
//! `pattern` facet. Let `O` be the ontology and `S` its axioms with such a construct.
//! The module rewrites the axioms of `S` in two ways, leaves every other axiom as it
//! is, and classifies both ontologies in full.
//!
//! *The readings.* A datatype that is neither in the map nor defined is a set of data
//! values that no axiom fixes, as the Direct Semantics §2.1 reads it. A literal of a
//! datatype outside the map has no value in the Direct Semantics, and the module reads
//! it in the weakest way that gives it one: it denotes some data value, and two such
//! literals with the same lexical form and datatype denote the same value.
//!
//! *The lower bound.* Every axiom of `L` is entailed by `O`. Where a larger range makes
//! an axiom weaker, an undefined datatype and an enumeration with such a literal become
//! `rdfs:Literal`, and a restriction with a pattern loses the pattern. Where a smaller
//! range makes it weaker, an undefined datatype becomes the empty range, an enumeration
//! loses such a literal, and a restriction with a pattern becomes one string that the
//! pattern matches or the empty range. An assertion of such a literal becomes the
//! assertion that the individual has some value, and a negative one is left out.
//!
//! *The upper bound.* Every axiom of `O` holds in every model of `U` once the model
//! reads each undefined datatype and each such literal as `U` does. `U` reads an
//! undefined datatype as `rdfs:Literal` when the lower bound widened one of its
//! occurrences and as the empty range otherwise, and each such literal as one literal of
//! the map, the same in every axiom. A restriction with a pattern is rewritten as in the
//! lower bound with the directions exchanged.
//!
//! *The sandwich.* Every subsumption between named classes, every named type and the
//! inconsistency of `L` hold in `O`, and those of `O` hold in `U`. When the complete
//! runs of both give the same taxonomy and the same types, that answer is the answer of
//! `O`. An inconsistent `L` shows that `O` is inconsistent. Many ontologies give `L`
//! and `U` the same axioms, as one whose undefined datatypes are only property ranges,
//! and then one run settles the answer. The call declines when a run leaves an axiom
//! out, when `U` is inconsistent beside a consistent `L`, or when the answers differ,
//! and the caller then classifies the ontology as it is and leaves those axioms out.
//!
//! *The runs.* The bounds run before the ontology's own run, so an ontology that they
//! settle is classified once or twice and holds one saturation at a time beside the
//! lower bound's. Each bound is an ontology of its own: its run takes the tiers, the
//! fallbacks and the Horn bounds that a run of those axioms takes.
use super::certified::{Session, admit, sort};
use super::*;
use crate::transform::Meter;
use AxiomKind as K;
use ClassExpression as C;
use DataRange as R;
use std::cell::Cell;
use std::collections::BTreeSet;

mod pattern;

/// The most nodes of one axiom's expressions that a scan or a rewrite visits.
const EXPR_NODES: usize = 4096;
/// The most entries that the scans and comparisons of one call read.
const ROW_WORK: usize = 1 << 26;
const PATTERN: &str = "http://www.w3.org/2001/XMLSchema#pattern";

fn thing() -> C {
    C::Class(Class::thing())
}

fn nothing() -> C {
    C::Class(Class::nothing())
}

fn any_value() -> R {
    R::Datatype(Datatype::literal())
}

fn no_value() -> R {
    R::ComplementOf(Box::new(any_value()))
}

fn is(c: &C, iri: &str) -> bool {
    matches!(c, C::Class(k) if k.as_str() == iri)
}

/// A literal of a datatype outside the OWL 2 datatype map, which has no value.
fn unvalued(l: &Literal) -> bool {
    l.language().is_none() && !crate::vocab::DATATYPE_MAP.contains(&l.datatype())
}

/// Whether `d` is a datatype of the map whose values are strings, which take the
/// `pattern` facet (OWL 2 Structural Specification §4.3 and §4.6).
fn takes_pattern(d: &Datatype) -> bool {
    d.as_str().strip_prefix(crate::vocab::XSD).is_some_and(|l| {
        matches!(
            l,
            "string" | "normalizedString" | "token" | "language" | "Name" | "NCName" | "NMTOKEN"
        )
    })
}

fn has_pattern(facets: &BTreeSet<FacetRestriction>) -> bool {
    facets.iter().any(|f| f.facet.as_str() == PATTERN)
}

/// The literal of the map that the upper bound reads `l` as. A datatype whose local
/// name is that of a datatype of the map, such as one written with a prefix that the
/// document does not declare, gives the literal of that datatype when the lexical form
/// is in its lexical space. Every other literal gives the string of its lexical form.
fn pick(l: &Literal) -> Literal {
    let local = l
        .datatype()
        .rsplit(['#', '/', ':'])
        .next()
        .unwrap_or_default();
    if !local.is_empty() {
        for name in crate::vocab::DATATYPE_MAP {
            let fits = name
                .rsplit('#')
                .next()
                .is_some_and(|n| n == local && !name.ends_with("XMLLiteral"));
            if fits && crate::datatypes::lexical(name, l.value()) == Some(true) {
                return Literal::typed(l.value(), name);
            }
        }
    }
    Literal::simple(l.value())
}

/// The datatypes of the ontology with a definition.
type Defined<'a> = FxHashSet<&'a str>;

/// Whether an axiom holds a construct that the bounds rewrite. Without the defined
/// datatypes every datatype outside the map counts, which the first scan uses to find
/// that an ontology has no such construct before the call allocates.
struct Scan<'a> {
    defined: Option<&'a Defined<'a>>,
    left: usize,
}

impl Scan<'_> {
    fn undefined(&self, d: &Datatype) -> bool {
        !crate::vocab::is_builtin_datatype(d.as_str())
            && self.defined.is_none_or(|s| !s.contains(d.as_str()))
    }

    fn step(&mut self) -> bool {
        match self.left.checked_sub(1) {
            Some(n) => {
                self.left = n;
                true
            }
            None => false,
        }
    }

    fn range(&mut self, r: &R) -> bool {
        if !self.step() {
            return false;
        }
        match r {
            R::Datatype(d) => self.undefined(d),
            R::IntersectionOf(rs) | R::UnionOf(rs) => rs.iter().any(|r| self.range(r)),
            R::ComplementOf(r) => self.range(r),
            R::OneOf(ls) => ls.iter().any(unvalued),
            R::DatatypeRestriction(d, fs) => self.undefined(d) || has_pattern(fs),
        }
    }

    fn filler(&mut self, r: &Option<R>) -> bool {
        r.as_ref().is_some_and(|r| self.range(r))
    }

    fn expr(&mut self, e: &C) -> bool {
        if !self.step() {
            return false;
        }
        match e {
            C::Class(_) | C::ObjectOneOf(_) | C::ObjectHasValue(..) | C::ObjectHasSelf(_) => false,
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().any(|c| self.expr(c)),
            C::ObjectComplementOf(c)
            | C::ObjectSomeValuesFrom(_, c)
            | C::ObjectAllValuesFrom(_, c) => self.expr(c),
            C::ObjectMinCardinality(_, _, f)
            | C::ObjectMaxCardinality(_, _, f)
            | C::ObjectExactCardinality(_, _, f) => f.as_ref().is_some_and(|c| self.expr(c)),
            C::DataSomeValuesFrom(_, r) | C::DataAllValuesFrom(_, r) => self.range(r),
            C::DataHasValue(_, l) => unvalued(l),
            C::DataMinCardinality(_, _, r)
            | C::DataMaxCardinality(_, _, r)
            | C::DataExactCardinality(_, _, r) => self.filler(r),
        }
    }

    fn axiom(&mut self, ax: &K) -> bool {
        match ax {
            K::SubClassOf(l, r) => self.expr(l) || self.expr(r),
            K::EquivalentClasses(cs) => cs.iter().any(|c| self.expr(c)),
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().any(|c| self.expr(c)),
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::ClassAssertion(c, _)
            | K::HasKey(c, ..) => self.expr(c),
            K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => self.range(r),
            K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
                unvalued(l)
            }
            _ => false,
        }
    }
}

/// One rewrite of an axiom: `upper` makes the axiom stronger and else weaker.
struct Rewrite<'a> {
    upper: bool,
    defined: &'a Defined<'a>,
    /// the undefined datatypes with an occurrence that the lower bound widened, which
    /// the lower bound collects and the upper bound reads
    wide: &'a mut BTreeSet<Datatype>,
    left: usize,
}

impl Rewrite<'_> {
    fn undefined(&self, d: &Datatype) -> bool {
        !crate::vocab::is_builtin_datatype(d.as_str()) && !self.defined.contains(d.as_str())
    }

    /// Notes that the lower bound read a literal of `iri` as some value.
    fn widen(&mut self, iri: &str) {
        if !self.upper && !crate::vocab::is_builtin_datatype(iri) && !self.defined.contains(iri) {
            self.wide.insert(Datatype::new(iri));
        }
    }

    /// A range for `r` that holds every value of `r` when `grow` is set and only values
    /// of `r` otherwise, under the reading of the bound. `None` for a range the rewrite
    /// does not cover or past its bound on nodes.
    fn range(&mut self, r: &R, grow: bool) -> Option<R> {
        self.left = self.left.checked_sub(1)?;
        Some(match r {
            R::Datatype(d) if self.undefined(d) => {
                if self.upper {
                    if self.wide.contains(d) {
                        any_value()
                    } else {
                        no_value()
                    }
                } else if grow {
                    self.wide.insert(d.clone());
                    any_value()
                } else {
                    no_value()
                }
            }
            R::Datatype(_) => r.clone(),
            R::IntersectionOf(rs) => R::IntersectionOf(
                rs.iter()
                    .map(|r| self.range(r, grow))
                    .collect::<Option<_>>()?,
            ),
            R::UnionOf(rs) => R::UnionOf(
                rs.iter()
                    .map(|r| self.range(r, grow))
                    .collect::<Option<_>>()?,
            ),
            R::ComplementOf(r) => R::ComplementOf(Box::new(self.range(r, !grow)?)),
            R::OneOf(ls) if ls.iter().any(unvalued) => {
                if self.upper {
                    R::OneOf(
                        ls.iter()
                            .map(|l| if unvalued(l) { pick(l) } else { l.clone() })
                            .collect(),
                    )
                } else {
                    for l in ls.iter().filter(|l| unvalued(l)) {
                        self.widen(l.datatype());
                    }
                    if grow {
                        any_value()
                    } else {
                        let kept: BTreeSet<Literal> =
                            ls.iter().filter(|l| !unvalued(l)).cloned().collect();
                        if kept.is_empty() {
                            no_value()
                        } else {
                            R::OneOf(kept)
                        }
                    }
                }
            }
            R::OneOf(_) => r.clone(),
            R::DatatypeRestriction(d, _) if self.undefined(d) => return None,
            R::DatatypeRestriction(d, fs) if has_pattern(fs) => {
                if !takes_pattern(d) {
                    return None;
                }
                let mut patterns = fs.iter().filter(|f| f.facet.as_str() == PATTERN);
                let first = patterns.next()?;
                let plain = |f: &FacetRestriction| {
                    f.value.language().is_none() && f.value.datatype() == crate::vocab::XSD_STRING
                };
                if !plain(first) || !patterns.all(plain) {
                    return None;
                }
                if grow {
                    let rest: BTreeSet<FacetRestriction> = fs
                        .iter()
                        .filter(|f| f.facet.as_str() != PATTERN)
                        .cloned()
                        .collect();
                    if rest.is_empty() {
                        R::Datatype(d.clone())
                    } else {
                        R::DatatypeRestriction(d.clone(), rest)
                    }
                } else if fs.len() == 1 && d.as_str() == crate::vocab::XSD_STRING {
                    match pattern::witness(first.value.value()) {
                        Some(w) => R::OneOf([Literal::simple(w)].into_iter().collect()),
                        None => no_value(),
                    }
                } else {
                    no_value()
                }
            }
            R::DatatypeRestriction(..) => r.clone(),
        })
    }

    fn data_filler(&mut self, r: &Option<R>, grow: bool) -> Option<Option<R>> {
        match r {
            None => Some(None),
            Some(r) => Some(Some(self.range(r, grow)?)),
        }
    }

    fn filler(&mut self, f: &Option<Box<C>>, pos: bool) -> Option<Option<Box<C>>> {
        match f {
            None => Some(None),
            Some(c) => Some(Some(Box::new(self.expr(c, pos)?))),
        }
    }

    /// An expression for `e` in a position of polarity `pos`, positive on the right of
    /// an inclusion: above `e` where a larger class makes the bound's axiom weaker or
    /// stronger as the bound wants, and below it otherwise.
    fn expr(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        // whether the bound wants a class above `e` here
        let big = pos != self.upper;
        Some(match e {
            C::Class(_) | C::ObjectOneOf(_) | C::ObjectHasValue(..) | C::ObjectHasSelf(_) => {
                e.clone()
            }
            C::ObjectIntersectionOf(cs) => C::ObjectIntersectionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectComplementOf(c) => C::ObjectComplementOf(Box::new(self.expr(c, !pos)?)),
            C::ObjectSomeValuesFrom(p, c) => {
                C::ObjectSomeValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectAllValuesFrom(p, c) => {
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectMinCardinality(n, p, f) => {
                C::ObjectMinCardinality(*n, p.clone(), self.filler(f, pos)?)
            }
            C::ObjectMaxCardinality(n, p, f) => {
                C::ObjectMaxCardinality(*n, p.clone(), self.filler(f, !pos)?)
            }
            C::ObjectExactCardinality(n, p, f) => {
                let least = self.filler(f, pos)?;
                let most = self.filler(f, !pos)?;
                if least == most {
                    C::ObjectExactCardinality(*n, p.clone(), least)
                } else {
                    C::ObjectIntersectionOf(
                        [
                            C::ObjectMinCardinality(*n, p.clone(), least),
                            C::ObjectMaxCardinality(*n, p.clone(), most),
                        ]
                        .into_iter()
                        .collect(),
                    )
                }
            }
            C::DataSomeValuesFrom(ps, r) => C::DataSomeValuesFrom(ps.clone(), self.range(r, big)?),
            C::DataAllValuesFrom(ps, r) => C::DataAllValuesFrom(ps.clone(), self.range(r, big)?),
            C::DataHasValue(p, l) if unvalued(l) => {
                if self.upper {
                    C::DataHasValue(p.clone(), pick(l))
                } else {
                    self.widen(l.datatype());
                    if big {
                        C::DataSomeValuesFrom(vec![p.clone()], any_value())
                    } else {
                        nothing()
                    }
                }
            }
            C::DataHasValue(..) => e.clone(),
            C::DataMinCardinality(n, p, r) => {
                C::DataMinCardinality(*n, p.clone(), self.data_filler(r, big)?)
            }
            C::DataMaxCardinality(n, p, r) => {
                C::DataMaxCardinality(*n, p.clone(), self.data_filler(r, !big)?)
            }
            C::DataExactCardinality(n, p, r) => {
                let least = self.data_filler(r, big)?;
                let most = self.data_filler(r, !big)?;
                if least == most {
                    C::DataExactCardinality(*n, p.clone(), least)
                } else {
                    C::ObjectIntersectionOf(
                        [
                            C::DataMinCardinality(*n, p.clone(), least),
                            C::DataMaxCardinality(*n, p.clone(), most),
                        ]
                        .into_iter()
                        .collect(),
                    )
                }
            }
        })
    }

    fn sub(&mut self, l: &C, r: &C, out: &mut Vec<K>) -> Option<()> {
        let l = self.expr(l, false)?;
        let r = self.expr(r, true)?;
        if !is(&l, crate::vocab::OWL_NOTHING) && !is(&r, crate::vocab::OWL_THING) {
            out.push(K::SubClassOf(l, r));
        }
        Some(())
    }

    /// The axioms that stand for `ax` in the bound, or `None` for an axiom the rewrite
    /// does not cover or whose expressions pass its bound.
    fn axiom(&mut self, ax: &K, out: &mut Vec<K>) -> Option<()> {
        match ax {
            K::SubClassOf(l, r) => self.sub(l, r, out)?,
            K::EquivalentClasses(cs) => {
                let mut above = Vec::with_capacity(cs.len());
                let mut below = Vec::with_capacity(cs.len());
                for c in cs {
                    above.push(self.expr(c, true)?);
                    below.push(self.expr(c, false)?);
                }
                if above == below {
                    // the bound reads each class one way on both sides
                    let same: BTreeSet<C> = above.into_iter().collect();
                    if same.len() >= 2 {
                        out.push(K::EquivalentClasses(same));
                    }
                } else {
                    // a cycle of inclusions, each from a class below to a class above
                    let next = above.iter().cycle().skip(1);
                    for (l, r) in below.iter().zip(next) {
                        if !is(l, crate::vocab::OWL_NOTHING) && !is(r, crate::vocab::OWL_THING) {
                            out.push(K::SubClassOf(l.clone(), r.clone()));
                        }
                    }
                }
            }
            K::DisjointClasses(cs) => {
                let mut kept = Vec::new();
                for c in cs.iter() {
                    let c = self.expr(c, false)?;
                    if !is(&c, crate::vocab::OWL_NOTHING) {
                        kept.push(c);
                    }
                }
                if kept.len() >= 2 {
                    out.push(K::DisjointClasses(kept.into_iter().collect()));
                }
            }
            K::DisjointUnion(a, cs) => {
                let a = C::Class(a.clone());
                let union = C::ObjectUnionOf(cs.iter().cloned().collect());
                self.sub(&a, &union, out)?;
                for c in cs.iter() {
                    self.sub(c, &a, out)?;
                }
                self.axiom(&K::DisjointClasses(cs.clone()), out)?;
            }
            K::ObjectPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyDomain(p.clone(), c));
                }
            }
            K::ObjectPropertyRange(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyRange(p.clone(), c));
                }
            }
            K::DataPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::DataPropertyDomain(p.clone(), c));
                }
            }
            K::ClassAssertion(c, i) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ClassAssertion(c, i.clone()));
                }
            }
            // a key over a larger class is the stronger axiom
            K::HasKey(c, ops, dps) => {
                out.push(K::HasKey(self.expr(c, false)?, ops.clone(), dps.clone()));
            }
            K::DataPropertyRange(p, r) => {
                let r = self.range(r, !self.upper)?;
                if r != any_value() {
                    out.push(K::DataPropertyRange(p.clone(), r));
                }
            }
            K::DataPropertyAssertion(p, a, l) if unvalued(l) => {
                if self.upper {
                    out.push(K::DataPropertyAssertion(p.clone(), a.clone(), pick(l)));
                } else {
                    self.widen(l.datatype());
                    out.push(K::ClassAssertion(
                        C::DataSomeValuesFrom(vec![p.clone()], any_value()),
                        a.clone(),
                    ));
                }
            }
            K::NegativeDataPropertyAssertion(p, a, l) if unvalued(l) => {
                if self.upper {
                    out.push(K::NegativeDataPropertyAssertion(
                        p.clone(),
                        a.clone(),
                        pick(l),
                    ));
                } else {
                    self.widen(l.datatype());
                }
            }
            _ => return None,
        }
        Some(())
    }
}

struct Scratch<'a> {
    meter: &'a Meter<'a>,
    limits: &'a Limits,
    work: Cell<usize>,
}

impl Scratch<'_> {
    /// Charges entries read, polls, and says whether the call is still within its bound.
    fn spend(&self, n: usize) -> Result<bool, Error> {
        let before = self.work.get();
        let now = before.saturating_add(n);
        self.work.set(now);
        if before / RANGE_POLL_STEP != now / RANGE_POLL_STEP {
            poll(self.limits)?;
        }
        Ok(now <= ROW_WORK)
    }

    fn grow(&self, bytes: usize) -> Result<(), Error> {
        admit(self.meter.grow(bytes), self.limits)
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> Result<(), Error> {
        admit(self.meter.push(v, x), self.limits)
    }
}

/// Bytes that the meter holds for a saturation, given back when the saturation drops.
struct Held<'m> {
    meter: &'m Meter<'m>,
    bytes: usize,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.meter.free(self.bytes);
    }
}

/// The saturation of a bound's complete run, whose state the meter holds while it lives.
struct Live<'m> {
    sat: Saturation,
    held: Held<'m>,
}

/// A complete run of a bound: its saturation, whether it is consistent, its taxonomy and
/// statistics, and the bytes that were live beside it.
type Ran<'m> = (Live<'m>, bool, Taxonomy, Stats, usize);

/// The named types of a run as pairs of an individual and a node of `tax`, sorted.
/// `None` for a run that names an individual or a class the call does not hold, and past
/// the work bound.
fn types(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mut pairs = Vec::new();
    let mut failed: Option<Error> = None;
    let mut declined = false;
    let visited = sat.visit_realization(&mut |ind, classes| {
        let Ok(i) = names.binary_search_by(|n| n.as_str().cmp(ind)) else {
            declined = true;
            return false;
        };
        for c in classes {
            let Some(n) = tax.node_of_iri(c) else {
                declined = true;
                return false;
            };
            match s.spend(1) {
                Ok(true) => {}
                Ok(false) => {
                    declined = true;
                    return false;
                }
                Err(e) => {
                    failed = Some(e);
                    return false;
                }
            }
            if let Err(e) = s.push(&mut pairs, (i as u64) << 32 | n as u64) {
                failed = Some(e);
                return false;
            }
        }
        true
    });
    if let Some(e) = failed {
        return Err(e);
    }
    if declined || visited != Some(Some(true)) {
        return Ok(None);
    }
    sort(&mut pairs, s.limits)?;
    pairs.dedup();
    Ok(Some(pairs))
}

/// Whether two taxonomies hold the same nodes with the same parents. A taxonomy orders
/// its nodes by their classes, so two that agree have their nodes at the same places.
/// `None` past the work bound.
fn same_taxonomy(a: &Taxonomy, b: &Taxonomy, s: &Scratch<'_>) -> Result<Option<bool>, Error> {
    let (na, nb) = (a.nodes(), b.nodes());
    if na.len() != nb.len() {
        return Ok(Some(false));
    }
    let mut pa: Vec<usize> = Vec::new();
    let mut pb: Vec<usize> = Vec::new();
    for (x, y) in na.iter().zip(nb) {
        if !s.spend(1 + x.classes.len() + x.parents.len())? {
            return Ok(None);
        }
        if x.classes != y.classes || x.parents.len() != y.parents.len() {
            return Ok(Some(false));
        }
        if x.parents != y.parents {
            pa.clear();
            pb.clear();
            for &p in &x.parents {
                s.push(&mut pa, p)?;
            }
            for &p in &y.parents {
                s.push(&mut pb, p)?;
            }
            pa.sort_unstable();
            pb.sort_unstable();
            if pa != pb {
                return Ok(Some(false));
            }
        }
    }
    s.meter.free(vec_bytes(&pa) + vec_bytes(&pb));
    Ok(Some(true))
}

/// What a call spent, for the statistics of the run that keeps or drops its answer.
#[derive(Default)]
pub(super) struct Effort {
    /// the complete runs of bounds that the call started
    pub(super) runs: usize,
}

/// Whether some axiom of `rows` may hold a construct that the bounds rewrite, read
/// without allocating.
pub(super) fn applies(rows: &[&K], limits: &Limits) -> Result<bool, Error> {
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(limits)?;
        }
        let mut scan = Scan {
            defined: None,
            left: EXPR_NODES,
        };
        if scan.axiom(ax) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Classifies `rows` in full from the bounds of the module, or declines. On an answer
/// the saturation holds the state of the lower bound's run, as it would after a run on
/// those axioms, and what it held before stays live beside the call until then.
///
/// Each bound is classified as an ontology of its own, with every fallback and bound
/// that a run of it takes, in a saturation that tries no bound of this module again.
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held, limits)?;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let beside = |meter: &Meter<'_>| {
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark())
    };

    let mut defined: Defined<'_> = FxHashSet::default();
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(limits)?;
        }
        if let K::DatatypeDefinition(d, _) = ax {
            s.grow(2 * size_of::<(&str, u64)>())?;
            defined.insert(d.as_str());
        }
    }

    // the axioms that both bounds keep, those they rewrite, and the names of the latter
    let mut base: Vec<&K> = Vec::new();
    let mut triggers: Vec<&K> = Vec::new();
    let mut classes: Vec<&Class> = Vec::new();
    let mut individuals: Vec<&NamedIndividual> = Vec::new();
    let mut mentioned: Vec<&NamedIndividual> = Vec::new();
    for &ax in rows {
        if !s.spend(1)? {
            return Ok(None);
        }
        if !logical(ax) {
            continue;
        }
        let mut scan = Scan {
            defined: Some(&defined),
            left: EXPR_NODES,
        };
        let shaped = scan.axiom(ax);
        if !s.spend(EXPR_NODES - scan.left)? {
            return Ok(None);
        }
        let mut ours = true;
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::Class(c) => {
                    if c.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    if shaped {
                        s.push(&mut classes, c)?;
                    }
                }
                EntityRef::NamedIndividual(n) => {
                    if n.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    s.push(&mut individuals, n)?;
                    if shaped {
                        s.push(&mut mentioned, n)?;
                    }
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if !ours {
            return Ok(None);
        }
        if shaped {
            s.push(&mut triggers, ax)?;
        } else {
            s.push(&mut base, ax)?;
        }
    }
    if triggers.is_empty() {
        return Ok(None);
    }
    for v in [&mut individuals, &mut mentioned] {
        sort(v, limits)?;
        v.dedup();
    }
    sort(&mut classes, limits)?;
    classes.dedup();
    // both bounds keep the names of the axioms they rewrite, so that their taxonomies
    // and realizations range over the classes and individuals of the ontology
    let mut names: Vec<K> = Vec::new();
    for &c in &classes {
        s.grow(c.as_str().len())?;
        s.push(&mut names, K::Declaration(Entity::Class(c.clone())))?;
    }
    for &n in &mentioned {
        s.grow(n.as_str().len())?;
        s.push(
            &mut names,
            K::ClassAssertion(thing(), Individual::Named(n.clone())),
        )?;
    }
    drop((classes, mentioned));
    for k in &names {
        s.push(&mut base, k)?;
    }

    // the lower bound first, since the upper bound reads the datatypes it widened
    let mut wide: BTreeSet<Datatype> = BTreeSet::new();
    let mut lower: Vec<K> = Vec::new();
    let mut upper: Vec<K> = Vec::new();
    let mut made: Vec<K> = Vec::new();
    for up in [false, true] {
        let mut widened = 0;
        for &ax in &triggers {
            if !s.spend(1)? {
                return Ok(None);
            }
            let mut rw = Rewrite {
                upper: up,
                defined: &defined,
                wide: &mut wide,
                left: EXPR_NODES,
            };
            made.clear();
            let covered = rw.axiom(ax, &mut made).is_some();
            if !s.spend(EXPR_NODES - rw.left)? || !covered {
                return Ok(None);
            }
            // the names of the datatypes that the rewrite noted
            for d in wide.iter().skip(widened) {
                s.grow(d.as_str().len() + 4 * size_of::<usize>())?;
            }
            widened = wide.len();
            for k in made.drain(..) {
                s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
                s.push(if up { &mut upper } else { &mut lower }, k)?;
            }
        }
    }
    drop(made);
    for v in [&mut lower, &mut upper] {
        sort(v, limits)?;
        v.dedup();
    }
    let exact = lower == upper;

    let run = |owned: &[K], runs: &mut usize| -> Result<Option<Ran<'_>>, Error> {
        let len = base.len() + owned.len();
        let bytes = len * size_of::<&K>();
        s.grow(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let mut refs: Vec<&K> = Vec::with_capacity(len);
        refs.extend(base.iter().copied());
        refs.extend(owned.iter());
        let with = beside(&meter);
        *runs += 1;
        let mut fresh = Saturation::new();
        fresh.no_shapes = true;
        // the run draws first on what the pool admitted for the call so far
        let credit = session.admitted.load(Ordering::Relaxed);
        let ran = fresh.run_with(
            &refs,
            None,
            session.held.saturating_add(with),
            credit,
            limits,
            true,
        );
        if limits.charge.is_some() {
            session
                .admitted
                .fetch_max(fresh.last_paid, Ordering::Relaxed);
        }
        session
            .peak
            .set(session.peak.get().max(fresh.accepted_peak));
        // only a run that left no axiom out gives the bound's answer
        let answer = match ran {
            Ok((ok, Some(tax), stats))
                if fresh.excluded.is_empty()
                    && fresh.partial.is_none()
                    && !fresh.rooted_declined =>
            {
                session.peak.set(session.peak.get().max(stats.peak_memory));
                Some((fresh, ok, tax, stats))
            }
            Ok(_) | Err(Error::Incomplete(_) | Error::Memory { .. }) => None,
            Err(e) => return Err(e),
        };
        drop(refs);
        meter.free(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>());
        let Some((fresh, ok, tax, stats)) = answer else {
            return Ok(None);
        };
        // The run counts what it keeps above the bytes it was given, the session's and
        // `with`, and its taxonomy within that. The rest is the saturation's state.
        debug_assert!(stats.memory >= session.held.saturating_add(with));
        let state = stats
            .memory
            .saturating_sub(session.held.saturating_add(with))
            .saturating_sub(stats.taxonomy_memory)
            .saturating_add(size_of::<Saturation>());
        s.grow(state)?;
        let held = Held {
            meter: s.meter,
            bytes: state,
        };
        Ok(Some((Live { sat: fresh, held }, ok, tax, stats, with)))
    };
    let finish = |sat: &mut Saturation,
                  live: Live<'_>,
                  consistent: bool,
                  tax: Taxonomy,
                  mut stats: Stats,
                  with: usize|
     -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        // the meter holds the answer's saturation, and its taxonomy is live beside it
        let live_bytes = beside(&meter).saturating_add(tax.estimated_bytes());
        let mut outside = session.outside(rows, live_bytes)?;
        outside.taken = outside.horn + outside.disjunctive;
        stats.outside_el = outside;
        stats.tier = outside.tier();
        stats.memory = stats.memory.saturating_sub(with);
        stats.peak_memory = session.peak.get();
        stats.added = rows.len();
        stats.removed = 0;
        stats.index += start
            .elapsed()
            .saturating_sub(stats.index + stats.saturation + stats.marking + stats.taxonomy);
        let Live {
            sat: mut answer,
            held,
        } = live;
        answer.query_cache_parent = sat.query_cache_parent.clone();
        answer.distinct_axioms = sat.distinct_axioms;
        answer.incremental_intent = sat.incremental_intent;
        answer.no_shapes = sat.no_shapes;
        answer.projected = true;
        *sat = answer;
        drop(held);
        Ok(Some((consistent, tax, stats)))
    };

    let Some((low, consistent, low_tax, low_stats, low_with)) = run(&lower, &mut effort.runs)?
    else {
        return Ok(None);
    };
    if !consistent || exact {
        // an inconsistent lower bound has no model, so the ontology has none, and a
        // lower bound with the axioms of the upper bound is the ontology's own answer
        return finish(sat, low, consistent, low_tax, low_stats, low_with);
    }
    s.grow(low_tax.estimated_bytes())?;
    let Some(low_types) = types(&low.sat, &low_tax, &individuals, &s)? else {
        return Ok(None);
    };
    let Some((up, true, up_tax, _, _)) = run(&upper, &mut effort.runs)? else {
        return Ok(None);
    };
    s.grow(up_tax.estimated_bytes())?;
    if same_taxonomy(&low_tax, &up_tax, &s)? != Some(true) {
        return Ok(None);
    }
    let Some(up_types) = types(&up.sat, &up_tax, &individuals, &s)? else {
        return Ok(None);
    };
    if low_types != up_types {
        return Ok(None);
    }
    meter.free(up_tax.estimated_bytes() + vec_bytes(&up_types) + vec_bytes(&low_types));
    drop((up, up_tax, up_types, low_types));
    meter.free(low_tax.estimated_bytes());
    finish(sat, low, true, low_tax, low_stats, low_with)
}

#[cfg(test)]
mod tests;
