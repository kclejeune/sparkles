//! Bounded model checker and differential soundness harness for `sparkles-owl` across
//! OWL 2 Tiers A (EL), B/H (Horn-SHIQ), and C/D (Disjunctive / Counting / Rooted SHOIQ/SROIQ).
//!
//! Verifies four core invariants against an exact finite-domain OWL 2 Direct Semantics
//! countermodel oracle:
//! 1. **Soundness (no false entailments):** Every claimed inconsistency, unsatisfiable class,
//!    subsumption, `describe` relation, and `realization` instance holds in all finite models
//!    (checked under default, `Eager`, `el_only`, and partial/budgeted runs).
//! 2. **Monotonicity under axiom addition:** Adding axioms never retracts a previously proven
//!    entailment (unless the ontology becomes inconsistent, in which case inconsistency is
//!    reported).
//! 3. **Partial-answer & budget contracts:** Early stops via deterministic cancellation polls,
//!    memory caps / `charge` refusals, expired deadlines, and `dl_work` / `dl_attempt_work` /
//!    `dl_attempt_width` budgets report explicit incomplete/partial status, never falsely claim
//!    consistency or completeness, and emit only sound entailments.
//! 4. **Incremental vs full consistency:** Incremental `Classifier` and `Saturation` runs match
//!    fresh full classification across add/remove edit sequences and tier transitions.

use sparkles_owl::classify::{
    Changes, Classification, Classifier, Consistency, Error, Expansion, Limits, Saturation, Tier,
    logical,
};
use sparkles_owl::model::*;
use sparkles_owl::ofn;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const EX: &str = "http://ex.org/";
const MAX_DOMAIN: usize = 5;

fn cls(name: &str) -> Class {
    Class::new(format!("{EX}{name}"))
}

fn ce(name: &str) -> ClassExpression {
    cls(name).into()
}

fn prop(name: &str) -> ObjectProperty {
    ObjectProperty::new(format!("{EX}{name}"))
}

fn ope(name: &str) -> ObjectPropertyExpression {
    prop(name).into()
}

fn inv(name: &str) -> ObjectPropertyExpression {
    ObjectPropertyExpression::InverseOf(prop(name))
}

fn ind(name: &str) -> Individual {
    Individual::named(format!("{EX}{name}"))
}

fn ax(kind: AxiomKind) -> Axiom {
    Axiom::new(kind)
}

fn format_axioms(axioms: &[Axiom]) -> String {
    let writer = ofn::Renderer::new([("", EX)]);
    let mut out = String::new();
    for a in axioms {
        let _ = writeln!(out, "  {}", writer.axiom(a));
    }
    out
}

// ============================================================================
// Deterministic PRNG (SplitMix64)
// ============================================================================

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % (n as u64)) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        (self.next_u64() % 100) < percent
    }
}

// ============================================================================
// Exact Finite-Domain OWL 2 Direct Semantics Oracle & Countermodel Finder
// ============================================================================

type Rel = [u8; MAX_DOMAIN];

#[inline]
fn top_mask(n: usize) -> u8 {
    ((1u16 << n) - 1) as u8
}

#[inline]
fn top_rel(n: usize) -> Rel {
    let mut r = [0u8; MAX_DOMAIN];
    let m = top_mask(n);
    for row in r.iter_mut().take(n) {
        *row = m;
    }
    r
}

#[inline]
fn transpose(r: Rel, n: usize) -> Rel {
    let mut out = [0u8; MAX_DOMAIN];
    for (x, &row) in r.iter().enumerate().take(n) {
        let mut bits = row;
        while bits != 0 {
            let y = bits.trailing_zeros() as usize;
            out[y] |= 1u8 << x;
            bits &= bits - 1;
        }
    }
    out
}

#[inline]
fn compose(r1: Rel, r2: Rel, n: usize) -> Rel {
    let mut out = [0u8; MAX_DOMAIN];
    for x in 0..n {
        let mut row = 0u8;
        let mut bits = r1[x];
        while bits != 0 {
            let y = bits.trailing_zeros() as usize;
            row |= r2[y];
            bits &= bits - 1;
        }
        out[x] = row;
    }
    out
}

#[inline]
fn rel_subset(a: Rel, b: Rel, n: usize) -> bool {
    (0..n).all(|x| (a[x] & !b[x]) == 0)
}

#[inline]
fn rel_disjoint(a: Rel, b: Rel, n: usize) -> bool {
    (0..n).all(|x| (a[x] & b[x]) == 0)
}

#[inline]
fn rel_equal(a: Rel, b: Rel, n: usize) -> bool {
    (0..n).all(|x| a[x] == b[x])
}

#[inline]
fn rel_functional(r: Rel, n: usize) -> bool {
    (0..n).all(|x| r[x].count_ones() <= 1)
}

#[inline]
fn rel_reflexive(r: Rel, n: usize) -> bool {
    (0..n).all(|x| (r[x] & (1u8 << x)) != 0)
}

#[inline]
fn rel_irreflexive(r: Rel, n: usize) -> bool {
    (0..n).all(|x| (r[x] & (1u8 << x)) == 0)
}

#[inline]
fn rel_transitive(r: Rel, n: usize) -> bool {
    rel_subset(compose(r, r, n), r, n)
}

#[derive(Clone, Debug)]
struct Model {
    n: usize,
    inds: Vec<u8>,
    classes: Vec<u8>,
    props: Vec<Rel>,
}

