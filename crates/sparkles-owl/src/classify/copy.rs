//! Admit and copy the operands of an axiom without cloning a whole subtree between
//! cancellation checks.

use super::dl_reduce::btree_set_bytes;
use super::polled::{CopySetKey, insert_checked};
use crate::model::*;
use std::collections::BTreeSet;

/// Copy an excluded axiom, admitting its heap before each allocation. Callers own the
/// slot that holds the resulting axiom. A zero-byte call checks whether copying or
/// comparing the current operands should stop.
#[doc(hidden)]
pub fn copy_axiom_checked<E>(
    axiom: &AxiomKind,
    mut admit: impl FnMut(usize) -> Result<(), E>,
) -> Result<AxiomKind, E> {
    Copier::new(&mut admit).axiom(axiom)
}

pub(super) fn copy_range_checked<E>(
    range: &DataRange,
    mut admit: impl FnMut(usize) -> Result<(), E>,
) -> Result<DataRange, E> {
    Copier::new(&mut admit).range(range)
}

pub(super) fn copy_class_checked<E>(
    class: &ClassExpression,
    mut admit: impl FnMut(usize) -> Result<(), E>,
) -> Result<ClassExpression, E> {
    Copier::new(&mut admit).class(class)
}

const TEXT_POLL_BYTES: usize = 64 * 1024;

struct Copier<'a, E> {
    admit: &'a mut dyn FnMut(usize) -> Result<(), E>,
    copy_remaining: usize,
    comparison_steps: usize,
}

impl<'a, E> Copier<'a, E> {
    fn new(admit: &'a mut dyn FnMut(usize) -> Result<(), E>) -> Self {
        Self {
            admit,
            copy_remaining: TEXT_POLL_BYTES,
            comparison_steps: 0,
        }
    }

    fn text(&mut self, value: &str) -> Result<String, E> {
        (self.admit)(value.len())?;
        let mut out = String::with_capacity(value.len());
        let mut start = 0;
        while start < value.len() {
            let end = value.floor_char_boundary((start + self.copy_remaining).min(value.len()));
            out.push_str(&value[start..end]);
            self.copy_remaining -= end - start;
            start = end;
            // With fewer than four bytes left the next UTF-8 character might
            // not fit. Check now and start a fresh interval.
            if self.copy_remaining < 4 {
                (self.admit)(0)?;
                self.copy_remaining = TEXT_POLL_BYTES;
            }
        }
        Ok(out)
    }

    fn iri(&mut self, iri: &Iri) -> Result<Iri, E> {
        Ok(Iri::new_unchecked(self.text(iri.as_str())?))
    }

    fn literal(&mut self, literal: &Literal) -> Result<Literal, E> {
        let value = self.text(literal.value())?;
        // All parts already came from a parsed RDF literal. Move the copied
        // strings into the same RDF representation without validating them again.
        let rdf = if let Some(language) = literal.language() {
            let language = self.text(language)?;
            if let Some(direction) = literal.as_rdf().direction() {
                oxrdf::Literal::new_directional_language_tagged_literal_unchecked(
                    value, language, direction,
                )
            } else {
                oxrdf::Literal::new_language_tagged_literal_unchecked(value, language)
            }
        } else if literal.datatype() == crate::vocab::XSD_STRING {
            oxrdf::Literal::new_simple_literal(value)
        } else {
            let datatype = Iri::new_unchecked(self.text(literal.datatype())?);
            oxrdf::Literal::new_typed_literal(value, datatype)
        };
        Ok(Literal(rdf))
    }

    fn boxed<T>(
        &mut self,
        value: &T,
        copy: impl FnOnce(&mut Self, &T) -> Result<T, E>,
    ) -> Result<Box<T>, E> {
        (self.admit)(size_of::<T>())?;
        Ok(Box::new(copy(self, value)?))
    }

    fn vec<T>(
        &mut self,
        values: &[T],
        copy: impl Fn(&mut Self, &T) -> Result<T, E>,
    ) -> Result<Vec<T>, E> {
        (self.admit)(values.len().saturating_mul(size_of::<T>()))?;
        let mut out = Vec::with_capacity(values.len());
        for value in values {
            out.push(copy(self, value)?);
        }
        Ok(out)
    }

