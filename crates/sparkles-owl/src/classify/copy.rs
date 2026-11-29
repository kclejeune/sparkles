//! Admit and copy the operands of an axiom without cloning a whole subtree between
//! cancellation checks.

use super::dl_reduce::{
    axiom_retained_heap_bytes, btree_set_bytes, ce_retained_bytes, dr_retained_bytes,
    ind_retained_bytes, lit_retained_bytes,
};
use crate::model::*;
use std::collections::BTreeSet;

/// Copy an excluded axiom, admitting its heap before each allocation. Callers own the
/// slot that holds the resulting axiom.
#[doc(hidden)]
pub fn copy_axiom_checked<E>(
    axiom: &AxiomKind,
    mut admit: impl FnMut(usize) -> Result<(), E>,
) -> Result<AxiomKind, E> {
    Copier(&mut admit).axiom(axiom)
}

struct Copier<'a, E>(&'a mut dyn FnMut(usize) -> Result<(), E>);

impl<E> Copier<'_, E> {
    fn leaf<T: Clone>(&mut self, value: &T, bytes: usize) -> Result<T, E> {
        (self.0)(bytes)?;
        Ok(value.clone())
    }

    fn boxed<T>(
        &mut self,
        value: &T,
        copy: impl FnOnce(&mut Self, &T) -> Result<T, E>,
    ) -> Result<Box<T>, E> {
        (self.0)(size_of::<T>())?;
        Ok(Box::new(copy(self, value)?))
    }

    fn vec<T>(
        &mut self,
        values: &[T],
        copy: impl Fn(&mut Self, &T) -> Result<T, E>,
    ) -> Result<Vec<T>, E> {
        (self.0)(values.len().saturating_mul(size_of::<T>()))?;
        let mut out = Vec::with_capacity(values.len());
        for value in values {
            out.push(copy(self, value)?);
        }
        Ok(out)
    }

    fn set<T: Ord>(
        &mut self,
        values: &BTreeSet<T>,
        copy: impl Fn(&mut Self, &T) -> Result<T, E>,
    ) -> Result<BTreeSet<T>, E> {
        (self.0)(btree_set_bytes::<T>(values.len()))?;
        let mut out = BTreeSet::new();
        for value in values {
            out.insert(copy(self, value)?);
        }
        Ok(out)
    }

    fn bag<T: Ord>(
        &mut self,
        values: &Multiset<T>,
        copy: impl Fn(&mut Self, &T) -> Result<T, E>,
    ) -> Result<Multiset<T>, E> {
        Ok(Multiset::from_sorted_vec(
            self.vec(values.as_slice(), copy)?,
        ))
    }

    fn object_property(
        &mut self,
        p: &ObjectPropertyExpression,
    ) -> Result<ObjectPropertyExpression, E> {
        self.leaf(p, p.named().as_str().len())
    }

    fn data_property(&mut self, p: &DataProperty) -> Result<DataProperty, E> {
        self.leaf(p, p.as_str().len())
    }

    fn individual(&mut self, i: &Individual) -> Result<Individual, E> {
        self.leaf(i, ind_retained_bytes(i))
    }

    fn range(&mut self, r: &DataRange) -> Result<DataRange, E> {
        use DataRange::*;
        Ok(match r {
            IntersectionOf(rs) => IntersectionOf(self.set(rs, Self::range)?),
            UnionOf(rs) => UnionOf(self.set(rs, Self::range)?),
            ComplementOf(r) => ComplementOf(self.boxed(r.as_ref(), Self::range)?),
            OneOf(ls) => OneOf(self.set(ls, |c, l| c.leaf(l, lit_retained_bytes(l)))?),
            DatatypeRestriction(d, fs) => DatatypeRestriction(
                self.leaf(d, d.as_str().len())?,
                self.set(fs, |c, f| {
                    c.leaf(
                        f,
                        f.facet
                            .as_str()
                            .len()
                            .saturating_add(lit_retained_bytes(&f.value)),
                    )
                })?,
            ),
            Datatype(_) => self.leaf(r, dr_retained_bytes(r))?,
        })
    }

    fn class(&mut self, c: &ClassExpression) -> Result<ClassExpression, E> {
        use ClassExpression::*;
        let filler = |copier: &mut Self, f: &Option<Box<ClassExpression>>| {
            f.as_deref()
                .map(|c| copier.boxed(c, Self::class))
                .transpose()
        };
        let range = |copier: &mut Self, r: &Option<DataRange>| {
            r.as_ref().map(|r| copier.range(r)).transpose()
        };
        Ok(match c {
            ObjectIntersectionOf(cs) => ObjectIntersectionOf(self.set(cs, Self::class)?),
            ObjectUnionOf(cs) => ObjectUnionOf(self.set(cs, Self::class)?),
            ObjectComplementOf(c) => ObjectComplementOf(self.boxed(c.as_ref(), Self::class)?),
            ObjectOneOf(is) => ObjectOneOf(self.set(is, Self::individual)?),
            ObjectSomeValuesFrom(p, c) => ObjectSomeValuesFrom(
                self.object_property(p)?,
                self.boxed(c.as_ref(), Self::class)?,
            ),
            ObjectAllValuesFrom(p, c) => ObjectAllValuesFrom(
                self.object_property(p)?,
                self.boxed(c.as_ref(), Self::class)?,
            ),
            ObjectMinCardinality(n, p, c) => {
                ObjectMinCardinality(*n, self.object_property(p)?, filler(self, c)?)
            }
            ObjectMaxCardinality(n, p, c) => {
                ObjectMaxCardinality(*n, self.object_property(p)?, filler(self, c)?)
            }
            ObjectExactCardinality(n, p, c) => {
                ObjectExactCardinality(*n, self.object_property(p)?, filler(self, c)?)
            }
            DataSomeValuesFrom(ps, r) => {
                DataSomeValuesFrom(self.vec(ps, Self::data_property)?, self.range(r)?)
            }
            DataAllValuesFrom(ps, r) => {
                DataAllValuesFrom(self.vec(ps, Self::data_property)?, self.range(r)?)
            }
            DataMinCardinality(n, p, r) => {
                DataMinCardinality(*n, self.data_property(p)?, range(self, r)?)
            }
            DataMaxCardinality(n, p, r) => {
                DataMaxCardinality(*n, self.data_property(p)?, range(self, r)?)
            }
            DataExactCardinality(n, p, r) => {
                DataExactCardinality(*n, self.data_property(p)?, range(self, r)?)
            }
            Class(_) | ObjectHasValue(..) | ObjectHasSelf(_) | DataHasValue(..) => {
                self.leaf(c, ce_retained_bytes(c))?
            }
        })
    }

    fn axiom(&mut self, k: &AxiomKind) -> Result<AxiomKind, E> {
        use AxiomKind::*;
        Ok(match k {
            SubClassOf(a, b) => SubClassOf(self.class(a)?, self.class(b)?),
            EquivalentClasses(cs) => EquivalentClasses(self.set(cs, Self::class)?),
            DisjointClasses(cs) => DisjointClasses(self.bag(cs, Self::class)?),
            DisjointUnion(c, cs) => {
                DisjointUnion(self.leaf(c, c.as_str().len())?, self.bag(cs, Self::class)?)
            }
            SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), p) => SubObjectPropertyOf(
                SubObjectPropertyExpression::Chain(self.vec(ps, Self::object_property)?),
                self.object_property(p)?,
            ),
            EquivalentObjectProperties(ps) => {
                EquivalentObjectProperties(self.set(ps, Self::object_property)?)
            }
            DisjointObjectProperties(ps) => {
                DisjointObjectProperties(self.bag(ps, Self::object_property)?)
            }
            ObjectPropertyDomain(p, c) => {
                ObjectPropertyDomain(self.object_property(p)?, self.class(c)?)
            }
            ObjectPropertyRange(p, c) => {
                ObjectPropertyRange(self.object_property(p)?, self.class(c)?)
            }
            EquivalentDataProperties(ps) => {
                EquivalentDataProperties(self.set(ps, Self::data_property)?)
            }
            DisjointDataProperties(ps) => {
                DisjointDataProperties(self.bag(ps, Self::data_property)?)
            }
            DataPropertyDomain(p, c) => DataPropertyDomain(self.data_property(p)?, self.class(c)?),
            DataPropertyRange(p, r) => DataPropertyRange(self.data_property(p)?, self.range(r)?),
            DatatypeDefinition(d, r) => {
                DatatypeDefinition(self.leaf(d, d.as_str().len())?, self.range(r)?)
            }
            HasKey(c, ops, dps) => HasKey(
                self.class(c)?,
                self.set(ops, Self::object_property)?,
                self.set(dps, Self::data_property)?,
            ),
            SameIndividual(is) => SameIndividual(self.set(is, Self::individual)?),
            DifferentIndividuals(is) => DifferentIndividuals(self.bag(is, Self::individual)?),
            ClassAssertion(c, i) => ClassAssertion(self.class(c)?, self.individual(i)?),
            Declaration(_)
            | SubObjectPropertyOf(SubObjectPropertyExpression::Expression(_), _)
            | InverseObjectProperties(..)
            | FunctionalObjectProperty(_)
            | InverseFunctionalObjectProperty(_)
            | ReflexiveObjectProperty(_)
            | IrreflexiveObjectProperty(_)
            | SymmetricObjectProperty(_)
            | AsymmetricObjectProperty(_)
            | TransitiveObjectProperty(_)
            | SubDataPropertyOf(..)
            | FunctionalDataProperty(_)
            | ObjectPropertyAssertion(..)
            | NegativeObjectPropertyAssertion(..)
            | DataPropertyAssertion(..)
            | NegativeDataPropertyAssertion(..)
            | AnnotationAssertion(..)
            | SubAnnotationPropertyOf(..)
            | AnnotationPropertyDomain(..)
            | AnnotationPropertyRange(..) => self.leaf(k, axiom_retained_heap_bytes(k))?,
        })
    }
}