impl Model {
    fn format(&self, ont: &CompiledOntology) -> String {
        let mut out = format!("Domain = {{0..{}}}\n", self.n);
        if !ont.inds.is_empty() {
            out.push_str("  Individuals:\n");
            for (i, ind) in ont.inds.iter().enumerate() {
                let _ = writeln!(out, "    {ind:?} = {}", self.inds[i]);
            }
        }
        if !ont.classes.is_empty() {
            out.push_str("  Classes:\n");
            for (i, c) in ont.classes.iter().enumerate() {
                let elems: Vec<usize> = (0..self.n)
                    .filter(|&x| (self.classes[i] & (1u8 << x)) != 0)
                    .collect();
                let _ = writeln!(out, "    {} = {:?}", c.as_str(), elems);
            }
        }
        if !ont.props.is_empty() {
            out.push_str("  Properties:\n");
            for (i, p) in ont.props.iter().enumerate() {
                let mut edges = Vec::new();
                for x in 0..self.n {
                    for y in 0..self.n {
                        if (self.props[i][x] & (1u8 << y)) != 0 {
                            edges.push((x, y));
                        }
                    }
                }
                let _ = writeln!(out, "    {} = {:?}", p.as_str(), edges);
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
enum CProp {
    Top,
    Bottom,
    Named(usize),
    Inv(usize),
}

#[derive(Clone, Debug)]
enum CExpr {
    Top,
    Bottom,
    Named(usize),
    And(Vec<CExpr>),
    Or(Vec<CExpr>),
    Not(Box<CExpr>),
    OneOf(Vec<usize>),
    Some(CProp, Box<CExpr>),
    All(CProp, Box<CExpr>),
    HasValue(CProp, usize),
    HasSelf(CProp),
    MinCard(u32, CProp, Option<Box<CExpr>>),
    MaxCard(u32, CProp, Option<Box<CExpr>>),
    ExactCard(u32, CProp, Option<Box<CExpr>>),
}

#[derive(Clone, Debug)]
enum CAxiomKind {
    SubClassOf(CExpr, CExpr),
    EquivalentClasses(Vec<CExpr>),
    DisjointClasses(Vec<CExpr>),
    DisjointUnion(usize, Vec<CExpr>),
    SubProp(CProp, CProp),
    SubPropChain(Vec<CProp>, CProp),
    EquivalentProps(Vec<CProp>),
    DisjointProps(Vec<CProp>),
    InverseProps(CProp, CProp),
    Domain(CProp, CExpr),
    Range(CProp, CExpr),
    Functional(CProp),
    InverseFunctional(CProp),
    Reflexive(CProp),
    Irreflexive(CProp),
    Symmetric(CProp),
    Asymmetric(CProp),
    Transitive(CProp),
    SameIndividual(Vec<usize>),
    DifferentIndividuals(Vec<usize>),
    ClassAssertion(CExpr, usize),
    PropAssertion(CProp, usize, usize),
    NegPropAssertion(CProp, usize, usize),
}

#[derive(Clone, Copy, Debug, Default)]
struct Deps {
    inds: u32,
    classes: u32,
    props: u32,
}

impl Deps {
    fn union(self, other: Self) -> Self {
        Self {
            inds: self.inds | other.inds,
            classes: self.classes | other.classes,
            props: self.props | other.props,
        }
    }
}

#[derive(Clone, Debug)]
struct CAxiom {
    kind: CAxiomKind,
    deps: Deps,
}

#[derive(Clone, Debug, Default)]
struct PropHints {
    functional: bool,
    inverse_functional: bool,
    reflexive: bool,
    irreflexive: bool,
    symmetric: bool,
    asymmetric: bool,
    transitive: bool,
    /// `(sub_prop_id, is_inv)` where `sub ⊑ self`
    sub_props: Vec<(usize, bool)>,
    /// `(sup_prop_id, is_inv)` where `self ⊑ sup`
    sup_props: Vec<(usize, bool)>,
    /// `(other_prop_id, is_inv)` disjoint from `self`
    disjoint_props: Vec<(usize, bool)>,
    /// `(other_prop_id, is_inv)` inverse of `self`
    inverse_of: Vec<(usize, bool)>,
    /// `(a, b)` asserted positive edges `(a, b) ∈ self`
    pos_edges: Vec<(usize, usize)>,
    /// `(a, b)` asserted negative edges `(a, b) ∉ self`
    neg_edges: Vec<(usize, usize)>,
    /// Pure class-expression domain constraints (evaluated once classes are assigned)
    domain_exprs: Vec<CExpr>,
    /// Pure class-expression range constraints (evaluated once classes are assigned)
    range_exprs: Vec<CExpr>,
}

struct CompiledOntology {
    classes: Vec<Class>,
    class_ids: BTreeMap<Class, usize>,
    props: Vec<ObjectProperty>,
    prop_ids: BTreeMap<ObjectProperty, usize>,
    inds: Vec<Individual>,
    ind_ids: BTreeMap<Individual, usize>,
    axioms: Vec<CAxiom>,
    prop_hints: Vec<PropHints>,
    max_recommended_n: usize,
}

impl CompiledOntology {
    fn compile(axioms: &[Axiom]) -> Self {
        let mut ont = Self {
            classes: Vec::new(),
            class_ids: BTreeMap::new(),
            props: Vec::new(),
            prop_ids: BTreeMap::new(),
            inds: Vec::new(),
            ind_ids: BTreeMap::new(),
            axioms: Vec::new(),
            prop_hints: Vec::new(),
            max_recommended_n: 4,
        };
        for a in axioms {
            ont.compile_axiom(&a.kind);
        }
        assert!(
            ont.classes.len() <= 30 && ont.props.len() <= 30 && ont.inds.len() <= 30,
            "model checker ontology exceeds 30 symbols per sort"
        );
        ont.prop_hints = vec![PropHints::default(); ont.props.len()];
        ont.extract_prop_hints();
        ont
    }

    fn intern_class(&mut self, c: &Class) -> Option<usize> {
        if *c == Class::thing() || *c == Class::nothing() {
            return None;
        }
        if let Some(&id) = self.class_ids.get(c) {
            return Some(id);
        }
        let id = self.classes.len();
        self.classes.push(c.clone());
        self.class_ids.insert(c.clone(), id);
        Some(id)
    }

    fn intern_prop(&mut self, p: &ObjectProperty) -> Option<usize> {
        if *p == ObjectProperty::top() || *p == ObjectProperty::bottom() {
            return None;
        }
        if let Some(&id) = self.prop_ids.get(p) {
            return Some(id);
        }
        let id = self.props.len();
        self.props.push(p.clone());
        self.prop_ids.insert(p.clone(), id);
        Some(id)
    }

    fn intern_ind(&mut self, i: &Individual) -> usize {
        if let Some(&id) = self.ind_ids.get(i) {
            return id;
        }
        let id = self.inds.len();
        self.inds.push(i.clone());
        self.ind_ids.insert(i.clone(), id);
        id
    }

    fn compile_prop(&mut self, p: &ObjectPropertyExpression) -> (CProp, Deps) {
        match p {
            ObjectPropertyExpression::Property(op) => {
                if *op == ObjectProperty::top() {
                    (CProp::Top, Deps::default())
                } else if *op == ObjectProperty::bottom() {
                    (CProp::Bottom, Deps::default())
                } else {
                    let id = self.intern_prop(op).unwrap();
                    (
                        CProp::Named(id),
                        Deps {
                            props: 1u32 << id,
                            ..Default::default()
                        },
                    )
                }
            }
            ObjectPropertyExpression::InverseOf(op) => {
                if *op == ObjectProperty::top() {
                    (CProp::Top, Deps::default())
                } else if *op == ObjectProperty::bottom() {
                    (CProp::Bottom, Deps::default())
                } else {
                    let id = self.intern_prop(op).unwrap();
                    (
                        CProp::Inv(id),
                        Deps {
                            props: 1u32 << id,
                            ..Default::default()
                        },
                    )
                }
            }
        }
    }

    fn compile_expr(&mut self, expr: &ClassExpression) -> (CExpr, Deps) {
        match expr {
            ClassExpression::Class(c) => {
                if *c == Class::thing() {
                    (CExpr::Top, Deps::default())
                } else if *c == Class::nothing() {
                    (CExpr::Bottom, Deps::default())
                } else {
                    let id = self.intern_class(c).unwrap();
                    (
                        CExpr::Named(id),
                        Deps {
                            classes: 1u32 << id,
                            ..Default::default()
                        },
                    )
                }
            }
            ClassExpression::ObjectIntersectionOf(cs) => {
                let mut out = Vec::with_capacity(cs.len());
                let mut deps = Deps::default();
                for c in cs {
                    let (ce, d) = self.compile_expr(c);
                    out.push(ce);
                    deps = deps.union(d);
                }
                (CExpr::And(out), deps)
            }
            ClassExpression::ObjectUnionOf(cs) => {
                let mut out = Vec::with_capacity(cs.len());
                let mut deps = Deps::default();
                for c in cs {
                    let (ce, d) = self.compile_expr(c);
                    out.push(ce);
                    deps = deps.union(d);
                }
                (CExpr::Or(out), deps)
            }
            ClassExpression::ObjectComplementOf(c) => {
                let (ce, d) = self.compile_expr(c);
                (CExpr::Not(Box::new(ce)), d)
            }
            ClassExpression::ObjectOneOf(inds) => {
                let mut out = Vec::with_capacity(inds.len());
                let mut deps = Deps::default();
                for i in inds {
                    let id = self.intern_ind(i);
                    out.push(id);
                    deps.inds |= 1u32 << id;
                }
                (CExpr::OneOf(out), deps)
            }
            ClassExpression::ObjectSomeValuesFrom(p, f) => {
                let (cp, dp) = self.compile_prop(p);
                let (cf, df) = self.compile_expr(f);
                (CExpr::Some(cp, Box::new(cf)), dp.union(df))
            }
            ClassExpression::ObjectAllValuesFrom(p, f) => {
                let (cp, dp) = self.compile_prop(p);
                let (cf, df) = self.compile_expr(f);
                (CExpr::All(cp, Box::new(cf)), dp.union(df))
            }
            ClassExpression::ObjectHasValue(p, i) => {
                let (cp, mut dp) = self.compile_prop(p);
                let id = self.intern_ind(i);
                dp.inds |= 1u32 << id;
                (CExpr::HasValue(cp, id), dp)
            }
            ClassExpression::ObjectHasSelf(p) => {
                let (cp, dp) = self.compile_prop(p);
                (CExpr::HasSelf(cp), dp)
            }
            ClassExpression::ObjectMinCardinality(k, p, f) => {
                if *k >= 3 {
                    self.max_recommended_n = MAX_DOMAIN;
                }
                let (cp, dp) = self.compile_prop(p);
                let (cf, df) = match f {
                    Some(f) => {
                        let (e, d) = self.compile_expr(f);
                        (Some(Box::new(e)), d)
                    }
                    None => (None, Deps::default()),
                };
                (CExpr::MinCard(*k, cp, cf), dp.union(df))
            }
            ClassExpression::ObjectMaxCardinality(k, p, f) => {
                if *k >= 3 {
                    self.max_recommended_n = MAX_DOMAIN;
                }
                let (cp, dp) = self.compile_prop(p);
                let (cf, df) = match f {
                    Some(f) => {
                        let (e, d) = self.compile_expr(f);
                        (Some(Box::new(e)), d)
                    }
                    None => (None, Deps::default()),
                };
                (CExpr::MaxCard(*k, cp, cf), dp.union(df))
            }
            ClassExpression::ObjectExactCardinality(k, p, f) => {
                if *k >= 3 {
                    self.max_recommended_n = MAX_DOMAIN;
                }
                let (cp, dp) = self.compile_prop(p);
                let (cf, df) = match f {
                    Some(f) => {
                        let (e, d) = self.compile_expr(f);
                        (Some(Box::new(e)), d)
                    }
                    None => (None, Deps::default()),
                };
                (CExpr::ExactCard(*k, cp, cf), dp.union(df))
            }
            other => panic!("unsupported class expression in finite-model oracle: {other:?}"),
        }
    }

    fn compile_axiom(&mut self, kind: &AxiomKind) {
        let compiled = match kind {
            AxiomKind::Declaration(e) => {
                match e {
                    Entity::Class(c) => {
                        self.intern_class(c);
                    }
                    Entity::ObjectProperty(p) => {
                        self.intern_prop(p);
                    }
                    Entity::NamedIndividual(i) => {
                        self.intern_ind(&Individual::Named(i.clone()));
                    }
                    _ => {}
                }
                return;
            }
            AxiomKind::AnnotationAssertion(..)
            | AxiomKind::SubAnnotationPropertyOf(..)
            | AxiomKind::AnnotationPropertyDomain(..)
            | AxiomKind::AnnotationPropertyRange(..) => return,
            AxiomKind::SubClassOf(a, b) => {
                let (ca, da) = self.compile_expr(a);
                let (cb, db) = self.compile_expr(b);
                CAxiom {
                    kind: CAxiomKind::SubClassOf(ca, cb),
                    deps: da.union(db),
                }
            }
            AxiomKind::EquivalentClasses(cs) => {
                let mut out = Vec::with_capacity(cs.len());
                let mut deps = Deps::default();
                for c in cs {
                    let (ce, d) = self.compile_expr(c);
                    out.push(ce);
                    deps = deps.union(d);
                }
                CAxiom {
                    kind: CAxiomKind::EquivalentClasses(out),
                    deps,
                }
            }
            AxiomKind::DisjointClasses(cs) => {
                let mut out = Vec::with_capacity(cs.len());
                let mut deps = Deps::default();
                for c in cs {
                    let (ce, d) = self.compile_expr(c);
                    out.push(ce);
                    deps = deps.union(d);
                }
                CAxiom {
                    kind: CAxiomKind::DisjointClasses(out),
                    deps,
                }
            }
            AxiomKind::DisjointUnion(c, ds) => {
                let cid = self
                    .intern_class(c)
                    .expect("DisjointUnion target must be a named class");
                let mut out = Vec::with_capacity(ds.len());
                let mut deps = Deps {
                    classes: 1u32 << cid,
                    ..Default::default()
                };
                for d in ds {
                    let (ce, dd) = self.compile_expr(d);
                    out.push(ce);
                    deps = deps.union(dd);
                }
                CAxiom {
                    kind: CAxiomKind::DisjointUnion(cid, out),
                    deps,
                }
            }
            AxiomKind::SubObjectPropertyOf(sub, sup) => {
                let (csup, dsup) = self.compile_prop(sup);
                match sub {
                    SubObjectPropertyExpression::Expression(p) => {
                        let (cp, dp) = self.compile_prop(p);
                        CAxiom {
                            kind: CAxiomKind::SubProp(cp, csup),
                            deps: dp.union(dsup),
                        }
                    }
                    SubObjectPropertyExpression::Chain(chain) => {
                        let mut out = Vec::with_capacity(chain.len());
                        let mut deps = dsup;
                        for p in chain {
                            let (cp, dp) = self.compile_prop(p);
                            out.push(cp);
                            deps = deps.union(dp);
                        }
                        CAxiom {
                            kind: CAxiomKind::SubPropChain(out, csup),
                            deps,
                        }
                    }
                }
            }
            AxiomKind::EquivalentObjectProperties(ps) => {
                let mut out = Vec::with_capacity(ps.len());
                let mut deps = Deps::default();
                for p in ps {
                    let (cp, dp) = self.compile_prop(p);
                    out.push(cp);
                    deps = deps.union(dp);
                }
                CAxiom {
                    kind: CAxiomKind::EquivalentProps(out),
                    deps,
                }
            }
            AxiomKind::DisjointObjectProperties(ps) => {
                let mut out = Vec::with_capacity(ps.len());
                let mut deps = Deps::default();
                for p in ps {
                    let (cp, dp) = self.compile_prop(p);
                    out.push(cp);
                    deps = deps.union(dp);
                }
                CAxiom {
                    kind: CAxiomKind::DisjointProps(out),
                    deps,
                }
            }
            AxiomKind::InverseObjectProperties(a, b) => {
                let (ca, da) = self.compile_prop(a);
                let (cb, db) = self.compile_prop(b);
                CAxiom {
                    kind: CAxiomKind::InverseProps(ca, cb),
                    deps: da.union(db),
                }
            }
            AxiomKind::ObjectPropertyDomain(p, c) => {
                let (cp, dp) = self.compile_prop(p);
                let (cc, dc) = self.compile_expr(c);
                CAxiom {
                    kind: CAxiomKind::Domain(cp, cc),
                    deps: dp.union(dc),
                }
            }
            AxiomKind::ObjectPropertyRange(p, c) => {
                let (cp, dp) = self.compile_prop(p);
                let (cc, dc) = self.compile_expr(c);
                CAxiom {
                    kind: CAxiomKind::Range(cp, cc),
                    deps: dp.union(dc),
                }
            }
            AxiomKind::FunctionalObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Functional(cp),
                    deps: dp,
                }
            }
            AxiomKind::InverseFunctionalObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::InverseFunctional(cp),
                    deps: dp,
                }
            }
            AxiomKind::ReflexiveObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Reflexive(cp),
                    deps: dp,
                }
            }
            AxiomKind::IrreflexiveObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Irreflexive(cp),
                    deps: dp,
                }
            }
            AxiomKind::SymmetricObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Symmetric(cp),
                    deps: dp,
                }
            }
            AxiomKind::AsymmetricObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Asymmetric(cp),
                    deps: dp,
                }
            }
            AxiomKind::TransitiveObjectProperty(p) => {
                let (cp, dp) = self.compile_prop(p);
                CAxiom {
                    kind: CAxiomKind::Transitive(cp),
                    deps: dp,
                }
            }
            AxiomKind::SameIndividual(is) => {
                let mut out = Vec::with_capacity(is.len());
                let mut deps = Deps::default();
                for i in is {
                    let id = self.intern_ind(i);
                    out.push(id);
                    deps.inds |= 1u32 << id;
                }
                CAxiom {
                    kind: CAxiomKind::SameIndividual(out),
                    deps,
                }
            }
            AxiomKind::DifferentIndividuals(is) => {
                if is.len() >= 4 {
                    self.max_recommended_n = MAX_DOMAIN;
                }
                let mut out = Vec::with_capacity(is.len());
                let mut deps = Deps::default();
                for i in is {
                    let id = self.intern_ind(i);
                    out.push(id);
                    deps.inds |= 1u32 << id;
                }
                CAxiom {
                    kind: CAxiomKind::DifferentIndividuals(out),
                    deps,
                }
            }
            AxiomKind::ClassAssertion(c, i) => {
                let (cc, mut dc) = self.compile_expr(c);
                let id = self.intern_ind(i);
                dc.inds |= 1u32 << id;
                CAxiom {
                    kind: CAxiomKind::ClassAssertion(cc, id),
                    deps: dc,
                }
            }
            AxiomKind::ObjectPropertyAssertion(p, a, b) => {
                let (cp, mut dp) = self.compile_prop(p);
                let ia = self.intern_ind(a);
                let ib = self.intern_ind(b);
                dp.inds |= (1u32 << ia) | (1u32 << ib);
                CAxiom {
                    kind: CAxiomKind::PropAssertion(cp, ia, ib),
                    deps: dp,
                }
            }
            AxiomKind::NegativeObjectPropertyAssertion(p, a, b) => {
                let (cp, mut dp) = self.compile_prop(p);
                let ia = self.intern_ind(a);
                let ib = self.intern_ind(b);
                dp.inds |= (1u32 << ia) | (1u32 << ib);
                CAxiom {
                    kind: CAxiomKind::NegPropAssertion(cp, ia, ib),
                    deps: dp,
                }
            }
            other => panic!("unsupported axiom in finite-model oracle: {other:?}"),
        };
        self.axioms.push(compiled);
    }

    fn extract_prop_hints(&mut self) {
        let axioms = self.axioms.clone();
        for ax in &axioms {
            match &ax.kind {
                CAxiomKind::Functional(CProp::Named(p)) => self.prop_hints[*p].functional = true,
                CAxiomKind::Functional(CProp::Inv(p)) => {
                    self.prop_hints[*p].inverse_functional = true;
                }
                CAxiomKind::InverseFunctional(CProp::Named(p)) => {
                    self.prop_hints[*p].inverse_functional = true;
                }
                CAxiomKind::InverseFunctional(CProp::Inv(p)) => {
                    self.prop_hints[*p].functional = true;
                }
                CAxiomKind::Reflexive(CProp::Named(p) | CProp::Inv(p)) => {
                    self.prop_hints[*p].reflexive = true;
                }
                CAxiomKind::Irreflexive(CProp::Named(p) | CProp::Inv(p)) => {
                    self.prop_hints[*p].irreflexive = true;
                }
                CAxiomKind::Symmetric(CProp::Named(p) | CProp::Inv(p)) => {
                    self.prop_hints[*p].symmetric = true;
                }
                CAxiomKind::Asymmetric(CProp::Named(p) | CProp::Inv(p)) => {
                    self.prop_hints[*p].asymmetric = true;
                }
                CAxiomKind::Transitive(CProp::Named(p) | CProp::Inv(p)) => {
                    self.prop_hints[*p].transitive = true;
                }
                CAxiomKind::SubProp(sub, sup) => match (*sub, *sup) {
                    (CProp::Named(a), CProp::Named(b)) if a != b => {
                        self.prop_hints[b].sub_props.push((a, false));
                        self.prop_hints[a].sup_props.push((b, false));
                    }
                    (CProp::Inv(a), CProp::Named(b)) if a != b => {
                        self.prop_hints[b].sub_props.push((a, true));
                        self.prop_hints[a].sup_props.push((b, true));
                    }
                    (CProp::Named(a), CProp::Inv(b)) if a != b => {
                        self.prop_hints[b].sub_props.push((a, true));
                        self.prop_hints[a].sup_props.push((b, true));
                    }
                    (CProp::Inv(a), CProp::Inv(b)) if a != b => {
                        self.prop_hints[b].sub_props.push((a, false));
                        self.prop_hints[a].sup_props.push((b, false));
                    }
                    _ => {}
                },
                CAxiomKind::InverseProps(a, b) => match (*a, *b) {
                    (CProp::Named(x), CProp::Named(y)) | (CProp::Inv(x), CProp::Inv(y)) => {
                        if x == y {
                            self.prop_hints[x].symmetric = true;
                        } else {
                            self.prop_hints[x].inverse_of.push((y, false));
                            self.prop_hints[y].inverse_of.push((x, false));
                        }
                    }
                    (CProp::Named(x), CProp::Inv(y)) | (CProp::Inv(x), CProp::Named(y))
                        if x != y =>
                    {
                        self.prop_hints[x].inverse_of.push((y, true));
                        self.prop_hints[y].inverse_of.push((x, true));
                    }
                    _ => {}
                },
                CAxiomKind::DisjointProps(ps) => {
                    for i in 0..ps.len() {
                        for j in (i + 1)..ps.len() {
                            match (ps[i], ps[j]) {
                                (CProp::Named(a), CProp::Named(b))
                                | (CProp::Inv(a), CProp::Inv(b))
                                    if a != b =>
                                {
                                    self.prop_hints[a].disjoint_props.push((b, false));
                                    self.prop_hints[b].disjoint_props.push((a, false));
                                }
                                (CProp::Named(a), CProp::Inv(b))
                                | (CProp::Inv(a), CProp::Named(b))
                                    if a != b =>
                                {
                                    self.prop_hints[a].disjoint_props.push((b, true));
                                    self.prop_hints[b].disjoint_props.push((a, true));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                CAxiomKind::PropAssertion(p, a, b) => match *p {
                    CProp::Named(id) => self.prop_hints[id].pos_edges.push((*a, *b)),
                    CProp::Inv(id) => self.prop_hints[id].pos_edges.push((*b, *a)),
                    _ => {}
                },
                CAxiomKind::NegPropAssertion(p, a, b) => match *p {
                    CProp::Named(id) => self.prop_hints[id].neg_edges.push((*a, *b)),
                    CProp::Inv(id) => self.prop_hints[id].neg_edges.push((*b, *a)),
                    _ => {}
                },
                CAxiomKind::Domain(CProp::Named(p), c) if ax.deps.props == (1u32 << *p) => {
                    self.prop_hints[*p].domain_exprs.push(c.clone());
                }
                CAxiomKind::Range(CProp::Named(p), c) if ax.deps.props == (1u32 << *p) => {
                    self.prop_hints[*p].range_exprs.push(c.clone());
                }
                CAxiomKind::Domain(CProp::Inv(p), c) if ax.deps.props == (1u32 << *p) => {
                    self.prop_hints[*p].range_exprs.push(c.clone());
                }
                CAxiomKind::Range(CProp::Inv(p), c) if ax.deps.props == (1u32 << *p) => {
                    self.prop_hints[*p].domain_exprs.push(c.clone());
                }
                _ => {}
            }
        }
    }

    fn eval_prop(&self, p: CProp, model: &Model) -> Rel {
        match p {
            CProp::Top => top_rel(model.n),
            CProp::Bottom => [0u8; MAX_DOMAIN],
            CProp::Named(id) => model.props[id],
            CProp::Inv(id) => transpose(model.props[id], model.n),
        }
    }

    fn eval_expr(&self, expr: &CExpr, model: &Model) -> u8 {
        let top = top_mask(model.n);
        match expr {
            CExpr::Top => top,
            CExpr::Bottom => 0,
            CExpr::Named(id) => model.classes[*id],
            CExpr::And(cs) => cs.iter().fold(top, |acc, c| acc & self.eval_expr(c, model)),
            CExpr::Or(cs) => cs.iter().fold(0u8, |acc, c| acc | self.eval_expr(c, model)),
            CExpr::Not(c) => (!self.eval_expr(c, model)) & top,
            CExpr::OneOf(is) => is.iter().fold(0u8, |acc, &i| acc | (1u8 << model.inds[i])),
            CExpr::Some(p, f) => {
                let r = self.eval_prop(*p, model);
                let fm = self.eval_expr(f, model);
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & fm) != 0 {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::All(p, f) => {
                let r = self.eval_prop(*p, model);
                let not_fm = (!self.eval_expr(f, model)) & top;
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & not_fm) == 0 {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::HasValue(p, i) => {
                let r = self.eval_prop(*p, model);
                let target = 1u8 << model.inds[*i];
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & target) != 0 {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::HasSelf(p) => {
                let r = self.eval_prop(*p, model);
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & (1u8 << x)) != 0 {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::MinCard(k, p, f) => {
                let r = self.eval_prop(*p, model);
                let fm = f.as_deref().map_or(top, |e| self.eval_expr(e, model));
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & fm).count_ones() >= *k {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::MaxCard(k, p, f) => {
                let r = self.eval_prop(*p, model);
                let fm = f.as_deref().map_or(top, |e| self.eval_expr(e, model));
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & fm).count_ones() <= *k {
                        out |= 1u8 << x;
                    }
                }
                out
            }
            CExpr::ExactCard(k, p, f) => {
                let r = self.eval_prop(*p, model);
                let fm = f.as_deref().map_or(top, |e| self.eval_expr(e, model));
                let mut out = 0u8;
                for (x, &row) in r.iter().enumerate().take(model.n) {
                    if (row & fm).count_ones() == *k {
                        out |= 1u8 << x;
                    }
                }
                out
            }
        }
    }

    fn holds(&self, ax: &CAxiomKind, model: &Model) -> bool {
        let n = model.n;
        match ax {
            CAxiomKind::SubClassOf(a, b) => {
                (self.eval_expr(a, model) & !self.eval_expr(b, model)) == 0
            }
            CAxiomKind::EquivalentClasses(cs) => {
                let Some((first, rest)) = cs.split_first() else {
                    return true;
                };
                let v = self.eval_expr(first, model);
                rest.iter().all(|c| self.eval_expr(c, model) == v)
            }
            CAxiomKind::DisjointClasses(cs) => {
                let vals: Vec<u8> = cs.iter().map(|c| self.eval_expr(c, model)).collect();
                for i in 0..vals.len() {
                    for j in (i + 1)..vals.len() {
                        if (vals[i] & vals[j]) != 0 {
                            return false;
                        }
                    }
                }
                true
            }
            CAxiomKind::DisjointUnion(c, ds) => {
                let target = model.classes[*c];
                let vals: Vec<u8> = ds.iter().map(|d| self.eval_expr(d, model)).collect();
                let mut union = 0u8;
                for i in 0..vals.len() {
                    union |= vals[i];
                    for j in (i + 1)..vals.len() {
                        if (vals[i] & vals[j]) != 0 {
                            return false;
                        }
                    }
                }
                union == target
            }
            CAxiomKind::SubProp(a, b) => {
                rel_subset(self.eval_prop(*a, model), self.eval_prop(*b, model), n)
            }
            CAxiomKind::SubPropChain(chain, sup) => {
                let sup_rel = self.eval_prop(*sup, model);
                let mut cur = match chain.first() {
                    Some(p) => self.eval_prop(*p, model),
                    None => {
                        let mut id = [0u8; MAX_DOMAIN];
                        for (x, row) in id.iter_mut().enumerate().take(n) {
                            *row = 1u8 << x;
                        }
                        id
                    }
                };
                for p in chain.iter().skip(1) {
                    cur = compose(cur, self.eval_prop(*p, model), n);
                }
                rel_subset(cur, sup_rel, n)
            }
            CAxiomKind::EquivalentProps(ps) => {
                let Some((first, rest)) = ps.split_first() else {
                    return true;
                };
                let v = self.eval_prop(*first, model);
                rest.iter()
                    .all(|p| rel_equal(self.eval_prop(*p, model), v, n))
            }
            CAxiomKind::DisjointProps(ps) => {
                let rels: Vec<Rel> = ps.iter().map(|p| self.eval_prop(*p, model)).collect();
                for i in 0..rels.len() {
                    for j in (i + 1)..rels.len() {
                        if !rel_disjoint(rels[i], rels[j], n) {
                            return false;
                        }
                    }
                }
                true
            }
            CAxiomKind::InverseProps(a, b) => rel_equal(
                self.eval_prop(*a, model),
                transpose(self.eval_prop(*b, model), n),
                n,
            ),
            CAxiomKind::Domain(p, c) => {
                let r = self.eval_prop(*p, model);
                let cm = self.eval_expr(c, model);
                (0..n).all(|x| r[x] == 0 || (cm & (1u8 << x)) != 0)
            }
            CAxiomKind::Range(p, c) => {
                let r = self.eval_prop(*p, model);
                let cm = self.eval_expr(c, model);
                (0..n).all(|x| (r[x] & !cm) == 0)
            }
            CAxiomKind::Functional(p) => rel_functional(self.eval_prop(*p, model), n),
            CAxiomKind::InverseFunctional(p) => {
                rel_functional(transpose(self.eval_prop(*p, model), n), n)
            }
            CAxiomKind::Reflexive(p) => rel_reflexive(self.eval_prop(*p, model), n),
            CAxiomKind::Irreflexive(p) => rel_irreflexive(self.eval_prop(*p, model), n),
            CAxiomKind::Symmetric(p) => {
                let r = self.eval_prop(*p, model);
                rel_equal(r, transpose(r, n), n)
            }
            CAxiomKind::Asymmetric(p) => {
                let r = self.eval_prop(*p, model);
                rel_disjoint(r, transpose(r, n), n)
            }
            CAxiomKind::Transitive(p) => rel_transitive(self.eval_prop(*p, model), n),
            CAxiomKind::SameIndividual(is) => {
                let Some((&first, rest)) = is.split_first() else {
                    return true;
                };
                let v = model.inds[first];
                rest.iter().all(|&i| model.inds[i] == v)
            }
            CAxiomKind::DifferentIndividuals(is) => {
                for i in 0..is.len() {
                    for j in (i + 1)..is.len() {
                        if model.inds[is[i]] == model.inds[is[j]] {
                            return false;
                        }
                    }
                }
                true
            }
            CAxiomKind::ClassAssertion(c, i) => {
                (self.eval_expr(c, model) & (1u8 << model.inds[*i])) != 0
            }
            CAxiomKind::PropAssertion(p, a, b) => {
                let r = self.eval_prop(*p, model);
                (r[model.inds[*a] as usize] & (1u8 << model.inds[*b])) != 0
            }
            CAxiomKind::NegPropAssertion(p, a, b) => {
                let r = self.eval_prop(*p, model);
                (r[model.inds[*a] as usize] & (1u8 << model.inds[*b])) == 0
            }
        }
    }

    fn verify_all(&self, model: &Model) -> bool {
        self.axioms.iter().all(|a| self.holds(&a.kind, model))
    }
}

#[derive(Clone, Copy, Debug)]
enum Goal {
    /// Any model of the ontology.
    AnyModel,
    /// Element 0 belongs to class `c` (`c` is non-empty).
    ClassNonEmpty(usize),
    /// Element 0 belongs to `sub` (if `Some`, else `owl:Thing`) and NOT to `sup` (if `Some`, else `owl:Nothing`).
    NotSubClass(Option<usize>, Option<usize>),
    /// Named individual `ind_id` (mapped WLOG to element 0) does NOT belong to class `c`.
    NotInstance(usize, usize),
}

impl Goal {
    fn holds_on(&self, model: &Model) -> bool {
        match *self {
            Goal::AnyModel => true,
            Goal::ClassNonEmpty(c) => model.classes[c] != 0,
            Goal::NotSubClass(sub, sup) => {
                let sm = sub.map_or_else(|| top_mask(model.n), |id| model.classes[id]);
                let tm = sup.map_or(0u8, |id| model.classes[id]);
                (sm & !tm) != 0
            }
            Goal::NotInstance(ind_id, c) => (model.classes[c] & (1u8 << model.inds[ind_id])) == 0,
        }
    }
}

struct Solver<'a> {
    ont: &'a CompiledOntology,
    n: usize,
    goal: Goal,
    /// Buckets of axiom indices to check immediately at each stage.
    ind_checks: Vec<Vec<usize>>,
    class_checks: Vec<Vec<usize>>,
    prop_checks: Vec<Vec<usize>>,
    model: Model,
    steps: usize,
    step_budget: usize,
}

impl<'a> Solver<'a> {
    fn new(ont: &'a CompiledOntology, n: usize, goal: Goal, step_budget: usize) -> Self {
        let num_inds = ont.inds.len();
        let num_classes = ont.classes.len();
        let num_props = ont.props.len();

        let mut ind_checks = vec![Vec::new(); num_inds + 1];
        let mut class_checks = vec![Vec::new(); num_classes + 1];
        let mut prop_checks = vec![Vec::new(); num_props + 1];

        for (idx, ax) in ont.axioms.iter().enumerate() {
            let d = ax.deps;
            if d.props != 0 {
                let last_prop = 31 - d.props.leading_zeros() as usize;
                prop_checks[last_prop + 1].push(idx);
            } else if d.classes != 0 {
                let last_cls = 31 - d.classes.leading_zeros() as usize;
                class_checks[last_cls + 1].push(idx);
            } else if d.inds != 0 {
                let last_ind = 31 - d.inds.leading_zeros() as usize;
                ind_checks[last_ind + 1].push(idx);
            } else {
                ind_checks[0].push(idx);
            }
        }

        Self {
            ont,
            n,
            goal,
            ind_checks,
            class_checks,
            prop_checks,
            model: Model {
                n,
                inds: vec![0; num_inds],
                classes: vec![0; num_classes],
                props: vec![[0u8; MAX_DOMAIN]; num_props],
            },
            steps: 0,
            step_budget,
        }
    }

    fn check_bucket(&self, bucket: &[usize]) -> bool {
        bucket
            .iter()
            .all(|&idx| self.ont.holds(&self.ont.axioms[idx].kind, &self.model))
    }

    fn solve(mut self) -> Option<Model> {
        if !self.check_bucket(&self.ind_checks[0]) {
            return None;
        }
        let init_max = match self.goal {
            Goal::AnyModel => None,
            Goal::ClassNonEmpty(_) | Goal::NotSubClass(..) | Goal::NotInstance(..) => Some(0u8),
        };
        if self.assign_ind(0, init_max) {
            debug_assert!(self.ont.verify_all(&self.model));
            debug_assert!(self.goal.holds_on(&self.model));
            Some(self.model)
        } else {
            None
        }
    }

    fn assign_ind(&mut self, i: usize, max_used: Option<u8>) -> bool {
        if self.steps >= self.step_budget {
            return false;
        }
        if i == self.ont.inds.len() {
            return self.assign_class(0);
        }
        // Symmetry breaking: WLOG pin target individual of `NotInstance` to 0;
        // otherwise try `0..=min(max_used + 1, n - 1)`.
        if let Goal::NotInstance(target_ind, _) = self.goal
            && i == target_ind
        {
            self.steps += 1;
            self.model.inds[i] = 0;
            if self.check_bucket(&self.ind_checks[i + 1])
                && self.assign_ind(i + 1, Some(max_used.unwrap_or(0)))
            {
                return true;
            }
            return false;
        }
        let upper = match max_used {
            None => 0,
            Some(m) => (m as usize + 1).min(self.n - 1),
        };
        for v in 0..=upper {
            self.steps += 1;
            if self.steps >= self.step_budget {
                return false;
            }
            self.model.inds[i] = v as u8;
            if self.check_bucket(&self.ind_checks[i + 1]) {
                let next_max = Some(max_used.map_or(v as u8, |m| m.max(v as u8)));
                if self.assign_ind(i + 1, next_max) {
                    return true;
                }
            }
        }
        false
    }

    fn assign_class(&mut self, c: usize) -> bool {
        if self.steps >= self.step_budget {
            return false;
        }
        if c == self.ont.classes.len() {
            return self.assign_prop(0);
        }
        let (must_bit0, forbid_bit0) = match self.goal {
            Goal::AnyModel => (false, false),
            Goal::ClassNonEmpty(target) => (c == target, false),
            Goal::NotSubClass(sub, sup) => (sub == Some(c), sup == Some(c)),
            Goal::NotInstance(_, target) => (false, c == target),
        };
        if must_bit0 && forbid_bit0 {
            return false;
        }
        let mask_count = 1u8 << self.n;
        for m in 0..mask_count {
            if must_bit0 && (m & 1) == 0 {
                continue;
            }
            if forbid_bit0 && (m & 1) != 0 {
                continue;
            }
            self.steps += 1;
            if self.steps >= self.step_budget {
                return false;
            }
            self.model.classes[c] = m;
            if self.check_bucket(&self.class_checks[c + 1]) && self.assign_class(c + 1) {
                return true;
            }
        }
        false
    }

    fn assign_prop(&mut self, p: usize) -> bool {
        if self.steps >= self.step_budget {
            return false;
        }
        if p == self.ont.props.len() {
            return self.ont.verify_all(&self.model) && self.goal.holds_on(&self.model);
        }
        // Precompute domain/range masks for property `p` using already-assigned classes & inds.
        let hints = &self.ont.prop_hints[p];
        let top = top_mask(self.n);
        let mut dom_mask = top;
        for expr in &hints.domain_exprs {
            dom_mask &= self.ont.eval_expr(expr, &self.model);
        }
        let mut ran_mask = top;
        for expr in &hints.range_exprs {
            ran_mask &= self.ont.eval_expr(expr, &self.model);
        }
        let mut row_must_ones = [0u8; MAX_DOMAIN];
        let mut row_must_zeros = [0u8; MAX_DOMAIN];
        for x in 0..self.n {
            if hints.reflexive {
                row_must_ones[x] |= 1u8 << x;
            }
            if hints.irreflexive || hints.asymmetric {
                row_must_zeros[x] |= 1u8 << x;
            }
            if (dom_mask & (1u8 << x)) == 0 {
                row_must_zeros[x] = top;
            }
            row_must_zeros[x] |= (!ran_mask) & top;
        }
        for &(a, b) in &hints.pos_edges {
            let x = self.model.inds[a] as usize;
            let y = self.model.inds[b] as usize;
            row_must_ones[x] |= 1u8 << y;
        }
        for &(a, b) in &hints.neg_edges {
            let x = self.model.inds[a] as usize;
            let y = self.model.inds[b] as usize;
            row_must_zeros[x] |= 1u8 << y;
        }
        // Constraints from already-assigned properties `q < p`.
        for &(q, is_inv) in &hints.sub_props {
            if q < p {
                let r = if is_inv {
                    transpose(self.model.props[q], self.n)
                } else {
                    self.model.props[q]
                };
                for x in 0..self.n {
                    row_must_ones[x] |= r[x];
                }
            }
        }
        for &(q, is_inv) in &hints.sup_props {
            if q < p {
                let r = if is_inv {
                    transpose(self.model.props[q], self.n)
                } else {
                    self.model.props[q]
                };
                for x in 0..self.n {
                    row_must_zeros[x] |= (!r[x]) & top;
                }
            }
        }
        for &(q, is_inv) in &hints.disjoint_props {
            if q < p {
                let r = if is_inv {
                    transpose(self.model.props[q], self.n)
                } else {
                    self.model.props[q]
                };
                for x in 0..self.n {
                    row_must_zeros[x] |= r[x];
                }
            }
        }
        for &(q, is_inv) in &hints.inverse_of {
            if q < p {
                let r = if is_inv {
                    self.model.props[q]
                } else {
                    transpose(self.model.props[q], self.n)
                };
                for x in 0..self.n {
                    row_must_ones[x] |= r[x];
                    row_must_zeros[x] |= (!r[x]) & top;
                }
            }
        }
        for x in 0..self.n {
            if (row_must_ones[x] & row_must_zeros[x]) != 0 {
                return false;
            }
        }
        self.model.props[p] = [0u8; MAX_DOMAIN];
        self.assign_prop_row(p, 0, &row_must_ones, &row_must_zeros, 0)
    }

    fn assign_prop_row(
        &mut self,
        p: usize,
        x: usize,
        must_ones: &[u8; MAX_DOMAIN],
        must_zeros: &[u8; MAX_DOMAIN],
        used_cols: u8,
    ) -> bool {
        if self.steps >= self.step_budget {
            return false;
        }
        let hints = &self.ont.prop_hints[p];
        if x == self.n {
            let r = self.model.props[p];
            if hints.transitive && !rel_transitive(r, self.n) {
                return false;
            }
            if !self.check_bucket(&self.prop_checks[p + 1]) {
                return false;
            }
            return self.assign_prop(p + 1);
        }
        let mut ones = must_ones[x];
        let mut zeros = must_zeros[x];
        if hints.symmetric {
            for y in 0..x {
                if (self.model.props[p][y] & (1u8 << x)) != 0 {
                    ones |= 1u8 << y;
                } else {
                    zeros |= 1u8 << y;
                }
            }
        } else if hints.asymmetric {
            for y in 0..x {
                if (self.model.props[p][y] & (1u8 << x)) != 0 {
                    zeros |= 1u8 << y;
                }
            }
        }
        if hints.inverse_functional {
            zeros |= used_cols;
        }
        if (ones & zeros) != 0 {
            return false;
        }
        let free = top_mask(self.n) & !(ones | zeros);
        // Iterate over all submasks of `free`.
        let mut sub = free;
        loop {
            let row = ones | sub;
            if !hints.functional || row.count_ones() <= 1 {
                self.steps += 1;
                if self.steps >= self.step_budget {
                    return false;
                }
                self.model.props[p][x] = row;
                let next_used = if hints.inverse_functional {
                    used_cols | row
                } else {
                    used_cols
                };
                if self.assign_prop_row(p, x + 1, must_ones, must_zeros, next_used) {
                    return true;
                }
            }
            if sub == 0 {
                break;
            }
            sub = (sub - 1) & free;
        }
        false
    }
}

/// Cached finite-model oracle for one ontology.
struct Oracle {
    ont: CompiledOntology,
    cached_models: Vec<Model>,
    models_searched: usize,
    refutation_queries: usize,
}

impl Oracle {
    fn new(axioms: &[Axiom]) -> Self {
        Self {
            ont: CompiledOntology::compile(axioms),
            cached_models: Vec::new(),
            models_searched: 0,
            refutation_queries: 0,
        }
    }

    fn search(&mut self, goal: Goal) -> Option<Model> {
        self.refutation_queries += 1;
        for m in &self.cached_models {
            if goal.holds_on(m) {
                return Some(m.clone());
            }
        }
        let budgets = [2_000usize, 8_000, 20_000, 25_000, 15_000];
        let max_n = self.ont.max_recommended_n.min(MAX_DOMAIN);
        for n in 1..=max_n {
            self.models_searched += 1;
            let solver = Solver::new(&self.ont, n, goal, budgets[n - 1]);
            if let Some(m) = solver.solve() {
                if self.cached_models.len() < 12 {
                    self.cached_models.push(m.clone());
                }
                return Some(m);
            }
        }
        None
    }

    fn find_any_model(&mut self) -> Option<Model> {
        self.search(Goal::AnyModel)
    }

    fn find_model_with_class(&mut self, c: &Class) -> Option<Model> {
        if *c == Class::thing() {
            return self.find_any_model();
        }
        if *c == Class::nothing() {
            return None;
        }
        let id = *self.ont.class_ids.get(c)?;
        self.search(Goal::ClassNonEmpty(id))
    }

    fn find_countermodel_subclass(&mut self, sub: &Class, sup: &Class) -> Option<Model> {
        if sub == sup || *sub == Class::nothing() || *sup == Class::thing() {
            return None;
        }
        let sub_id = if *sub == Class::thing() {
            None
        } else {
            Some(*self.ont.class_ids.get(sub)?)
        };
        let sup_id = if *sup == Class::nothing() {
            None
        } else {
            Some(*self.ont.class_ids.get(sup)?)
        };
        self.search(Goal::NotSubClass(sub_id, sup_id))
    }

    fn find_countermodel_instance(&mut self, ind: &NamedIndividual, c: &Class) -> Option<Model> {
        if *c == Class::thing() {
            return None;
        }
        if *c == Class::nothing() {
            return self.find_any_model();
        }
        let ind_id = *self.ont.ind_ids.get(&Individual::Named(ind.clone()))?;
        let cls_id = *self.ont.class_ids.get(c)?;
        self.search(Goal::NotInstance(ind_id, cls_id))
    }
}

// ============================================================================
// Core Invariant Checkers
// ============================================================================

#[derive(Default)]
struct CheckCounters {
    ontologies: usize,
    classifications: usize,
    entailments_checked: usize,
    oracle_queries: usize,
    partial_stops_checked: usize,
    monotonic_steps: usize,
    incremental_steps: usize,
}

fn signature_classes(axioms: &[Axiom]) -> Vec<Class> {
    let mut cs: BTreeSet<Class> = axioms
        .iter()
        .flat_map(|a| a.signature())
        .filter_map(|e| match e {
            Entity::Class(c) => Some(c),
            _ => None,
        })
        .collect();
    cs.insert(Class::thing());
    cs.insert(Class::nothing());
    cs.into_iter().collect()
}

fn taxonomy_pairs(
    t: &sparkles_owl::classify::Taxonomy,
    cs: &[Class],
) -> BTreeSet<(String, String)> {
    let names: BTreeSet<&str> = cs.iter().map(|c| c.as_str()).collect();
    let mut out = BTreeSet::new();
    for x in cs {
        if t.is_unsatisfiable(x) {
            out.insert((x.as_str().to_string(), "⊥".to_string()));
            continue;
        }
        let Some(n) = t.node_of(x) else {
            continue;
        };
        for k in std::iter::once(n).chain(t.ancestors(n)) {
            for y in &t.node(k).classes {
                if names.contains(y.as_str()) {
                    out.insert((x.as_str().to_string(), y.as_str().to_string()));
                }
            }
        }
    }
    out
}

/// Checks every entailment in `out` (and optionally `classifier.describe`/`realization`)
/// against the exact finite-model countermodel oracle.
fn assert_sound(
    label: &str,
    axioms: &[Axiom],
    out: &Classification,
    classifier: Option<&Classifier>,
    oracle: &mut Oracle,
    counters: &mut CheckCounters,
) {
    counters.classifications += 1;
    let cs = signature_classes(axioms);

    // Consistency field coherence.
    match out.consistency {
        Consistency::Inconsistent => assert!(
            !out.consistent,
            "[{label}] consistency=Inconsistent but consistent=true\n{}",
            format_axioms(axioms)
        ),
        Consistency::Consistent | Consistency::Unknown => assert!(
            out.consistent,
            "[{label}] consistency={:?} but consistent=false\n{}",
            out.consistency,
            format_axioms(axioms)
        ),
    }

    if !out.consistent {
        counters.entailments_checked += 1;
        if let Some(model) = oracle.find_any_model() {
            panic!(
                "[{label}] SOUNDNESS BUG: reasoner reported INCONSISTENT, but finite model exists!\n\
                 Ontology:\n{}\nCountermodel:\n{}",
                format_axioms(axioms),
                model.format(&oracle.ont)
            );
        }
        assert!(
            out.taxonomy.top().classes.is_empty(),
            "[{label}] inconsistent taxonomy has non-empty top node"
        );
        for c in &cs {
            assert!(
                out.taxonomy.is_unsatisfiable(c),
                "[{label}] inconsistent taxonomy leaves {c:?} satisfiable"
            );
        }
    } else {
        // Check every claimed unsatisfiable class.
        for c in &cs {
            if *c == Class::nothing() {
                continue;
            }
            if out.taxonomy.is_unsatisfiable(c) {
                counters.entailments_checked += 1;
                if let Some(model) = oracle.find_model_with_class(c) {
                    panic!(
                        "[{label}] SOUNDNESS BUG: reasoner marked {c:?} UNSATISFIABLE, \
                         but finite model satisfies it!\nOntology:\n{}\nCountermodel:\n{}",
                        format_axioms(axioms),
                        model.format(&oracle.ont)
                    );
                }
            }
        }

        // Check every claimed subsumption `sub ⊑ sup`.
        for sub in &cs {
            if *sub == Class::nothing() || out.taxonomy.is_unsatisfiable(sub) {
                continue;
            }
            for sup in &cs {
                if sub == sup || *sup == Class::thing() {
                    continue;
                }
                if out.taxonomy.is_subclass(sub, sup) {
                    counters.entailments_checked += 1;
                    if let Some(model) = oracle.find_countermodel_subclass(sub, sup) {
                        panic!(
                            "[{label}] SOUNDNESS BUG: reasoner claimed {} ⊑ {}, \
                             but countermodel refutes it!\nOntology:\n{}\nCountermodel:\n{}",
                            sub.as_str(),
                            sup.as_str(),
                            format_axioms(axioms),
                            model.format(&oracle.ont)
                        );
                    }
                }
            }
        }
    }

    // Check `describe` and `realization` when a classifier is supplied.
    if let Some(k) = classifier {
        if !out.complete_for_taken {
            assert!(
                k.realization().is_none(),
                "[{label}] partial run must not expose realization()"
            );
            for c in &cs {
                if *c != Class::thing() && *c != Class::nothing() {
                    assert!(
                        k.describe(c).is_none(),
                        "[{label}] partial run must not expose describe({c:?})"
                    );
                }
            }
        } else {
            if let Some(real) = k.realization() {
                assert_eq!(
                    real.consistent, out.consistent,
                    "[{label}] realization.consistent disagrees with classification.consistent"
                );
                if real.consistent {
                    for (ind, types) in &real.types {
                        for c in types {
                            if *c == Class::thing() {
                                continue;
                            }
                            counters.entailments_checked += 1;
                            if let Some(model) = oracle.find_countermodel_instance(ind, c) {
                                panic!(
                                    "[{label}] SOUNDNESS BUG: realization claimed {} : {}, \
                                     but countermodel refutes it!\nOntology:\n{}\nCountermodel:\n{}",
                                    ind.as_str(),
                                    c.as_str(),
                                    format_axioms(axioms),
                                    model.format(&oracle.ont)
                                );
                            }
                        }
                    }
                }
            }
            for c in &cs {
                if let Some(desc) = k.describe(c) {
                    assert_eq!(
                        desc.satisfiable,
                        !out.taxonomy.is_unsatisfiable(c),
                        "[{label}] describe({c:?}).satisfiable disagrees with taxonomy"
                    );
                    if out.consistent && desc.satisfiable {
                        for sup in &desc.superclasses {
                            assert!(
                                out.taxonomy.is_subclass(c, sup),
                                "[{label}] describe({c:?}) lists superclass {sup:?} absent from taxonomy"
                            );
                        }
                        for eq in &desc.equivalents {
                            assert!(
                                out.taxonomy.is_subclass(c, eq) && out.taxonomy.is_subclass(eq, c),
                                "[{label}] describe({c:?}) lists equivalent {eq:?} absent from taxonomy"
                            );
                        }
                        for sub in &desc.subclasses {
                            assert!(
                                out.taxonomy.is_subclass(sub, c),
                                "[{label}] describe({c:?}) lists subclass {sub:?} absent from taxonomy"
                            );
                        }
                        for ind in &desc.instances {
                            counters.entailments_checked += 1;
                            if let Some(model) = oracle.find_countermodel_instance(ind, c) {
                                panic!(
                                    "[{label}] SOUNDNESS BUG: describe({}) claimed instance {}, \
                                     but countermodel refutes it!\nOntology:\n{}\nCountermodel:\n{}",
                                    c.as_str(),
                                    ind.as_str(),
                                    format_axioms(axioms),
                                    model.format(&oracle.ont)
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    counters.oracle_queries += oracle.refutation_queries;
    oracle.refutation_queries = 0;
}

/// Checks partial/budgeted classification contract against both the full run and the oracle.
fn assert_partial_contract(
    label: &str,
    axioms: &[Axiom],
    part: &Classification,
    part_classifier: &Classifier,
    full: &Classification,
    oracle: &mut Oracle,
    counters: &mut CheckCounters,
) {
    counters.partial_stops_checked += 1;
    let cs = signature_classes(axioms);

    // Every emitted partial entailment MUST be sound against the finite-model oracle.
    assert_sound(label, axioms, part, Some(part_classifier), oracle, counters);

    // If any axiom was excluded or coverage stopped, `complete` MUST be false.
    if !part_classifier.excluded().is_empty() || part.stats.coverage_stopped {
        assert!(
            !part.complete,
            "[{label}] complete=true despite excluded axioms or stopped coverage\n{}",
            format_axioms(axioms)
        );
    }

    let got = taxonomy_pairs(&part.taxonomy, &cs);
    let want = taxonomy_pairs(&full.taxonomy, &cs);

    // Partial consistency must NEVER contradict the full classification.
    match (full.consistency, part.consistency) {
        (Consistency::Consistent, Consistency::Inconsistent) => panic!(
            "[{label}] partial answer falsely claimed Inconsistent on consistent ontology\n{}",
            format_axioms(axioms)
        ),
        (Consistency::Inconsistent, Consistency::Consistent) => panic!(
            "[{label}] partial answer falsely claimed Consistent on inconsistent ontology\n{}",
            format_axioms(axioms)
        ),
        _ => {}
    }

    // Soundness against full answer (when full is consistent).
    if full.consistent {
        for p in &got {
            if p.1 == "⊥" {
                assert!(
                    want.contains(p),
                    "[{label}] partial answer falsely marks satisfiable class unsatisfiable: {p:?}\n{}",
                    format_axioms(axioms)
                );
            } else {
                let x = Class::new(p.0.clone());
                if !full.taxonomy.is_unsatisfiable(&x) {
                    assert!(
                        want.contains(p),
                        "[{label}] partial answer adds unentailed subsumption: {p:?}\n{}",
                        format_axioms(axioms)
                    );
                }
            }
        }
    }

    if !part.complete_for_taken {
        assert!(
            !part.complete,
            "[{label}] complete=true while complete_for_taken=false"
        );
        let open: BTreeSet<&Class> = part.incomplete.iter().collect();
        match part.consistency {
            Consistency::Inconsistent => {
                assert!(!part.consistent);
                assert!(
                    part.incomplete.is_empty(),
                    "[{label}] inconsistent partial answer left incomplete classes: {:?}",
                    part.incomplete
                );
            }
            Consistency::Unknown => {
                assert!(part.consistent);
                for x in &cs {
                    if *x != Class::thing() && *x != Class::nothing() {
                        assert!(
                            open.contains(x),
                            "[{label}] {x:?} marked complete while consistency is Unknown\n{}",
                            format_axioms(axioms)
                        );
                    }
                }
            }
            Consistency::Consistent => {
                assert!(part.consistent);
                // Every class reported closed (not in `incomplete`) must match the full answer
                // when the full run itself is complete and non-rooted (rooted completeness is
                // not proved, though rooted partial stops always return `Unknown` + all open).
                if full.complete {
                    for x in &cs {
                        if *x == Class::thing() || *x == Class::nothing() || open.contains(x) {
                            continue;
                        }
                        let above = |set: &BTreeSet<(String, String)>| -> Vec<String> {
                            set.iter()
                                .filter(|(a, _)| a == x.as_str())
                                .map(|(_, b)| b.clone())
                                .collect()
                        };
                        assert_eq!(
                            above(&got),
                            above(&want),
                            "[{label}] {x:?} reported closed in partial answer but subsumers differ\n{}",
                            format_axioms(axioms)
                        );
                    }
                }
            }
        }
    }
}

struct MonotonicSnapshot<'a> {
    axioms: &'a [Axiom],
    classification: &'a Classification,
    realization: Option<&'a sparkles_owl::classify::Realization>,
    excluded_empty: bool,
}

/// Checks monotonicity from `prev` to `next` (whose axioms are a superset of `prev.axioms`).
fn assert_monotonic(label: &str, prev: MonotonicSnapshot<'_>, next: MonotonicSnapshot<'_>) {
    // Even if the extended run is incomplete/partial, an already-inconsistent ontology
    // can NEVER become provably Consistent after adding axioms.
    if !prev.classification.consistent {
        assert_ne!(
            next.classification.consistency,
            Consistency::Consistent,
            "[{label}] MONOTONICITY BUG: inconsistent ontology claimed Consistent after adding axiom!\n\
             Before:\n{}\nAfter:\n{}",
            format_axioms(prev.axioms),
            format_axioms(next.axioms)
        );
    }

    // Assert full entailment monotonicity whenever the extended run took all axioms completely.
    if !next.classification.complete
        || !next.classification.complete_for_taken
        || !next.excluded_empty
    {
        return;
    }

    if !prev.classification.consistent {
        assert!(
            !next.classification.consistent
                && next.classification.consistency == Consistency::Inconsistent,
            "[{label}] MONOTONICITY BUG: inconsistent ontology became consistent after adding axiom!\n\
             Before:\n{}\nAfter:\n{}",
            format_axioms(prev.axioms),
            format_axioms(next.axioms)
        );
        return;
    }

    // If extended ontology became inconsistent, all previous entailments hold vacuously.
    if !next.classification.consistent {
        assert_eq!(next.classification.consistency, Consistency::Inconsistent);
        return;
    }

    let prev_cs = signature_classes(prev.axioms);
    for c in &prev_cs {
        if prev.classification.taxonomy.is_unsatisfiable(c) {
            assert!(
                next.classification.taxonomy.is_unsatisfiable(c),
                "[{label}] MONOTONICITY BUG: unsatisfiable class {c:?} became satisfiable after adding axiom!\n\
                 Before:\n{}\nAfter:\n{}",
                format_axioms(prev.axioms),
                format_axioms(next.axioms)
            );
        }
    }

    for sub in &prev_cs {
        for sup in &prev_cs {
            if prev.classification.taxonomy.is_subclass(sub, sup) {
                assert!(
                    next.classification.taxonomy.is_subclass(sub, sup),
                    "[{label}] MONOTONICITY BUG: subsumption {} ⊑ {} retracted after adding axiom!\n\
                     Before:\n{}\nAfter:\n{}",
                    sub.as_str(),
                    sup.as_str(),
                    format_axioms(prev.axioms),
                    format_axioms(next.axioms)
                );
            }
        }
    }

    if let (Some(pr), Some(nr)) = (prev.realization, next.realization)
        && pr.consistent
        && nr.consistent
    {
        let next_map: BTreeMap<&NamedIndividual, BTreeSet<&Class>> = nr
            .types
            .iter()
            .map(|(i, cs)| (i, cs.iter().collect()))
            .collect();
        for (ind, cs) in &pr.types {
            let next_set = next_map.get(ind).unwrap_or_else(|| {
                panic!(
                    "[{label}] MONOTONICITY BUG: individual {ind:?} vanished from realization!\n\
                     Before:\n{}\nAfter:\n{}",
                    format_axioms(prev.axioms),
                    format_axioms(next.axioms)
                )
            });
            for c in cs {
                assert!(
                    next_set.contains(c),
                    "[{label}] MONOTONICITY BUG: realized type {} : {} retracted after adding axiom!\n\
                     Before:\n{}\nAfter:\n{}",
                    ind.as_str(),
                    c.as_str(),
                    format_axioms(prev.axioms),
                    format_axioms(next.axioms)
                );
            }
        }
    }
}

// ============================================================================
// Systematic Tier A / B / C / D Ontology Generators
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum Family {
    /// Tier A: EL++ (subsumption, conjunction, existential, chains, transitivity, self, disjoint)
    TierAEl,
    /// Tier B/H: Horn-SHIQ (universal, inverse, symmetric, functional, at-most-1, domain/range)
    TierBHorn,
    /// Tier C/D: Disjunctive ALCHI (union, complement, global axioms, DisjointUnion, inverses)
    TierDDisjunctive,
    /// Tier D Counting: qualified/unqualified min/max/exact cardinality (0, 1, 2, 3) + inverses
    TierDCounting,
    /// Tier D Rooted: nominals (`OneOf`), `HasValue`, `SameIndividual`, `DifferentIndividuals`, ABox
    TierDNominals,
    /// Role interaction stress: transitive + symmetric + functional + inverse + asymmetric + irreflexive
    RoleInteractions,
    /// Rooted + Counting stress: nominals, sameAs/differentFrom, min/max/exact cardinality, inverses, disjunctions
    RootedCountingSroiq,
    /// Full SROIQ mix combining all constructs simultaneously
    FullSroiqMix,
}

const ALL_FAMILIES: [Family; 8] = [
    Family::TierAEl,
    Family::TierBHorn,
    Family::TierDDisjunctive,
    Family::TierDCounting,
    Family::TierDNominals,
    Family::RoleInteractions,
    Family::RootedCountingSroiq,
    Family::FullSroiqMix,
];

struct Generator {
    rng: Rng,
    family: Family,
    num_classes: usize,
    num_props: usize,
    num_inds: usize,
}

impl Generator {
    fn new(seed: u64, family: Family) -> Self {
        let (num_classes, num_props, num_inds) = match family {
            Family::TierAEl | Family::TierBHorn | Family::TierDDisjunctive => (4, 2, 0),
            Family::TierDCounting | Family::RoleInteractions => (4, 2, 1),
            Family::TierDNominals | Family::RootedCountingSroiq | Family::FullSroiqMix => (4, 2, 3),
        };
        Self {
            rng: Rng::new(seed),
            family,
            num_classes,
            num_props,
            num_inds,
        }
    }

    fn named_class(&mut self) -> Class {
        cls(&format!("C{}", self.rng.below(self.num_classes)))
    }

    fn class_atom(&mut self) -> ClassExpression {
        match self.rng.below(10) {
            0 => Class::thing().into(),
            1 => Class::nothing().into(),
            _ => self.named_class().into(),
        }
    }

    fn prop_expr(&mut self, allow_inv: bool) -> ObjectPropertyExpression {
        let p = prop(&format!("r{}", self.rng.below(self.num_props)));
        if allow_inv && self.rng.chance(35) {
            ObjectPropertyExpression::InverseOf(p)
        } else {
            p.into()
        }
    }

    fn named_ind(&mut self) -> Individual {
        ind(&format!("i{}", self.rng.below(self.num_inds.max(1))))
    }

    fn expr(&mut self, depth: usize) -> ClassExpression {
        if depth == 0 {
            if matches!(
                self.family,
                Family::TierDNominals | Family::RootedCountingSroiq | Family::FullSroiqMix
            ) && self.rng.chance(25)
            {
                return self.nominal_expr();
            }
            return self.class_atom();
        }
        match self.family {
            Family::TierAEl => match self.rng.below(8) {
                0..=2 => ClassExpression::some(self.prop_expr(false), self.expr(depth - 1)),
                3..=4 => ClassExpression::and([self.expr(depth - 1), self.expr(depth - 1)]),
                5 => ClassExpression::ObjectHasSelf(self.prop_expr(false)),
                _ => self.class_atom(),
            },
            Family::TierBHorn => match self.rng.below(10) {
                0..=2 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                3..=4 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                5 => ClassExpression::and([self.expr(depth - 1), self.expr(depth - 1)]),
                6 => ClassExpression::ObjectMaxCardinality(
                    1,
                    self.prop_expr(true),
                    Some(Box::new(self.class_atom())),
                ),
                7 => ClassExpression::ObjectMinCardinality(
                    1,
                    self.prop_expr(true),
                    Some(Box::new(self.class_atom())),
                ),
                _ => self.class_atom(),
            },
            Family::TierDDisjunctive => match self.rng.below(11) {
                0..=2 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                3 => ClassExpression::not(self.expr(depth - 1)),
                4..=5 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                6..=7 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                8 => ClassExpression::and([self.expr(depth - 1), self.expr(depth - 1)]),
                _ => self.class_atom(),
            },
            Family::TierDCounting => match self.rng.below(12) {
                0..=2 => {
                    let k = self.rng.below(3) as u32;
                    let filler = self.rng.chance(70).then(|| Box::new(self.class_atom()));
                    ClassExpression::ObjectMinCardinality(k, self.prop_expr(true), filler)
                }
                3..=5 => {
                    let k = self.rng.below(3) as u32;
                    let filler = self.rng.chance(70).then(|| Box::new(self.class_atom()));
                    ClassExpression::ObjectMaxCardinality(k, self.prop_expr(true), filler)
                }
                6 => {
                    let k = self.rng.below(3) as u32;
                    let filler = self.rng.chance(70).then(|| Box::new(self.class_atom()));
                    ClassExpression::ObjectExactCardinality(k, self.prop_expr(true), filler)
                }
                7 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                8 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                9 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                _ => self.class_atom(),
            },
            Family::TierDNominals => match self.rng.below(11) {
                0..=1 => self.nominal_expr(),
                2 => ClassExpression::ObjectHasValue(self.prop_expr(true), self.named_ind()),
                3..=4 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                5 => ClassExpression::not(self.expr(depth - 1)),
                6 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                7 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                8 => ClassExpression::and([self.expr(depth - 1), self.expr(depth - 1)]),
                _ => self.class_atom(),
            },
            Family::RoleInteractions => match self.rng.below(10) {
                0..=2 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                3..=4 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                5 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                6 => ClassExpression::ObjectHasSelf(self.prop_expr(true)),
                7 => ClassExpression::not(self.class_atom()),
                _ => self.class_atom(),
            },
            Family::RootedCountingSroiq => match self.rng.below(13) {
                0..=1 => {
                    let k = 1 + self.rng.below(2) as u32;
                    ClassExpression::ObjectMaxCardinality(
                        k,
                        self.prop_expr(true),
                        self.rng.chance(70).then(|| Box::new(self.class_atom())),
                    )
                }
                2..=3 => {
                    let k = 1 + self.rng.below(2) as u32;
                    ClassExpression::ObjectMinCardinality(
                        k,
                        self.prop_expr(true),
                        self.rng.chance(70).then(|| Box::new(self.class_atom())),
                    )
                }
                4 => {
                    let k = self.rng.below(3) as u32;
                    ClassExpression::ObjectExactCardinality(
                        k,
                        self.prop_expr(true),
                        self.rng.chance(60).then(|| Box::new(self.class_atom())),
                    )
                }
                5..=6 => self.nominal_expr(),
                7 => ClassExpression::ObjectHasValue(self.prop_expr(true), self.named_ind()),
                8..=9 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                10 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                11 => ClassExpression::not(self.class_atom()),
                _ => self.class_atom(),
            },
            Family::FullSroiqMix => match self.rng.below(14) {
                0..=1 => ClassExpression::or([self.expr(depth - 1), self.expr(depth - 1)]),
                2 => ClassExpression::not(self.expr(depth - 1)),
                3 => ClassExpression::and([self.expr(depth - 1), self.expr(depth - 1)]),
                4..=5 => ClassExpression::some(self.prop_expr(true), self.expr(depth - 1)),
                6..=7 => ClassExpression::all(self.prop_expr(true), self.expr(depth - 1)),
                8 => self.nominal_expr(),
                9 => ClassExpression::ObjectHasValue(self.prop_expr(true), self.named_ind()),
                10 => {
                    let k = self.rng.below(3) as u32;
                    ClassExpression::ObjectMaxCardinality(
                        k,
                        self.prop_expr(true),
                        Some(Box::new(self.class_atom())),
                    )
                }
                11 => {
                    let k = self.rng.below(3) as u32;
                    ClassExpression::ObjectMinCardinality(
                        k,
                        self.prop_expr(true),
                        Some(Box::new(self.class_atom())),
                    )
                }
                12 => ClassExpression::ObjectHasSelf(self.prop_expr(true)),
                _ => self.class_atom(),
            },
        }
    }

    fn nominal_expr(&mut self) -> ClassExpression {
        let count = 1 + self.rng.below(2);
        let mut set = BTreeSet::new();
        for _ in 0..count {
            set.insert(self.named_ind());
        }
        ClassExpression::ObjectOneOf(set)
    }

    fn axiom(&mut self) -> Axiom {
        match self.family {
            Family::TierAEl => match self.rng.below(10) {
                0..=3 => Axiom::sub_class_of(self.named_class(), self.expr(2)),
                4..=5 => Axiom::sub_class_of(self.expr(1), self.named_class()),
                6 => Axiom::equivalent_classes([self.named_class().into(), self.expr(1)]),
                7 => {
                    let a = self.named_class();
                    let b = self.named_class();
                    Axiom::disjoint_classes([a.into(), b.into()])
                }
                8 => ax(AxiomKind::TransitiveObjectProperty(self.prop_expr(false))),
                _ => ax(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(ope("r0")),
                    ope("r1"),
                )),
            },
            Family::TierBHorn => match self.rng.below(12) {
                0..=4 => Axiom::sub_class_of(self.named_class(), self.expr(2)),
                5..=6 => Axiom::sub_class_of(self.expr(1), self.named_class()),
                7 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                8 => ax(AxiomKind::InverseObjectProperties(ope("r0"), ope("r1"))),
                9 => ax(AxiomKind::SymmetricObjectProperty(self.prop_expr(false))),
                10 => ax(AxiomKind::ObjectPropertyRange(
                    self.prop_expr(false),
                    self.named_class().into(),
                )),
                _ => {
                    let a = self.named_class();
                    let b = self.named_class();
                    Axiom::disjoint_classes([a.into(), b.into()])
                }
            },
            Family::TierDDisjunctive => match self.rng.below(12) {
                0..=4 => Axiom::sub_class_of(self.named_class(), self.expr(2)),
                5..=7 => Axiom::sub_class_of(self.expr(1), self.expr(1)),
                8 => Axiom::equivalent_classes([self.named_class().into(), self.expr(1)]),
                9 => {
                    let a = self.named_class();
                    let b = self.named_class();
                    Axiom::disjoint_classes([a.into(), b.into()])
                }
                10 => ax(AxiomKind::DisjointUnion(
                    self.named_class(),
                    Multiset::from(vec![self.named_class().into(), self.named_class().into()]),
                )),
                _ => ax(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(self.prop_expr(true)),
                    self.prop_expr(false),
                )),
            },
            Family::TierDCounting => match self.rng.below(12) {
                0..=5 => Axiom::sub_class_of(self.named_class(), self.expr(1)),
                6..=7 => Axiom::sub_class_of(self.expr(1), self.named_class()),
                8 => Axiom::equivalent_classes([self.named_class().into(), self.expr(1)]),
                9 => {
                    let a = self.named_class();
                    let b = self.named_class();
                    Axiom::disjoint_classes([a.into(), b.into()])
                }
                10 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                _ => ax(AxiomKind::InverseFunctionalObjectProperty(
                    self.prop_expr(false),
                )),
            },
            Family::TierDNominals => match self.rng.below(14) {
                0..=3 => Axiom::sub_class_of(self.named_class(), self.expr(1)),
                4..=5 => Axiom::sub_class_of(self.expr(1), self.expr(1)),
                6..=7 => ax(AxiomKind::ClassAssertion(self.expr(1), self.named_ind())),
                8 => ax(AxiomKind::ObjectPropertyAssertion(
                    self.prop_expr(false),
                    self.named_ind(),
                    self.named_ind(),
                )),
                9 => ax(AxiomKind::NegativeObjectPropertyAssertion(
                    self.prop_expr(false),
                    self.named_ind(),
                    self.named_ind(),
                )),
                10 => {
                    let a = self.named_ind();
                    let b = self.named_ind();
                    ax(AxiomKind::SameIndividual([a, b].into_iter().collect()))
                }
                11 => {
                    let a = self.named_ind();
                    let b = self.named_ind();
                    if a != b {
                        ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![a, b])))
                    } else {
                        Axiom::disjoint_classes([
                            self.named_class().into(),
                            self.named_class().into(),
                        ])
                    }
                }
                12 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                _ => {
                    Axiom::disjoint_classes([self.named_class().into(), self.named_class().into()])
                }
            },
            Family::RoleInteractions => match self.rng.below(18) {
                0..=3 => Axiom::sub_class_of(self.named_class(), self.expr(1)),
                4..=5 => Axiom::sub_class_of(self.expr(1), self.named_class()),
                6 => ax(AxiomKind::TransitiveObjectProperty(self.prop_expr(false))),
                7 => ax(AxiomKind::SymmetricObjectProperty(self.prop_expr(false))),
                8 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                9 => ax(AxiomKind::InverseFunctionalObjectProperty(
                    self.prop_expr(false),
                )),
                10 => ax(AxiomKind::InverseObjectProperties(ope("r0"), ope("r1"))),
                11 => ax(AxiomKind::IrreflexiveObjectProperty(self.prop_expr(false))),
                12 => ax(AxiomKind::AsymmetricObjectProperty(self.prop_expr(false))),
                13 => ax(AxiomKind::DisjointObjectProperties(Multiset::from(vec![
                    ope("r0"),
                    ope("r1"),
                ]))),
                14 => ax(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Chain(vec![ope("r0"), ope("r1")]),
                    ope("r0"),
                )),
                15 => ax(AxiomKind::ObjectPropertyDomain(
                    self.prop_expr(false),
                    self.named_class().into(),
                )),
                16 => ax(AxiomKind::ObjectPropertyRange(
                    self.prop_expr(false),
                    self.named_class().into(),
                )),
                _ => Axiom::sub_class_of(
                    self.named_class(),
                    ClassExpression::some(ObjectProperty::top(), self.named_class()),
                ),
            },
            Family::RootedCountingSroiq => match self.rng.below(16) {
                0..=4 => Axiom::sub_class_of(self.named_class(), self.expr(1)),
                5..=7 => Axiom::sub_class_of(self.expr(1), self.expr(1)),
                8..=9 => ax(AxiomKind::ClassAssertion(self.expr(1), self.named_ind())),
                10 => ax(AxiomKind::ObjectPropertyAssertion(
                    self.prop_expr(true),
                    self.named_ind(),
                    self.named_ind(),
                )),
                11 => ax(AxiomKind::SameIndividual(
                    [self.named_ind(), self.named_ind()].into_iter().collect(),
                )),
                12 => {
                    let a = self.named_ind();
                    let b = self.named_ind();
                    ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![a, b])))
                }
                13 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                14 => ax(AxiomKind::InverseFunctionalObjectProperty(
                    self.prop_expr(false),
                )),
                _ => {
                    Axiom::disjoint_classes([self.named_class().into(), self.named_class().into()])
                }
            },
            Family::FullSroiqMix => match self.rng.below(20) {
                0..=4 => Axiom::sub_class_of(self.named_class(), self.expr(1)),
                5..=7 => Axiom::sub_class_of(self.expr(1), self.expr(1)),
                8 => {
                    Axiom::disjoint_classes([self.named_class().into(), self.named_class().into()])
                }
                9 => ax(AxiomKind::ClassAssertion(self.expr(1), self.named_ind())),
                10 => ax(AxiomKind::ObjectPropertyAssertion(
                    self.prop_expr(false),
                    self.named_ind(),
                    self.named_ind(),
                )),
                11 => ax(AxiomKind::NegativeObjectPropertyAssertion(
                    self.prop_expr(false),
                    self.named_ind(),
                    self.named_ind(),
                )),
                12 => ax(AxiomKind::SameIndividual(
                    [self.named_ind(), self.named_ind()].into_iter().collect(),
                )),
                13 => {
                    let a = self.named_ind();
                    let b = self.named_ind();
                    ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![a, b])))
                }
                14 => ax(AxiomKind::FunctionalObjectProperty(self.prop_expr(false))),
                15 => ax(AxiomKind::InverseFunctionalObjectProperty(
                    self.prop_expr(false),
                )),
                16 => ax(AxiomKind::SymmetricObjectProperty(self.prop_expr(false))),
                17 => ax(AxiomKind::TransitiveObjectProperty(self.prop_expr(false))),
                18 => ax(AxiomKind::InverseObjectProperties(ope("r0"), ope("r1"))),
                _ => ax(AxiomKind::ObjectPropertyRange(
                    self.prop_expr(false),
                    self.named_class().into(),
                )),
            },
        }
    }

    fn ontology(&mut self, len: usize) -> Vec<Axiom> {
        let mut out = Vec::with_capacity(len + self.num_classes);
        // Declare all classes so the taxonomy signature is stable and predictable.
        for i in 0..self.num_classes {
            out.push(ax(AxiomKind::Declaration(Entity::Class(cls(&format!(
                "C{i}"
            ))))));
        }
        for _ in 0..len {
            let a = self.axiom();
            if !out.contains(&a) {
                out.push(a);
            }
        }
        out
    }
}

/// Curated + combinatorial micro-ontologies exercising known tricky OWL 2 Tier A-D patterns.
fn curated_ontologies() -> Vec<(&'static str, Vec<Axiom>)> {
    vec![
        (
            "disjunctive_case_analysis",
            vec![
                Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
                Axiom::sub_class_of(cls("B"), cls("D")),
                Axiom::sub_class_of(cls("C"), cls("D")),
                Axiom::disjoint_classes([ce("A"), ce("B")]),
            ],
        ),
        (
            "global_complement_and_union",
            vec![
                ax(AxiomKind::Declaration(Entity::Class(cls("A")))),
                Axiom::sub_class_of(ClassExpression::not(ce("B")), cls("C")),
                Axiom::sub_class_of(cls("B"), cls("D")),
                Axiom::sub_class_of(cls("C"), cls("D")),
            ],
        ),
        (
            "universal_inverse_disjunction",
            vec![
                Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("B"))),
                Axiom::sub_class_of(
                    cls("B"),
                    ClassExpression::all(inv("r"), ClassExpression::or([ce("C"), ce("E")])),
                ),
                Axiom::disjoint_classes([ce("A"), ce("E")]),
            ],
        ),
        (
            "cardinality_predecessor_and_successor",
            vec![
                Axiom::sub_class_of(cls("B"), ClassExpression::some(ope("r"), cls("A"))),
                Axiom::sub_class_of(cls("A"), ClassExpression::some(inv("r"), cls("C"))),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMaxCardinality(2, inv("r"), Some(Box::new(ce("F")))),
                ),
                Axiom::sub_class_of(cls("B"), cls("F")),
                Axiom::sub_class_of(cls("C"), cls("F")),
                Axiom::disjoint_classes([ce("B"), ce("C")]),
                Axiom::equivalent_classes([
                    ce("D"),
                    ClassExpression::and([
                        ce("A"),
                        ClassExpression::ObjectExactCardinality(
                            2,
                            inv("r"),
                            Some(Box::new(ce("F"))),
                        ),
                    ]),
                ]),
                Axiom::equivalent_classes([ce("E"), ClassExpression::some(ope("r"), cls("D"))]),
            ],
        ),
        (
            "cardinality_pigeonhole_unsat",
            vec![
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMinCardinality(2, ope("r"), Some(Box::new(ce("B")))),
                ),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMaxCardinality(1, ope("r"), Some(Box::new(ce("C")))),
                ),
                Axiom::sub_class_of(cls("B"), cls("C")),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "cardinality_merge_disjoint_unsat",
            vec![
                Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("B"))),
                Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("C"))),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMaxCardinality(1, ope("r"), None),
                ),
                Axiom::disjoint_classes([ce("B"), ce("C")]),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "nominal_same_as_and_disjunction",
            vec![
                ax(AxiomKind::SameIndividual(
                    [ind("a"), ind("b")].into_iter().collect(),
                )),
                ax(AxiomKind::ClassAssertion(
                    ClassExpression::or([ce("B"), ce("C")]),
                    ind("a"),
                )),
                Axiom::sub_class_of(cls("B"), cls("D")),
                Axiom::sub_class_of(cls("C"), cls("D")),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectHasValue(ope("r"), ind("b")),
                ),
                Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("D")), cls("E")),
            ],
        ),
        (
            "nominal_functional_different_inconsistent",
            vec![
                ax(AxiomKind::FunctionalObjectProperty(ope("r"))),
                ax(AxiomKind::ObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("b"),
                )),
                ax(AxiomKind::ObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("c"),
                )),
                ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                    ind("b"),
                    ind("c"),
                ]))),
                Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
            ],
        ),
        (
            "nominal_closed_domain_pigeonhole_inconsistent",
            vec![
                Axiom::sub_class_of(
                    Class::thing(),
                    ClassExpression::ObjectOneOf([ind("a"), ind("b")].into_iter().collect()),
                ),
                ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                    ind("a"),
                    ind("b"),
                    ind("c"),
                ]))),
            ],
        ),
        (
            "nominal_conditional_not_leaked",
            vec![
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::some(
                        ope("r"),
                        ClassExpression::ObjectOneOf([ind("o")].into_iter().collect()),
                    ),
                ),
                Axiom::sub_class_of(cls("A"), ClassExpression::all(ope("r"), cls("B"))),
                Axiom::sub_class_of(
                    cls("E"),
                    ClassExpression::some(
                        ope("r"),
                        ClassExpression::ObjectOneOf([ind("o")].into_iter().collect()),
                    ),
                ),
                Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("B")), cls("F")),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "transitive_symmetric_universal_disjunction",
            vec![
                ax(AxiomKind::TransitiveObjectProperty(ope("r"))),
                ax(AxiomKind::SymmetricObjectProperty(ope("r"))),
                Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("B"))),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::all(ope("r"), ClassExpression::or([ce("C"), ce("D")])),
                ),
                Axiom::sub_class_of(cls("C"), cls("E")),
                Axiom::sub_class_of(cls("D"), cls("E")),
                Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("E")), cls("F")),
            ],
        ),
        (
            "self_irreflexive_and_disjunction",
            vec![
                ax(AxiomKind::IrreflexiveObjectProperty(ope("r"))),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::or([ClassExpression::ObjectHasSelf(ope("r")), ce("B")]),
                ),
                Axiom::sub_class_of(cls("C"), ClassExpression::ObjectHasSelf(ope("r"))),
            ],
        ),
        (
            "asymmetric_symmetric_edge_inconsistent",
            vec![
                ax(AxiomKind::SymmetricObjectProperty(ope("r"))),
                ax(AxiomKind::AsymmetricObjectProperty(ope("r"))),
                ax(AxiomKind::ObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("b"),
                )),
                Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
            ],
        ),
        (
            "disjoint_union_and_chain",
            vec![
                ax(AxiomKind::DisjointUnion(
                    cls("U"),
                    Multiset::from(vec![ce("A"), ce("B")]),
                )),
                ax(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Chain(vec![ope("r0"), ope("r1")]),
                    ope("r0"),
                )),
                Axiom::sub_class_of(cls("X"), ClassExpression::some(ope("r0"), cls("Y"))),
                Axiom::sub_class_of(cls("Y"), ClassExpression::some(ope("r1"), cls("A"))),
                Axiom::sub_class_of(ClassExpression::some(ope("r0"), cls("U")), cls("Z")),
            ],
        ),
        (
            "negative_property_assertion_and_same_as",
            vec![
                ax(AxiomKind::ObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("b"),
                )),
                ax(AxiomKind::NegativeObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("c"),
                )),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectOneOf([ind("b"), ind("c")].into_iter().collect()),
                ),
                ax(AxiomKind::ClassAssertion(ce("A"), ind("c"))),
                ax(AxiomKind::SameIndividual(
                    [ind("b"), ind("c")].into_iter().collect(),
                )),
            ],
        ),
        (
            "duplicate_disjoint_classes",
            vec![
                ax(AxiomKind::DisjointClasses(Multiset::from(vec![
                    ce("A"),
                    ce("A"),
                ]))),
                Axiom::sub_class_of(cls("B"), ClassExpression::or([ce("A"), ce("C")])),
            ],
        ),
        (
            "conditional_nominal_merge_no_leak",
            vec![
                Axiom::sub_class_of(
                    cls("X"),
                    ClassExpression::and([
                        ClassExpression::ObjectHasValue(ope("r"), ind("a")),
                        ClassExpression::ObjectHasValue(ope("r"), ind("b")),
                        ClassExpression::ObjectMaxCardinality(1, ope("r"), None),
                    ]),
                ),
                ax(AxiomKind::ClassAssertion(ce("P"), ind("a"))),
                Axiom::sub_class_of(
                    cls("Y"),
                    ClassExpression::ObjectHasValue(ope("s"), ind("b")),
                ),
                Axiom::sub_class_of(ClassExpression::some(ope("s"), cls("P")), cls("Q")),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "nominal_cardinality_squeeze_with_same_as",
            vec![
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMinCardinality(2, ope("r"), None),
                ),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::all(
                        ope("r"),
                        ClassExpression::ObjectOneOf([ind("a"), ind("b")].into_iter().collect()),
                    ),
                ),
                ax(AxiomKind::SameIndividual(
                    [ind("a"), ind("b")].into_iter().collect(),
                )),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "nominal_cardinality_satisfiable_without_same_as",
            vec![
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::ObjectMinCardinality(2, ope("r"), None),
                ),
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::all(
                        ope("r"),
                        ClassExpression::ObjectOneOf([ind("a"), ind("b")].into_iter().collect()),
                    ),
                ),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "cardinality_zero_bounds",
            vec![
                Axiom::sub_class_of(
                    ClassExpression::ObjectMinCardinality(0, ope("r"), Some(Box::new(ce("A")))),
                    cls("B"),
                ),
                Axiom::sub_class_of(
                    cls("C"),
                    ClassExpression::ObjectMaxCardinality(0, ope("r"), Some(Box::new(ce("D")))),
                ),
                Axiom::sub_class_of(cls("C"), ClassExpression::some(ope("r"), cls("D"))),
                Axiom::sub_class_of(
                    cls("E"),
                    ClassExpression::ObjectExactCardinality(0, ope("r"), Some(Box::new(ce("D")))),
                ),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "exact_cardinality_on_lhs_disjunction",
            vec![
                Axiom::sub_class_of(
                    ClassExpression::ObjectExactCardinality(1, ope("r"), Some(Box::new(ce("A")))),
                    cls("B"),
                ),
                Axiom::sub_class_of(cls("C"), ClassExpression::some(ope("r"), cls("A"))),
                Axiom::sub_class_of(
                    cls("C"),
                    ClassExpression::ObjectMaxCardinality(1, ope("r"), Some(Box::new(ce("A")))),
                ),
                Axiom::sub_class_of(cls("D"), ClassExpression::or([ce("C"), ce("B")])),
            ],
        ),
        (
            "top_bottom_object_properties_tier_d",
            vec![
                Axiom::sub_class_of(
                    cls("A"),
                    ClassExpression::some(ObjectProperty::bottom(), cls("B")),
                ),
                Axiom::sub_class_of(
                    cls("C"),
                    ClassExpression::all(
                        ObjectProperty::top(),
                        ClassExpression::or([ce("D"), ce("E")]),
                    ),
                ),
                Axiom::sub_class_of(cls("D"), cls("F")),
                Axiom::sub_class_of(cls("E"), cls("F")),
                ax(AxiomKind::Declaration(Entity::Class(cls("G")))),
            ],
        ),
        (
            "duplicate_different_individuals_inconsistent",
            vec![
                ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                    ind("a"),
                    ind("a"),
                ]))),
                Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
            ],
        ),
        (
            "duplicate_disjoint_union",
            vec![
                ax(AxiomKind::DisjointUnion(
                    cls("U"),
                    Multiset::from(vec![ce("A"), ce("A")]),
                )),
                Axiom::sub_class_of(cls("B"), ClassExpression::or([ce("U"), ce("C")])),
            ],
        ),
        (
            "subprop_inverse_negative_assertion_inconsistent",
            vec![
                ax(AxiomKind::ObjectPropertyAssertion(
                    ope("r"),
                    ind("a"),
                    ind("b"),
                )),
                ax(AxiomKind::InverseObjectProperties(ope("r"), ope("s"))),
                ax(AxiomKind::NegativeObjectPropertyAssertion(
                    ope("s"),
                    ind("b"),
                    ind("a"),
                )),
                Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
            ],
        ),
        (
            "symmetric_functional_transitive_irreflexive",
            vec![
                ax(AxiomKind::SymmetricObjectProperty(ope("r"))),
                ax(AxiomKind::FunctionalObjectProperty(ope("r"))),
                ax(AxiomKind::TransitiveObjectProperty(ope("r"))),
                ax(AxiomKind::IrreflexiveObjectProperty(ope("s"))),
                ax(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(ope("r")),
                    ope("s"),
                )),
                Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("B"))),
                Axiom::sub_class_of(cls("Z"), ClassExpression::or([ce("Z1"), ce("Z2")])),
            ],
        ),
        (
            "object_one_of_on_lhs_disjunction",
            vec![
                Axiom::sub_class_of(
                    ClassExpression::ObjectOneOf([ind("a")].into_iter().collect()),
                    ClassExpression::or([ce("B"), ce("C")]),
                ),
                Axiom::sub_class_of(cls("B"), cls("D")),
                Axiom::sub_class_of(cls("C"), cls("D")),
                Axiom::sub_class_of(
                    cls("E"),
                    ClassExpression::ObjectHasValue(ope("r"), ind("a")),
                ),
                Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("D")), cls("F")),
            ],
        ),
    ]
}