    fn set<T: CopySetKey>(
        &mut self,
        values: &BTreeSet<T>,
        copy: impl Fn(&mut Self, &T) -> Result<T, E>,
    ) -> Result<BTreeSet<T>, E> {
        (self.admit)(btree_set_bytes::<T>(values.len()))?;
        let mut out = BTreeSet::new();
        for value in values {
            let owned = copy(self, value)?;
            insert_checked(&mut out, owned, &mut self.comparison_steps, || {
                #[cfg(test)]
                super::admission_test::hit(super::admission_test::Point::AxiomCopySetComparePoll {
                    operands: values.len(),
                });
                #[cfg(test)]
                COPY_SET_COMPARE_POLL.with(|hook| {
                    if hook.borrow_mut().as_mut().is_some_and(|poll| poll()) {
                        COPY_SET_COMPARE_STOP.set(true);
                    }
                });
                (self.admit)(0)
            })?;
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
        Ok(match p {
            ObjectPropertyExpression::Property(p) => {
                ObjectPropertyExpression::Property(ObjectProperty(self.iri(&p.0)?))
            }
            ObjectPropertyExpression::InverseOf(p) => {
                ObjectPropertyExpression::InverseOf(ObjectProperty(self.iri(&p.0)?))
            }
        })
    }

    fn data_property(&mut self, p: &DataProperty) -> Result<DataProperty, E> {
        Ok(DataProperty(self.iri(&p.0)?))
    }

    fn individual(&mut self, i: &Individual) -> Result<Individual, E> {
        Ok(match i {
            Individual::Named(i) => Individual::Named(NamedIndividual(self.iri(&i.0)?)),
            Individual::Anonymous(i) => Individual::anonymous(self.text(i.label())?),
        })
    }

    fn range(&mut self, r: &DataRange) -> Result<DataRange, E> {
        use DataRange::*;
        Ok(match r {
            IntersectionOf(rs) => IntersectionOf(self.set(rs, Self::range)?),
            UnionOf(rs) => UnionOf(self.set(rs, Self::range)?),
            ComplementOf(r) => ComplementOf(self.boxed(r.as_ref(), Self::range)?),
            OneOf(ls) => OneOf(self.set(ls, Self::literal)?),
            DatatypeRestriction(d, fs) => DatatypeRestriction(
                crate::model::Datatype(self.iri(&d.0)?),
                self.set(fs, |c, f| {
                    Ok(FacetRestriction {
                        facet: c.iri(&f.facet)?,
                        value: c.literal(&f.value)?,
                    })
                })?,
            ),
            Datatype(d) => Datatype(crate::model::Datatype(self.iri(&d.0)?)),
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
            Class(c) => Class(crate::model::Class(self.iri(&c.0)?)),
            ObjectHasValue(p, i) => ObjectHasValue(self.object_property(p)?, self.individual(i)?),
            ObjectHasSelf(p) => ObjectHasSelf(self.object_property(p)?),
            DataHasValue(p, l) => DataHasValue(self.data_property(p)?, self.literal(l)?),
        })
    }

    fn axiom(&mut self, k: &AxiomKind) -> Result<AxiomKind, E> {
        use AxiomKind::*;
        Ok(match k {
            SubClassOf(a, b) => SubClassOf(self.class(a)?, self.class(b)?),
            EquivalentClasses(cs) => EquivalentClasses(self.set(cs, Self::class)?),
            DisjointClasses(cs) => DisjointClasses(self.bag(cs, Self::class)?),
            DisjointUnion(c, cs) => {
                DisjointUnion(Class(self.iri(&c.0)?), self.bag(cs, Self::class)?)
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
                DatatypeDefinition(Datatype(self.iri(&d.0)?), self.range(r)?)
            }
            HasKey(c, ops, dps) => HasKey(
                self.class(c)?,
                self.set(ops, Self::object_property)?,
                self.set(dps, Self::data_property)?,
            ),
            SameIndividual(is) => SameIndividual(self.set(is, Self::individual)?),
            DifferentIndividuals(is) => DifferentIndividuals(self.bag(is, Self::individual)?),
            ClassAssertion(c, i) => ClassAssertion(self.class(c)?, self.individual(i)?),
            Declaration(e) => Declaration(Entity::of_kind(e.kind(), self.iri(e.iri())?)),
            SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(self.object_property(sub)?),
                    self.object_property(sup)?,
                )
            }
            InverseObjectProperties(a, b) => {
                InverseObjectProperties(self.object_property(a)?, self.object_property(b)?)
            }
            FunctionalObjectProperty(p) => FunctionalObjectProperty(self.object_property(p)?),
            InverseFunctionalObjectProperty(p) => {
                InverseFunctionalObjectProperty(self.object_property(p)?)
            }
            ReflexiveObjectProperty(p) => ReflexiveObjectProperty(self.object_property(p)?),
            IrreflexiveObjectProperty(p) => IrreflexiveObjectProperty(self.object_property(p)?),
            SymmetricObjectProperty(p) => SymmetricObjectProperty(self.object_property(p)?),
            AsymmetricObjectProperty(p) => AsymmetricObjectProperty(self.object_property(p)?),
            TransitiveObjectProperty(p) => TransitiveObjectProperty(self.object_property(p)?),
            SubDataPropertyOf(sub, sup) => {
                SubDataPropertyOf(self.data_property(sub)?, self.data_property(sup)?)
            }
            FunctionalDataProperty(p) => FunctionalDataProperty(self.data_property(p)?),
            ObjectPropertyAssertion(p, a, b) => ObjectPropertyAssertion(
                self.object_property(p)?,
                self.individual(a)?,
                self.individual(b)?,
            ),
            NegativeObjectPropertyAssertion(p, a, b) => NegativeObjectPropertyAssertion(
                self.object_property(p)?,
                self.individual(a)?,
                self.individual(b)?,
            ),
            DataPropertyAssertion(p, i, l) => DataPropertyAssertion(
                self.data_property(p)?,
                self.individual(i)?,
                self.literal(l)?,
            ),
            NegativeDataPropertyAssertion(p, i, l) => NegativeDataPropertyAssertion(
                self.data_property(p)?,
                self.individual(i)?,
                self.literal(l)?,
            ),
            AnnotationAssertion(p, s, v) => AnnotationAssertion(
                AnnotationProperty(self.iri(&p.0)?),
                match s {
                    AnnotationSubject::Iri(i) => AnnotationSubject::Iri(self.iri(i)?),
                    AnnotationSubject::Anonymous(i) => {
                        AnnotationSubject::Anonymous(AnonymousIndividual(self.text(i.label())?))
                    }
                },
                match v {
                    AnnotationValue::Iri(i) => AnnotationValue::Iri(self.iri(i)?),
                    AnnotationValue::Anonymous(i) => {
                        AnnotationValue::Anonymous(AnonymousIndividual(self.text(i.label())?))
                    }
                    AnnotationValue::Literal(l) => AnnotationValue::Literal(self.literal(l)?),
                },
            ),
            SubAnnotationPropertyOf(sub, sup) => SubAnnotationPropertyOf(
                AnnotationProperty(self.iri(&sub.0)?),
                AnnotationProperty(self.iri(&sup.0)?),
            ),
            AnnotationPropertyDomain(p, d) => {
                AnnotationPropertyDomain(AnnotationProperty(self.iri(&p.0)?), self.iri(d)?)
            }
            AnnotationPropertyRange(p, r) => {
                AnnotationPropertyRange(AnnotationProperty(self.iri(&p.0)?), self.iri(r)?)
            }
            DlSafeRule(rule) => DlSafeRule(crate::model::DlSafeRule {
                body: self.vec(&rule.body, Self::swrl_atom)?,
                head: self.vec(&rule.head, Self::swrl_atom)?,
            }),
        })
    }

    fn swrl_iarg(&mut self, a: &SwrlIArg) -> Result<SwrlIArg, E> {
        match a {
            SwrlIArg::Variable(v) => Ok(SwrlIArg::Variable(SwrlVariable(self.iri(&v.0)?))),
            SwrlIArg::Individual(i) => Ok(SwrlIArg::Individual(self.individual(i)?)),
        }
    }

    fn swrl_darg(&mut self, a: &SwrlDArg) -> Result<SwrlDArg, E> {
        match a {
            SwrlDArg::Variable(v) => Ok(SwrlDArg::Variable(SwrlVariable(self.iri(&v.0)?))),
            SwrlDArg::Literal(l) => Ok(SwrlDArg::Literal(self.literal(l)?)),
        }
    }

    fn swrl_atom(&mut self, atom: &SwrlAtom) -> Result<SwrlAtom, E> {
        Ok(match atom {
            SwrlAtom::ClassAtom(c, a) => SwrlAtom::ClassAtom(self.class(c)?, self.swrl_iarg(a)?),
            SwrlAtom::DataRangeAtom(r, a) => {
                SwrlAtom::DataRangeAtom(self.range(r)?, self.swrl_darg(a)?)
            }
            SwrlAtom::ObjectPropertyAtom(p, a1, a2) => SwrlAtom::ObjectPropertyAtom(
                self.object_property(p)?,
                self.swrl_iarg(a1)?,
                self.swrl_iarg(a2)?,
            ),
            SwrlAtom::DataPropertyAtom(p, a1, a2) => SwrlAtom::DataPropertyAtom(
                self.data_property(p)?,
                self.swrl_iarg(a1)?,
                self.swrl_darg(a2)?,
            ),
            SwrlAtom::BuiltInAtom(bi, args) => {
                SwrlAtom::BuiltInAtom(self.iri(bi)?, self.vec(args, Self::swrl_darg)?)
            }
            SwrlAtom::SameIndividualAtom(a1, a2) => {
                SwrlAtom::SameIndividualAtom(self.swrl_iarg(a1)?, self.swrl_iarg(a2)?)
            }
            SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
                SwrlAtom::DifferentIndividualsAtom(self.swrl_iarg(a1)?, self.swrl_iarg(a2)?)
            }
        })
    }
}