// ============================================================================
// Test 1: Oracle Self-Check (validating exact OWL 2 Direct Semantics)
// ============================================================================

#[test]
fn oracle_self_check() {
    // 1. Subsumption soundness & countermodel discovery
    let ax1 = vec![
        Axiom::sub_class_of(cls("A"), ClassExpression::or([ce("B"), ce("C")])),
        Axiom::sub_class_of(cls("B"), cls("D")),
        Axiom::sub_class_of(cls("C"), cls("D")),
    ];
    let mut o1 = Oracle::new(&ax1);
    assert!(o1.find_any_model().is_some());
    assert!(
        o1.find_countermodel_subclass(&cls("A"), &cls("D"))
            .is_none()
    );
    assert!(
        o1.find_countermodel_subclass(&cls("A"), &cls("B"))
            .is_some()
    );

    // 2. Pigeonhole inconsistency on 2-nominal closed universe vs 3 distinct individuals
    let ax2 = vec![
        Axiom::sub_class_of(
            Class::thing(),
            ClassExpression::ObjectOneOf([ind("a"), ind("b")].into_iter().collect()),
        ),
        ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
            ind("a"),
            ind("b"),
            ind("c"),
        ]))),
    ];
    let mut o2 = Oracle::new(&ax2);
    assert!(o2.find_any_model().is_none());

    // 3. Cardinality >= 2 vs <= 1 on same role
    let ax3 = vec![
        Axiom::sub_class_of(
            cls("A"),
            ClassExpression::ObjectMinCardinality(2, ope("r"), None),
        ),
        Axiom::sub_class_of(
            cls("A"),
            ClassExpression::ObjectMaxCardinality(1, ope("r"), None),
        ),
    ];
    let mut o3 = Oracle::new(&ax3);
    assert!(o3.find_any_model().is_some());
    assert!(o3.find_model_with_class(&cls("A")).is_none());

    // 4. Duplicate DisjointClasses(:A :A) makes :A unsatisfiable
    let ax4 = vec![ax(AxiomKind::DisjointClasses(Multiset::from(vec![
        ce("A"),
        ce("A"),
    ])))];
    let mut o4 = Oracle::new(&ax4);
    assert!(o4.find_any_model().is_some());
    assert!(o4.find_model_with_class(&cls("A")).is_none());

    // 5. SameIndividual propagates class assertions; countermodel exists for unentailed class
    let ax5 = vec![
        ax(AxiomKind::SameIndividual(
            [ind("a"), ind("b")].into_iter().collect(),
        )),
        ax(AxiomKind::ClassAssertion(ce("C"), ind("a"))),
        ax(AxiomKind::Declaration(Entity::Class(cls("D")))),
    ];
    let mut o5 = Oracle::new(&ax5);
    assert!(
        o5.find_countermodel_instance(&NamedIndividual::new(format!("{EX}b")), &cls("C"))
            .is_none()
    );
    assert!(
        o5.find_countermodel_instance(&NamedIndividual::new(format!("{EX}b")), &cls("D"))
            .is_some()
    );
}

// ============================================================================
// Test 2: Soundness across Curated Tier A/B/C/D Ontologies & Execution Modes
// ============================================================================

#[test]
fn soundness_curated_tier_a_to_d() {
    let mut counters = CheckCounters::default();
    let modes = [
        (
            "default_1t",
            Limits {
                threads: 1,
                ..Limits::default()
            },
        ),
        (
            "default_2t",
            Limits {
                threads: 2,
                ..Limits::default()
            },
        ),
        (
            "eager_1t",
            Limits {
                threads: 1,
                expansion: Expansion::Eager,
                ..Limits::default()
            },
        ),
        (
            "el_only",
            Limits {
                threads: 1,
                el_only: true,
                ..Limits::default()
            },
        ),
    ];

    for (name, axioms) in curated_ontologies() {
        counters.ontologies += 1;
        let mut oracle = Oracle::new(&axioms);
        let mut baseline_tax = None;
        let mut baseline_cons = None;

        for (mode_name, limits) in &modes {
            let mut k = Classifier::of(&axioms);
            let out = k.classify(limits).unwrap();
            let label = format!("{name}/{mode_name}");
            assert_sound(&label, &axioms, &out, Some(&k), &mut oracle, &mut counters);

            // `default_1t`, `default_2t`, and `eager_1t` must agree on consistency and taxonomy.
            if !limits.el_only {
                if let (Some(bt), Some(bc)) = (&baseline_tax, baseline_cons) {
                    assert_eq!(
                        out.consistent, bc,
                        "[{label}] consistency differs across threads/expansion"
                    );
                    assert_eq!(
                        &out.taxonomy, bt,
                        "[{label}] taxonomy differs across threads/expansion"
                    );
                } else {
                    // Spot-check key ground-truth expectations on curated patterns.
                    match name {
                        "disjunctive_case_analysis" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_subclass(&cls("A"), &cls("C")));
                            assert!(out.taxonomy.is_subclass(&cls("A"), &cls("D")));
                        }
                        "cardinality_predecessor_and_successor" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_subclass(&cls("B"), &cls("E")));
                        }
                        "cardinality_pigeonhole_unsat" | "cardinality_merge_disjoint_unsat" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_unsatisfiable(&cls("A")));
                        }
                        "nominal_same_as_and_disjunction" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_subclass(&cls("A"), &cls("E")));
                        }
                        "nominal_functional_different_inconsistent"
                        | "nominal_closed_domain_pigeonhole_inconsistent"
                        | "asymmetric_symmetric_edge_inconsistent"
                        | "negative_property_assertion_and_same_as"
                        | "duplicate_different_individuals_inconsistent"
                        | "subprop_inverse_negative_assertion_inconsistent" => {
                            assert!(!out.consistent, "[{label}] expected inconsistent");
                        }
                        "conditional_nominal_merge_no_leak" => {
                            assert!(out.consistent);
                            assert!(!out.taxonomy.is_subclass(&cls("Y"), &cls("Q")));
                        }
                        "nominal_cardinality_squeeze_with_same_as" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_unsatisfiable(&cls("A")));
                        }
                        "nominal_cardinality_satisfiable_without_same_as" => {
                            assert!(out.consistent);
                            assert!(!out.taxonomy.is_unsatisfiable(&cls("A")));
                        }
                        "duplicate_disjoint_classes" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_unsatisfiable(&cls("A")));
                            assert!(out.taxonomy.is_subclass(&cls("B"), &cls("C")));
                        }
                        "duplicate_disjoint_union" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_unsatisfiable(&cls("A")));
                            assert!(out.taxonomy.is_unsatisfiable(&cls("U")));
                            assert!(out.taxonomy.is_subclass(&cls("B"), &cls("C")));
                        }
                        "symmetric_functional_transitive_irreflexive" => {
                            // `Transitive(r)` makes `r` and its superproperty `s` non-simple,
                            // violating OWL 2 DL global restrictions on `Functional(r)` and
                            // `Irreflexive(s)`. The reasoner must either exclude the non-simple
                            // axioms (and report `complete == false`) or prove `A` unsatisfiable.
                            assert!(out.consistent);
                            if out.complete {
                                assert!(
                                    out.taxonomy.is_unsatisfiable(&cls("A")),
                                    "[{label}] reported complete=true (excluded={:?}) without proving A unsatisfiable",
                                    k.excluded()
                                );
                            } else {
                                assert!(
                                    !k.excluded().is_empty(),
                                    "[{label}] complete=false but excluded is empty"
                                );
                            }
                        }
                        "object_one_of_on_lhs_disjunction" => {
                            assert!(out.consistent);
                            assert!(out.taxonomy.is_subclass(&cls("E"), &cls("F")));
                        }
                        _ => {}
                    }
                    baseline_tax = Some(out.taxonomy.clone());
                    baseline_cons = Some(out.consistent);
                }
            }
        }
    }

    assert!(counters.ontologies >= 27);
    assert!(counters.entailments_checked > 0);
    if std::env::var_os("OWL_MC_STATS").is_some() {
        eprintln!(
            "curated: ontologies={} classifications={} entailments={} oracle_queries={}",
            counters.ontologies,
            counters.classifications,
            counters.entailments_checked,
            counters.oracle_queries,
        );
    }
}