#[cfg(test)]
thread_local! {
    static COPY_SET_COMPARE_POLL: std::cell::RefCell<Option<Box<dyn FnMut() -> bool>>> = const { std::cell::RefCell::new(None) };
    static COPY_SET_COMPARE_STOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r4_copy_stops_inside_large_exclusion_literal() {
        let value = "é".repeat(256 * 1024);
        let axiom = AxiomKind::DataPropertyAssertion(
            DataProperty::new("urn:p"),
            Individual::named("urn:i"),
            Literal::simple(value.clone()),
        );
        let mut admitted_value = false;
        let mut checks_after_admission = 0;
        let result = copy_axiom_checked(&axiom, |bytes| {
            if admitted_value && bytes == 0 {
                checks_after_admission += 1;
                if checks_after_admission == 2 {
                    return Err("stop during literal copy");
                }
            }
            admitted_value |= bytes >= value.len();
            Ok(())
        });
        assert!(matches!(result, Err("stop during literal copy")));
        assert_eq!(copy_axiom_checked(&axiom, |_| Ok::<_, ()>(())), Ok(axiom));
    }

    #[test]
    fn r4_copy_stops_inside_nested_set_comparison() {
        let value = "a".repeat(5 * 1024 * 1024);
        let expression = |end| {
            ClassExpression::and([
                ClassExpression::Class(Class::new("urn:class")),
                ClassExpression::DataHasValue(
                    DataProperty::new("urn:p"),
                    Literal::simple(format!("{value}{end}")),
                ),
            ])
        };
        let axiom = AxiomKind::EquivalentClasses([expression(0), expression(1)].into());
        let mut comparisons = 0;
        // This test hook stops at a chunk inside the structural comparison and is
        // independent of polls that happen while copying either operand.
        COPY_SET_COMPARE_POLL.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                comparisons += 1;
                comparisons == 2
            }));
        });
        let result = copy_axiom_checked(&axiom, |bytes| {
            if bytes == 0 && COPY_SET_COMPARE_STOP.get() {
                Err("stop during set comparison")
            } else {
                Ok(())
            }
        });
        COPY_SET_COMPARE_POLL.with(|hook| hook.borrow_mut().take());
        COPY_SET_COMPARE_STOP.set(false);
        assert!(matches!(result, Err("stop during set comparison")));
        assert_eq!(copy_axiom_checked(&axiom, |_| Ok::<_, ()>(())), Ok(axiom));
    }
}