// ============================================================================
// Test 3: Seeded Differential Bounded Model Check across All 7 Families
// ============================================================================

#[test]
fn soundness_seeded_bounded_model_check() {
    let mut counters = CheckCounters::default();
    let mut seen_tiers = BTreeSet::new();
    let mut inconsistent_found = 0usize;
    let mut unsat_found = 0usize;
    let mut realized_checked = 0usize;

    let seeds_per_family: usize = std::env::var("OWL_MC_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(32);
    let limits_cautious = Limits {
        threads: 1,
        ..Limits::default()
    };
    let limits_eager = Limits {
        threads: 1,
        expansion: Expansion::Eager,
        ..Limits::default()
    };

    for (fi, &family) in ALL_FAMILIES.iter().enumerate() {
        for seed_idx in 0..seeds_per_family {
            let seed = ((fi as u64 + 1) << 32) ^ (seed_idx as u64 + 0x5150_7A1D);
            let mut ont_gen = Generator::new(seed, family);
            let len = 5 + ont_gen.rng.below(6);
            let axioms = ont_gen.ontology(len);

            counters.ontologies += 1;
            let mut oracle = Oracle::new(&axioms);

            let mut k1 = Classifier::of(&axioms);
            let out1 = k1.classify(&limits_cautious).unwrap();
            seen_tiers.insert(out1.stats.tier);
            if !out1.consistent {
                inconsistent_found += 1;
            } else {
                unsat_found += out1.taxonomy.unsatisfiable().count();
            }
            if let Some(real) = k1.realization() {
                realized_checked += real.types.len();
            }

            let label = format!("{family:?}#seed={seed_idx}");
            assert_sound(
                &label,
                &axioms,
                &out1,
                Some(&k1),
                &mut oracle,
                &mut counters,
            );

            // Also verify Eager expansion agrees and is sound on every 3rd ontology.
            if seed_idx % 3 == 0 {
                let mut k2 = Classifier::of(&axioms);
                let out2 = k2.classify(&limits_eager).unwrap();
                assert_sound(
                    &format!("{label}/eager"),
                    &axioms,
                    &out2,
                    Some(&k2),
                    &mut oracle,
                    &mut counters,
                );
                if out1.complete && out2.complete {
                    assert_eq!(
                        out1.consistent,
                        out2.consistent,
                        "[{label}] Cautious vs Eager consistency mismatch\n{}",
                        format_axioms(&axioms)
                    );
                    assert_eq!(
                        out1.taxonomy,
                        out2.taxonomy,
                        "[{label}] Cautious vs Eager taxonomy mismatch\n{}",
                        format_axioms(&axioms)
                    );
                }
            }
        }
    }

    assert!(seen_tiers.contains(&Tier::El), "never exercised Tier::El");
    assert!(
        seen_tiers.contains(&Tier::Horn),
        "never exercised Tier::Horn"
    );
    assert!(
        seen_tiers.contains(&Tier::Disjunctive),
        "never exercised Tier::Disjunctive"
    );
    assert!(
        inconsistent_found > 0,
        "generator produced no inconsistent ontologies"
    );
    assert!(
        unsat_found > 0,
        "generator produced no unsatisfiable classes"
    );
    assert!(
        realized_checked > 0,
        "generator exercised no individual realizations"
    );
    assert_eq!(counters.ontologies, ALL_FAMILIES.len() * seeds_per_family);
    if std::env::var_os("OWL_MC_STATS").is_some() {
        eprintln!(
            "seeded_bmc: ontologies={} classifications={} entailments={} oracle_queries={} unsat={} inconsistent={} realized={}",
            counters.ontologies,
            counters.classifications,
            counters.entailments_checked,
            counters.oracle_queries,
            unsat_found,
            inconsistent_found,
            realized_checked,
        );
    }
}

// ============================================================================
// Test 4: Monotonicity Under Axiom Addition (Across All Tiers & Transitions)
// ============================================================================

#[test]
fn monotonicity_under_axiom_addition() {
    let mut counters = CheckCounters::default();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };

    // 1. Seeded chains within each family (adding 1 axiom at a time, 8 steps per chain).
    for (fi, &family) in ALL_FAMILIES.iter().enumerate() {
        for chain_idx in 0..8usize {
            let seed = ((fi as u64 + 100) << 32) ^ (chain_idx as u64 + 0xBEEF_1234);
            let mut ont_gen = Generator::new(seed, family);
            let mut axioms: Vec<Axiom> = (0..ont_gen.num_classes)
                .map(|i| ax(AxiomKind::Declaration(Entity::Class(cls(&format!("C{i}"))))))
                .collect();

            let mut prev_k = Classifier::of(&axioms);
            let mut prev_out = prev_k.classify(&limits).unwrap();
            let mut prev_real = prev_k.realization();

            for step in 0..8usize {
                let next_ax = ont_gen.axiom();
                if axioms.contains(&next_ax) {
                    continue;
                }
                let prev_axioms = axioms.clone();
                axioms.push(next_ax);

                let mut next_k = Classifier::of(&axioms);
                let next_out = next_k.classify(&limits).unwrap();
                let next_real = next_k.realization();
                let label = format!("mono/{family:?}#chain={chain_idx}/step={step}");

                let mut oracle = Oracle::new(&axioms);
                assert_sound(
                    &label,
                    &axioms,
                    &next_out,
                    Some(&next_k),
                    &mut oracle,
                    &mut counters,
                );
                assert_monotonic(
                    &label,
                    MonotonicSnapshot {
                        axioms: &prev_axioms,
                        classification: &prev_out,
                        realization: prev_real.as_ref(),
                        excluded_empty: true,
                    },
                    MonotonicSnapshot {
                        axioms: &axioms,
                        classification: &next_out,
                        realization: next_real.as_ref(),
                        excluded_empty: next_k.excluded().is_empty(),
                    },
                );
                counters.monotonic_steps += 1;

                prev_out = next_out;
                prev_real = next_real;
                if !prev_out.consistent {
                    // Add one more axiom to verify inconsistency stays monotonic.
                    let extra = ont_gen.axiom();
                    if !axioms.contains(&extra) {
                        let before = axioms.clone();
                        axioms.push(extra);
                        let mut k_after = Classifier::of(&axioms);
                        let out_after = k_after.classify(&limits).unwrap();
                        let real_after = k_after.realization();
                        assert_monotonic(
                            &format!("{label}/post-inconsistent"),
                            MonotonicSnapshot {
                                axioms: &before,
                                classification: &prev_out,
                                realization: None,
                                excluded_empty: true,
                            },
                            MonotonicSnapshot {
                                axioms: &axioms,
                                classification: &out_after,
                                realization: real_after.as_ref(),
                                excluded_empty: k_after.excluded().is_empty(),
                            },
                        );
                        counters.monotonic_steps += 1;
                    }
                    break;
                }
            }
        }
    }

    // 2. Explicit cross-tier escalation chain: EL -> Horn -> Disjunctive -> Counting -> Rooted.
    let escalation_steps: Vec<Axiom> = vec![
        ax(AxiomKind::Declaration(Entity::Class(cls("A")))),
        ax(AxiomKind::Declaration(Entity::Class(cls("B")))),
        ax(AxiomKind::Declaration(Entity::Class(cls("C")))),
        ax(AxiomKind::Declaration(Entity::Class(cls("D")))),
        ax(AxiomKind::Declaration(Entity::Class(cls("E")))),
        // EL
        Axiom::sub_class_of(cls("A"), ClassExpression::some(ope("r"), cls("B"))),
        Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("C")), cls("D")),
        // Horn
        Axiom::sub_class_of(cls("A"), ClassExpression::all(ope("r"), cls("C"))),
        ax(AxiomKind::FunctionalObjectProperty(ope("r"))),
        // Disjunctive
        Axiom::sub_class_of(cls("D"), ClassExpression::or([ce("B"), ce("E")])),
        Axiom::disjoint_classes([ce("D"), ce("B")]),
        // Counting
        Axiom::sub_class_of(
            cls("E"),
            ClassExpression::ObjectMaxCardinality(2, inv("r"), Some(Box::new(ce("A")))),
        ),
        // Rooted (individuals + nominals)
        ax(AxiomKind::ClassAssertion(ce("A"), ind("a"))),
        ax(AxiomKind::SameIndividual(
            [ind("a"), ind("b")].into_iter().collect(),
        )),
    ];
    let mut prefix = Vec::new();
    let mut prev_k = Classifier::of(&prefix);
    let mut prev_out = prev_k.classify(&limits).unwrap();
    let mut prev_real = prev_k.realization();
    let mut tiers = BTreeSet::new();
    for (idx, a) in escalation_steps.into_iter().enumerate() {
        let before = prefix.clone();
        prefix.push(a);
        let mut next_k = Classifier::of(&prefix);
        let next_out = next_k.classify(&limits).unwrap();
        let next_real = next_k.realization();
        tiers.insert(next_out.stats.tier);
        let mut oracle = Oracle::new(&prefix);
        let label = format!("escalation/step={idx}");
        assert_sound(
            &label,
            &prefix,
            &next_out,
            Some(&next_k),
            &mut oracle,
            &mut counters,
        );
        assert_monotonic(
            &label,
            MonotonicSnapshot {
                axioms: &before,
                classification: &prev_out,
                realization: prev_real.as_ref(),
                excluded_empty: true,
            },
            MonotonicSnapshot {
                axioms: &prefix,
                classification: &next_out,
                realization: next_real.as_ref(),
                excluded_empty: next_k.excluded().is_empty(),
            },
        );
        counters.monotonic_steps += 1;
        prev_out = next_out;
        prev_real = next_real;
    }
    assert_eq!(tiers.len(), 3, "escalation did not visit all 3 tiers");

    // 3. Cross-boundary monotonicity stress: adding nominals, individuals, sameAs/differentFrom,
    //    or counting restrictions onto unrooted Tier D ontologies (switching Tier D regimes).
    let boundary_addons: Vec<Axiom> = vec![
        ax(AxiomKind::ClassAssertion(ce("C0"), ind("i0"))),
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("r0"),
            ind("i0"),
            ind("i1"),
        )),
        ax(AxiomKind::SameIndividual(
            [ind("i0"), ind("i1")].into_iter().collect(),
        )),
        ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
            ind("i0"),
            ind("i2"),
        ]))),
        Axiom::sub_class_of(
            cls("C1"),
            ClassExpression::ObjectOneOf([ind("i0"), ind("i1")].into_iter().collect()),
        ),
        Axiom::sub_class_of(
            cls("C2"),
            ClassExpression::ObjectMaxCardinality(2, ope("r0"), Some(Box::new(ce("C3")))),
        ),
        Axiom::sub_class_of(
            cls("C0"),
            ClassExpression::ObjectMinCardinality(2, inv("r0"), Some(Box::new(ce("C1")))),
        ),
    ];
    for seed_idx in 0..10usize {
        let mut ont_gen = Generator::new(0xD00D_0000 ^ (seed_idx as u64), Family::TierDDisjunctive);
        let base = ont_gen.ontology(6);
        let mut base_k = Classifier::of(&base);
        let base_out = base_k.classify(&limits).unwrap();
        let base_real = base_k.realization();
        for (ai, addon) in boundary_addons.iter().enumerate() {
            let mut extended = base.clone();
            extended.push(addon.clone());
            let mut ext_k = Classifier::of(&extended);
            let ext_out = ext_k.classify(&limits).unwrap();
            let ext_real = ext_k.realization();
            let label = format!("boundary#{seed_idx}/addon={ai}");
            let mut oracle = Oracle::new(&extended);
            assert_sound(
                &label,
                &extended,
                &ext_out,
                Some(&ext_k),
                &mut oracle,
                &mut counters,
            );
            assert_monotonic(
                &label,
                MonotonicSnapshot {
                    axioms: &base,
                    classification: &base_out,
                    realization: base_real.as_ref(),
                    excluded_empty: true,
                },
                MonotonicSnapshot {
                    axioms: &extended,
                    classification: &ext_out,
                    realization: ext_real.as_ref(),
                    excluded_empty: ext_k.excluded().is_empty(),
                },
            );
            counters.monotonic_steps += 1;
        }
    }

    assert!(counters.monotonic_steps >= 150);
    if std::env::var_os("OWL_MC_STATS").is_some() {
        eprintln!(
            "monotonicity: classifications={} entailments={} oracle_queries={} monotonic_steps={}",
            counters.classifications,
            counters.entailments_checked,
            counters.oracle_queries,
            counters.monotonic_steps,
        );
    }
}

// ============================================================================
// Test 5: Partial-Answer & Budget Contracts (Step, Memory, Timeout, DL Work)
// ============================================================================

#[derive(Clone, Copy)]
enum BudgetProfile {
    ElPlain,
    ElFull,
    Horn,
    HornFull,
    TierDUnrooted,
    TierDCounting,
    TierDRooted,
    TierDRootedCounting,
}

/// Builds a compact ontology for a given reasoning tier rich enough to exercise multiple
/// saturation polls, candidate tests, and both consistent and inconsistent variants.
fn budgeted_ontology(profile: BudgetProfile, inconsistent: bool) -> Vec<Axiom> {
    let mut axioms = vec![
        // Independent EL branch that can finish early
        Axiom::sub_class_of(cls("Iso0"), cls("Iso1")),
        Axiom::sub_class_of(cls("Iso1"), cls("Iso2")),
        Axiom::disjoint_classes([ce("DisjA"), ce("DisjB")]),
        Axiom::sub_class_of(
            cls("UnsatIso"),
            ClassExpression::and([ce("DisjA"), ce("DisjB")]),
        ),
        // Existential chain present in every tier
        Axiom::sub_class_of(cls("E0"), ClassExpression::some(ope("r"), cls("E1"))),
        Axiom::sub_class_of(cls("E1"), ClassExpression::some(ope("r"), cls("E2"))),
        Axiom::sub_class_of(ClassExpression::some(ope("r"), cls("E2")), cls("E3")),
        ax(AxiomKind::TransitiveObjectProperty(ope("r"))),
    ];
    let has_horn = !matches!(profile, BudgetProfile::ElPlain | BudgetProfile::ElFull);
    let has_disj = matches!(
        profile,
        BudgetProfile::TierDUnrooted
            | BudgetProfile::TierDCounting
            | BudgetProfile::TierDRooted
            | BudgetProfile::TierDRootedCounting
    );
    let has_counting = matches!(
        profile,
        BudgetProfile::TierDCounting | BudgetProfile::TierDRootedCounting
    );
    let has_inds = matches!(
        profile,
        BudgetProfile::ElFull
            | BudgetProfile::HornFull
            | BudgetProfile::TierDRooted
            | BudgetProfile::TierDRootedCounting
    );

    if has_horn {
        axioms.push(Axiom::sub_class_of(
            cls("H0"),
            ClassExpression::some(ope("p"), cls("H1")),
        ));
        axioms.push(Axiom::sub_class_of(
            cls("H0"),
            ClassExpression::all(ope("p"), cls("H2")),
        ));
        axioms.push(Axiom::sub_class_of(
            cls("H1"),
            ClassExpression::all(inv("p"), cls("H3")),
        ));
        axioms.push(ax(AxiomKind::FunctionalObjectProperty(ope("p"))));
    }
    if has_disj {
        axioms.extend([
            Axiom::sub_class_of(cls("A0"), ClassExpression::or([ce("B0"), ce("C0")])),
            Axiom::sub_class_of(cls("B0"), cls("D0")),
            Axiom::sub_class_of(cls("C0"), cls("D0")),
            Axiom::sub_class_of(cls("A1"), ClassExpression::some(ope("p"), cls("A0"))),
            Axiom::sub_class_of(
                cls("A1"),
                ClassExpression::all(ope("p"), ClassExpression::or([ce("D0"), ce("K1")])),
            ),
            Axiom::sub_class_of(cls("K1"), cls("D0")),
            Axiom::sub_class_of(ClassExpression::some(ope("p"), cls("D0")), cls("F0")),
            Axiom::sub_class_of(cls("F0"), ClassExpression::or([ce("G0"), ce("H9")])),
            Axiom::sub_class_of(cls("G0"), cls("K0")),
            Axiom::sub_class_of(cls("H9"), cls("K0")),
        ]);
    }
    if has_counting {
        axioms.push(Axiom::sub_class_of(
            cls("CardA"),
            ClassExpression::ObjectMinCardinality(2, ope("q"), Some(Box::new(ce("D0")))),
        ));
        axioms.push(Axiom::sub_class_of(
            cls("CardA"),
            ClassExpression::ObjectMaxCardinality(1, ope("q"), Some(Box::new(ce("D0")))),
        ));
    }
    if has_inds {
        let base_c = if has_disj { ce("A1") } else { ce("E0") };
        axioms.push(ax(AxiomKind::ClassAssertion(base_c, ind("a"))));
        axioms.push(ax(AxiomKind::SameIndividual(
            [ind("a"), ind("b")].into_iter().collect(),
        )));
        axioms.push(Axiom::sub_class_of(
            cls("NomA"),
            ClassExpression::ObjectHasValue(ope("q"), ind("b")),
        ));
    }
    if inconsistent {
        if has_inds && has_horn {
            axioms.push(ax(AxiomKind::FunctionalObjectProperty(ope("s"))));
            axioms.push(ax(AxiomKind::ObjectPropertyAssertion(
                ope("s"),
                ind("a"),
                ind("x"),
            )));
            axioms.push(ax(AxiomKind::ObjectPropertyAssertion(
                ope("s"),
                ind("b"),
                ind("y"),
            )));
            axioms.push(ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                ind("x"),
                ind("y"),
            ]))));
        } else if has_inds {
            axioms.push(ax(AxiomKind::ClassAssertion(ce("DisjA"), ind("a"))));
            axioms.push(ax(AxiomKind::ClassAssertion(ce("DisjB"), ind("b"))));
        } else if has_disj {
            axioms.push(Axiom::sub_class_of(
                Class::thing(),
                ClassExpression::some(ope("q"), ClassExpression::or([ce("N1"), ce("N2")])),
            ));
            axioms.push(Axiom::sub_class_of(cls("N1"), Class::nothing()));
            axioms.push(Axiom::sub_class_of(cls("N2"), cls("N3")));
            axioms.push(Axiom::disjoint_classes([ce("N2"), ce("N3")]));
        } else {
            axioms.push(Axiom::sub_class_of(Class::thing(), cls("DisjA")));
            axioms.push(Axiom::sub_class_of(Class::thing(), cls("DisjB")));
        }
    }
    axioms
}

#[test]
fn partial_answer_and_budget_contracts() {
    let mut counters = CheckCounters::default();
    let mut saw_partial_cancel = 0usize;
    let mut saw_partial_memory = 0usize;
    let mut saw_dl_work_fallback = 0usize;
    let mut saw_timeout_err = 0usize;
    let mut saw_strict_refusal = 0usize;

    let scenarios = [
        ("el_plain_consistent", BudgetProfile::ElPlain, false),
        ("el_plain_inconsistent", BudgetProfile::ElPlain, true),
        ("el_full_consistent", BudgetProfile::ElFull, false),
        ("el_full_inconsistent", BudgetProfile::ElFull, true),
        ("horn_consistent", BudgetProfile::Horn, false),
        ("horn_full_consistent", BudgetProfile::HornFull, false),
        ("horn_full_inconsistent", BudgetProfile::HornFull, true),
        (
            "tier_d_unrooted_consistent",
            BudgetProfile::TierDUnrooted,
            false,
        ),
        (
            "tier_d_unrooted_inconsistent",
            BudgetProfile::TierDUnrooted,
            true,
        ),
        (
            "tier_d_counting_consistent",
            BudgetProfile::TierDCounting,
            false,
        ),
        (
            "tier_d_counting_inconsistent",
            BudgetProfile::TierDCounting,
            true,
        ),
        (
            "tier_d_rooted_consistent",
            BudgetProfile::TierDRooted,
            false,
        ),
        (
            "tier_d_rooted_inconsistent",
            BudgetProfile::TierDRooted,
            true,
        ),
        (
            "tier_d_rooted_counting_consistent",
            BudgetProfile::TierDRootedCounting,
            false,
        ),
        (
            "tier_d_rooted_counting_inconsistent",
            BudgetProfile::TierDRootedCounting,
            true,
        ),
    ];

    for (name, profile, inconsistent) in scenarios {
        let axioms = budgeted_ontology(profile, inconsistent);
        let mut oracle = Oracle::new(&axioms);

        // Full reference run on 1 thread, counting total cancellation polls.
        let total_polls = Arc::new(AtomicUsize::new(0));
        let p = total_polls.clone();
        let mut full_k = Classifier::of(&axioms);
        let full = full_k
            .classify(&Limits {
                threads: 1,
                cancelled: Some(Arc::new(move || {
                    p.fetch_add(1, Ordering::Relaxed);
                    false
                })),
                ..Limits::default()
            })
            .unwrap();
        assert_eq!(
            full.consistent, !inconsistent,
            "[{name}] unexpected consistency"
        );
        assert!(full.complete, "[{name}] reference run must be complete");
        assert_sound(
            &format!("{name}/full"),
            &axioms,
            &full,
            Some(&full_k),
            &mut oracle,
            &mut counters,
        );

        let polls = total_polls.load(Ordering::Relaxed);
        assert!(
            polls > 0,
            "[{name}] expected at least one cancellation poll"
        );

        // 1. Deterministic cancellation sweep (partial=true and partial=false).
        let mut cutpoints: Vec<usize> = (0..=polls.min(12)).collect();
        if polls > 12 {
            for frac in [4usize, 2, 4] {
                cutpoints.push((polls * 3) / (frac + 1));
            }
            cutpoints.push(polls - 1);
            cutpoints.push(polls);
        }
        cutpoints.sort_unstable();
        cutpoints.dedup();

        for &cut in &cutpoints {
            // partial = true
            let counter = Arc::new(AtomicUsize::new(0));
            let mut k = Classifier::of(&axioms);
            let res = k.classify(&Limits {
                threads: 1,
                partial: true,
                cancelled: Some(Arc::new(move || {
                    counter.fetch_add(1, Ordering::Relaxed) >= cut
                })),
                ..Limits::default()
            });
            match res {
                Ok(out) => {
                    if !out.complete_for_taken {
                        saw_partial_cancel += 1;
                    }
                    assert_partial_contract(
                        &format!("{name}/cancel_partial@{cut}"),
                        &axioms,
                        &out,
                        &k,
                        &full,
                        &mut oracle,
                        &mut counters,
                    );
                }
                Err(Error::Cancelled) => {
                    // Stopping before saturation begins returns Err(Cancelled).
                }
                Err(other) => panic!("[{name}/cancel_partial@{cut}] unexpected error: {other:?}"),
            }

            // partial = false at cut = 0 must deterministically return Err(Cancelled)
            if cut == 0 {
                let mut k_strict = Classifier::of(&axioms);
                let err = k_strict.classify(&Limits {
                    threads: 1,
                    partial: false,
                    cancelled: Some(Arc::new(|| true)),
                    ..Limits::default()
                });
                assert_eq!(
                    err.unwrap_err(),
                    Error::Cancelled,
                    "[{name}] partial=false with immediate cancel must fail with Cancelled"
                );
            }
        }

        // 2. Deterministic memory budget (`max_memory` and `charge` refusal).
        let peak = full.stats.peak_memory;
        assert!(peak > 0);
        for frac in [1usize, 3, 5, 7, 9] {
            let cap = (peak * frac) / 10;
            // Via `max_memory` + `partial: true`
            let mut k = Classifier::of(&axioms);
            match k.classify(&Limits {
                threads: 1,
                max_memory: Some(cap),
                partial: true,
                ..Limits::default()
            }) {
                Ok(out) => {
                    if !out.complete_for_taken || !out.complete {
                        saw_partial_memory += 1;
                    }
                    assert_partial_contract(
                        &format!("{name}/max_mem@{cap}"),
                        &axioms,
                        &out,
                        &k,
                        &full,
                        &mut oracle,
                        &mut counters,
                    );
                }
                Err(Error::Memory { .. }) => {}
                Err(other) => panic!("[{name}/max_mem@{cap}] unexpected error: {other:?}"),
            }

            // Via deterministic `charge` callback + `partial: true`
            let spent = Arc::new(AtomicUsize::new(0));
            let mut k_ch = Classifier::of(&axioms);
            match k_ch.classify(&Limits {
                threads: 1,
                partial: true,
                charge: Some(Arc::new(move |bytes| {
                    let prev = spent.fetch_add(bytes, Ordering::Relaxed);
                    prev.saturating_add(bytes) <= cap
                })),
                ..Limits::default()
            }) {
                Ok(out) => {
                    if !out.complete_for_taken || !out.complete {
                        saw_partial_memory += 1;
                    }
                    assert_partial_contract(
                        &format!("{name}/charge@{cap}"),
                        &axioms,
                        &out,
                        &k_ch,
                        &full,
                        &mut oracle,
                        &mut counters,
                    );
                }
                Err(Error::Memory { .. }) => {}
                Err(other) => panic!("[{name}/charge@{cap}] unexpected error: {other:?}"),
            }
        }

        // 3. Deterministic expired deadline (1s in the past -> never wall-clock flaky).
        let past = Instant::now() - Duration::from_secs(1);
        let mut k_to = Classifier::of(&axioms);
        match k_to.classify(&Limits {
            threads: 1,
            deadline: Some(past),
            partial: false,
            ..Limits::default()
        }) {
            Err(Error::Timeout) => saw_timeout_err += 1,
            Ok(out) => {
                // Only valid if trivial run completed without missing deadline check; still must be sound & complete.
                assert!(out.complete);
                assert_sound(
                    &format!("{name}/deadline_nonpartial"),
                    &axioms,
                    &out,
                    Some(&k_to),
                    &mut oracle,
                    &mut counters,
                );
            }
            Err(other) => panic!("[{name}/deadline] unexpected error: {other:?}"),
        }
        let mut k_to_part = Classifier::of(&axioms);
        match k_to_part.classify(&Limits {
            threads: 1,
            deadline: Some(past),
            partial: true,
            ..Limits::default()
        }) {
            Err(Error::Timeout) => {}
            Ok(out) => assert_partial_contract(
                &format!("{name}/deadline_partial"),
                &axioms,
                &out,
                &k_to_part,
                &full,
                &mut oracle,
                &mut counters,
            ),
            Err(other) => panic!("[{name}/deadline_partial] unexpected error: {other:?}"),
        }

        // 4. Deterministic Tier D work/attempt step budgets (`dl_work`, `dl_attempt_work`, `dl_attempt_width`).
        for (budget_label, lim) in [
            (
                "dl_work_1",
                Limits {
                    threads: 1,
                    dl_work: Some(1),
                    ..Limits::default()
                },
            ),
            (
                "dl_attempt_work_1",
                Limits {
                    threads: 1,
                    dl_attempt_work: Some(1),
                    ..Limits::default()
                },
            ),
            (
                "dl_attempt_width_1",
                Limits {
                    threads: 1,
                    dl_attempt_width: Some(1),
                    ..Limits::default()
                },
            ),
        ] {
            let mut k = Classifier::of(&axioms);
            let out = k.classify(&lim).unwrap();
            if out.stats.dl_over_budget {
                saw_dl_work_fallback += 1;
                assert!(
                    !out.complete || k.excluded().is_empty(),
                    "[{name}/{budget_label}] dl_over_budget with excluded axioms must set complete=false"
                );
            }
            assert_partial_contract(
                &format!("{name}/{budget_label}"),
                &axioms,
                &out,
                &k,
                &full,
                &mut oracle,
                &mut counters,
            );

            // With `strict: true`, any excluded fallback MUST return `Err(Error::Incomplete(..))`.
            if !k.excluded().is_empty() {
                let mut k_strict = Classifier::of(&axioms);
                let strict_res = k_strict.classify(&Limits {
                    strict: true,
                    ..lim.clone()
                });
                match strict_res {
                    Err(Error::Incomplete(ex)) => {
                        assert!(!ex.is_empty());
                        saw_strict_refusal += 1;
                    }
                    other => panic!(
                        "[{name}/{budget_label}/strict] expected Err(Incomplete), got {other:?}"
                    ),
                }

                // Deferred admitted coverage (`classify_admitted` + `cover_later: true`).
                let mut k_adm = Classifier::of(&axioms);
                let mut admitted = k_adm
                    .classify_admitted(&Limits {
                        cover_later: true,
                        ..lim.clone()
                    })
                    .unwrap();
                let kinds: Vec<&AxiomKind> = axioms
                    .iter()
                    .map(|a| &a.kind)
                    .filter(|k| logical(k))
                    .collect();
                let excluded = k_adm.excluded();
                admitted.cover(&kinds, &excluded, None).unwrap();
                let covered = admitted.into_classification();
                assert_partial_contract(
                    &format!("{name}/{budget_label}/admitted_cover"),
                    &axioms,
                    &covered,
                    &k_adm,
                    &full,
                    &mut oracle,
                    &mut counters,
                );

                // `coverage: false` must leave every class incomplete & consistency Unknown (unless inconsistent).
                let mut k_nocov = Classifier::of(&axioms);
                let out_nocov = k_nocov
                    .classify(&Limits {
                        coverage: false,
                        ..lim.clone()
                    })
                    .unwrap();
                assert!(!out_nocov.complete);
                if out_nocov.consistent {
                    assert_eq!(out_nocov.consistency, Consistency::Unknown);
                }
                assert_partial_contract(
                    &format!("{name}/{budget_label}/no_coverage"),
                    &axioms,
                    &out_nocov,
                    &k_nocov,
                    &full,
                    &mut oracle,
                    &mut counters,
                );
            }
        }
    }

    // 5. Seeded random Tier D / Counting / Rooted ontologies under partial cancellation & work caps.
    for (fi, family) in [
        Family::TierDDisjunctive,
        Family::TierDCounting,
        Family::TierDNominals,
        Family::RootedCountingSroiq,
    ]
    .into_iter()
    .enumerate()
    {
        for seed_idx in 0..8usize {
            let seed = ((fi as u64 + 77) << 32) ^ (seed_idx as u64 + 0xA11C_E000);
            let mut ont_gen = Generator::new(seed, family);
            let axioms = ont_gen.ontology(8);
            let mut oracle = Oracle::new(&axioms);
            let total_polls = Arc::new(AtomicUsize::new(0));
            let p = total_polls.clone();
            let mut full_k = Classifier::of(&axioms);
            let full = full_k
                .classify(&Limits {
                    threads: 1,
                    cancelled: Some(Arc::new(move || {
                        p.fetch_add(1, Ordering::Relaxed);
                        false
                    })),
                    ..Limits::default()
                })
                .unwrap();
            let polls = total_polls.load(Ordering::Relaxed);
            for cut in [1usize, (polls / 2).max(1), polls.saturating_sub(1).max(1)] {
                let c = Arc::new(AtomicUsize::new(0));
                let mut k = Classifier::of(&axioms);
                if let Ok(out) = k.classify(&Limits {
                    threads: 1,
                    partial: true,
                    cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) >= cut)),
                    ..Limits::default()
                }) {
                    assert_partial_contract(
                        &format!("rand_partial/{family:?}#{seed_idx}@{cut}"),
                        &axioms,
                        &out,
                        &k,
                        &full,
                        &mut oracle,
                        &mut counters,
                    );
                }
            }
            let mut k_work = Classifier::of(&axioms);
            let out_work = k_work
                .classify(&Limits {
                    threads: 1,
                    dl_work: Some(1),
                    dl_attempt_work: Some(1),
                    ..Limits::default()
                })
                .unwrap();
            assert_partial_contract(
                &format!("rand_work/{family:?}#{seed_idx}"),
                &axioms,
                &out_work,
                &k_work,
                &full,
                &mut oracle,
                &mut counters,
            );
        }
    }

    assert!(
        saw_partial_cancel > 0,
        "no cancellation produced a partial answer"
    );
    assert!(
        saw_partial_memory > 0,
        "no memory cap produced a partial/fallback answer"
    );
    assert!(
        saw_dl_work_fallback > 0,
        "no Tier D work budget triggered fallback"
    );
    assert!(
        saw_timeout_err > 0,
        "expired deadline never returned Timeout"
    );
    assert!(
        saw_strict_refusal > 0,
        "strict mode never refused an incomplete fallback"
    );
    if std::env::var_os("OWL_MC_STATS").is_some() {
        eprintln!(
            "partial_budget: classifications={} entailments={} oracle_queries={} partial_checks={} cancel_partials={} mem_partials={} dl_fallbacks={} timeouts={} strict_refusals={}",
            counters.classifications,
            counters.entailments_checked,
            counters.oracle_queries,
            counters.partial_stops_checked,
            saw_partial_cancel,
            saw_partial_memory,
            saw_dl_work_fallback,
            saw_timeout_err,
            saw_strict_refusal,
        );
    }
}

// ============================================================================
// Test 6: Incremental vs Full Consistency (Classifier & Saturation)
// ============================================================================

fn assert_classifier_matches_fresh(
    label: &str,
    held: &[Axiom],
    kept_k: &Classifier,
    kept_out: &Classification,
    limits: &Limits,
    counters: &mut CheckCounters,
) {
    let mut fresh_k = Classifier::of(held);
    let fresh_out = fresh_k.classify(limits).unwrap();

    assert_eq!(
        kept_out.consistent,
        fresh_out.consistent,
        "[{label}] incremental consistent mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    assert_eq!(
        kept_out.consistency,
        fresh_out.consistency,
        "[{label}] incremental Consistency mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    assert_eq!(
        kept_out.complete,
        fresh_out.complete,
        "[{label}] incremental complete mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    assert_eq!(
        kept_out.taxonomy,
        fresh_out.taxonomy,
        "[{label}] incremental taxonomy mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    assert_eq!(
        kept_k.excluded(),
        fresh_k.excluded(),
        "[{label}] incremental excluded mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    assert_eq!(
        kept_k.realization(),
        fresh_k.realization(),
        "[{label}] incremental realization mismatch\nHeld:\n{}",
        format_axioms(held)
    );
    for c in signature_classes(held) {
        if c != Class::thing() && c != Class::nothing() {
            assert_eq!(
                kept_k.describe(&c),
                fresh_k.describe(&c),
                "[{label}] incremental describe({c:?}) mismatch\nHeld:\n{}",
                format_axioms(held)
            );
        }
    }

    let mut oracle = Oracle::new(held);
    assert_sound(label, held, kept_out, Some(kept_k), &mut oracle, counters);
    counters.incremental_steps += 1;
}

#[test]
fn incremental_vs_full_consistency() {
    let mut counters = CheckCounters::default();
    let mut saw_kept_incremental_disj = 0usize;
    let limits_1t = Limits {
        threads: 1,
        ..Limits::default()
    };

    // 1. Pure Tier D class-axiom add/remove sequences exercising the kept-context path.
    for seed_idx in 0..12usize {
        let mut ont_gen = Generator::new(0x1DEC_0000 ^ (seed_idx as u64), Family::TierDDisjunctive);
        let mut held: Vec<Axiom> = (0..ont_gen.num_classes)
            .map(|i| ax(AxiomKind::Declaration(Entity::Class(cls(&format!("C{i}"))))))
            .collect();
        // Seed with a disjunction so Tier D stays active across edits.
        held.push(Axiom::sub_class_of(
            cls("C0"),
            ClassExpression::or([ce("C1"), ce("C2")]),
        ));
        held.push(Axiom::sub_class_of(cls("C1"), cls("C3")));
        held.push(Axiom::sub_class_of(cls("C2"), cls("C3")));

        let mut kept = Classifier::of(&held);
        let init_out = kept.classify(&limits_1t).unwrap();
        assert_classifier_matches_fresh(
            &format!("incr_disj#{seed_idx}/init"),
            &held,
            &kept,
            &init_out,
            &limits_1t,
            &mut counters,
        );

        let mut sat = Saturation::new();
        let init_kinds: Vec<&AxiomKind> = held
            .iter()
            .map(|a| &a.kind)
            .filter(|k| logical(k))
            .collect();
        let sat_init = sat.classify(&init_kinds, None, &limits_1t).unwrap();
        assert_eq!(sat_init.taxonomy, init_out.taxonomy);

        for step in 0..8usize {
            let mut added = Vec::new();
            let mut removed = Vec::new();
            // Add 1-2 class axioms
            for _ in 0..=ont_gen.rng.below(2) {
                let candidate = Axiom::sub_class_of(ont_gen.named_class(), ont_gen.expr(1));
                if !held.contains(&candidate) {
                    held.push(candidate.clone());
                    added.push(candidate);
                }
            }
            // Optionally remove 1 non-declaration axiom
            let removable: Vec<usize> = held
                .iter()
                .enumerate()
                .filter(|(_, a)| !matches!(a.kind, AxiomKind::Declaration(_)))
                .map(|(i, _)| i)
                .collect();
            if removable.len() > 2 && ont_gen.rng.chance(60) {
                let pick = removable[ont_gen.rng.below(removable.len())];
                let gone = held.remove(pick);
                if let Some(pos) = added.iter().position(|a| a == &gone) {
                    added.remove(pos);
                } else {
                    removed.push(gone);
                }
            }

            if !removed.is_empty() {
                kept.remove(&removed);
            }
            if !added.is_empty() {
                kept.add(&added);
            }
            let kept_out = kept.classify(&limits_1t).unwrap();
            if kept_out.stats.incremental && kept_out.stats.tier == Tier::Disjunctive {
                saw_kept_incremental_disj += 1;
            }
            let label = format!("incr_disj#{seed_idx}/step={step}");
            assert_classifier_matches_fresh(
                &label,
                &held,
                &kept,
                &kept_out,
                &limits_1t,
                &mut counters,
            );

            // Also verify `Saturation::classify` with explicit `Changes`.
            let all_kinds: Vec<&AxiomKind> = held
                .iter()
                .map(|a| &a.kind)
                .filter(|k| logical(k))
                .collect();
            let add_kinds: Vec<&AxiomKind> = added
                .iter()
                .map(|a| &a.kind)
                .filter(|k| logical(k))
                .collect();
            let rem_kinds: Vec<&AxiomKind> = removed
                .iter()
                .map(|a| &a.kind)
                .filter(|k| logical(k))
                .collect();
            let sat_out = sat
                .classify(
                    &all_kinds,
                    Some(Changes {
                        added: &add_kinds,
                        removed: &rem_kinds,
                    }),
                    &limits_1t,
                )
                .unwrap();
            assert_eq!(
                sat_out.consistent, kept_out.consistent,
                "[{label}] Saturation::classify consistent mismatch"
            );
            assert_eq!(
                sat_out.taxonomy, kept_out.taxonomy,
                "[{label}] Saturation::classify taxonomy mismatch"
            );
            assert_eq!(
                sat.realization(),
                kept.realization(),
                "[{label}] Saturation::realization mismatch"
            );
        }
    }

    // 2. Full SROIQ add/remove sequences crossing EL <-> Horn <-> Disjunctive <-> Rooted <-> Counting.
    for seed_idx in 0..10usize {
        let mut ont_gen = Generator::new(0xCAFE_0000 ^ (seed_idx as u64), Family::FullSroiqMix);
        let mut held = ont_gen.ontology(5);
        let mut kept = Classifier::of(&held);
        let out0 = kept.classify(&limits_1t).unwrap();
        assert_classifier_matches_fresh(
            &format!("incr_sroiq#{seed_idx}/init"),
            &held,
            &kept,
            &out0,
            &limits_1t,
            &mut counters,
        );

        for step in 0..8usize {
            // Randomly add or remove an axiom
            let do_add = held.len() <= 5 || ont_gen.rng.chance(55);
            if do_add {
                let candidate = ont_gen.axiom();
                if !held.contains(&candidate) {
                    held.push(candidate.clone());
                    kept.add([&candidate]);
                }
            } else {
                let removable: Vec<usize> = held
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| !matches!(a.kind, AxiomKind::Declaration(_)))
                    .map(|(i, _)| i)
                    .collect();
                if !removable.is_empty() {
                    let pick = removable[ont_gen.rng.below(removable.len())];
                    let gone = held.remove(pick);
                    kept.remove([&gone]);
                }
            }

            let out = kept.classify(&limits_1t).unwrap();
            assert_classifier_matches_fresh(
                &format!("incr_sroiq#{seed_idx}/step={step}"),
                &held,
                &kept,
                &out,
                &limits_1t,
                &mut counters,
            );
        }
    }

    // 3. Interner-residue stress: repeatedly add & remove tricky constructs (ObjectHasSelf,
    //    top/bottom properties, nominals, sameAs/differentFrom, counting, disjunctions) while
    //    toggling `el_only`, `Expansion::Eager`, and thread count.
    {
        let mut held = vec![
            Axiom::sub_class_of(cls("B"), ClassExpression::or([ce("C"), ce("D")])),
            Axiom::sub_class_of(cls("C"), cls("E")),
            Axiom::sub_class_of(cls("D"), cls("E")),
        ];
        let toggles: Vec<Axiom> = vec![
            Axiom::sub_class_of(cls("A"), ClassExpression::ObjectHasSelf(ope("r0"))),
            Axiom::sub_class_of(
                cls("A"),
                ClassExpression::some(ObjectProperty::top(), cls("F")),
            ),
            Axiom::sub_class_of(
                cls("A"),
                ClassExpression::some(ObjectProperty::bottom(), cls("F")),
            ),
            Axiom::sub_class_of(
                cls("A"),
                ClassExpression::ObjectMaxCardinality(2, ope("r0"), Some(Box::new(ce("F")))),
            ),
            ax(AxiomKind::ClassAssertion(ce("B"), ind("i0"))),
            ax(AxiomKind::SameIndividual(
                [ind("i0"), ind("i1")].into_iter().collect(),
            )),
            ax(AxiomKind::DifferentIndividuals(Multiset::from(vec![
                ind("i1"),
                ind("i2"),
            ]))),
            Axiom::sub_class_of(
                cls("G"),
                ClassExpression::ObjectOneOf([ind("i0"), ind("i1")].into_iter().collect()),
            ),
        ];
        let mut kept = Classifier::of(&held);
        let init = kept.classify(&limits_1t).unwrap();
        assert_classifier_matches_fresh(
            "residue/init",
            &held,
            &kept,
            &init,
            &limits_1t,
            &mut counters,
        );
        for (idx, tok) in toggles.iter().enumerate() {
            held.push(tok.clone());
            kept.add([tok]);
            let run_limits = if idx % 3 == 0 {
                Limits {
                    threads: 1,
                    el_only: true,
                    ..Limits::default()
                }
            } else if idx % 3 == 1 {
                Limits {
                    threads: 2,
                    expansion: Expansion::Eager,
                    ..Limits::default()
                }
            } else {
                limits_1t.clone()
            };
            let out_add = kept.classify(&run_limits).unwrap();
            assert_classifier_matches_fresh(
                &format!("residue/add#{idx}"),
                &held,
                &kept,
                &out_add,
                &run_limits,
                &mut counters,
            );

            held.pop();
            kept.remove([tok]);
            let out_rem = kept.classify(&limits_1t).unwrap();
            assert_classifier_matches_fresh(
                &format!("residue/rem#{idx}"),
                &held,
                &kept,
                &out_rem,
                &limits_1t,
                &mut counters,
            );
        }
    }

    // 4. Recovery after a partial/cancelled run followed by an edit must match fresh classification.
    let base = budgeted_ontology(BudgetProfile::TierDUnrooted, false);
    let mut k = Classifier::of(&base);
    let stop = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let s2 = stop.clone();
    let p2 = polls.clone();
    let _ = k.classify(&Limits {
        threads: 1,
        partial: true,
        cancelled: Some(Arc::new(move || {
            let hit = p2.fetch_add(1, Ordering::Relaxed) >= 2;
            if hit {
                s2.store(true, Ordering::Relaxed);
            }
            hit
        })),
        ..Limits::default()
    });
    assert!(
        stop.load(Ordering::Relaxed),
        "expected cancellation to fire"
    );

    let extra = Axiom::sub_class_of(cls("K0"), cls("FinalSup"));
    k.add([&extra]);
    let mut held_after = base;
    held_after.push(extra);
    let recovered = k.classify(&limits_1t).unwrap();
    assert!(recovered.complete);
    assert_classifier_matches_fresh(
        "incr_after_partial_stop",
        &held_after,
        &k,
        &recovered,
        &limits_1t,
        &mut counters,
    );

    assert!(
        saw_kept_incremental_disj > 0,
        "never hit kept-context incremental Tier D path"
    );
    assert!(counters.incremental_steps >= 100);
    if std::env::var_os("OWL_MC_STATS").is_some() {
        eprintln!(
            "incremental: classifications={} entailments={} oracle_queries={} incremental_steps={} kept_disj_hits={}",
            counters.classifications,
            counters.entailments_checked,
            counters.oracle_queries,
            counters.incremental_steps,
            saw_kept_incremental_disj,
        );
    }
}
