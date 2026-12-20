//! Logical probes used by ontology review and explanations.
use crate::{AxiomKind as A, ClassExpression as C, Individual, classify::Taxonomy};

/// A witness to the negation of the requested entailment. Refuting its
/// existence proves the entailment. Empty means that only a direct assertion
/// is checked. A fresh witness does not impose a unique-name assumption.
pub fn entailment_probes(goal: &A, witness: impl Fn() -> Individual) -> Vec<A> {
    match goal {
        A::SubClassOf(a, b) => {
            let i = witness();
            vec![
                A::ClassAssertion(a.clone(), i.clone()),
                A::ClassAssertion(C::not(b.clone()), i),
            ]
        }
        A::EquivalentClasses(cs) if cs.len() >= 2 => {
            // A counterexample belongs to some operand but not to all.
            let i = witness();
            vec![
                A::ClassAssertion(C::ObjectUnionOf(cs.clone()), i.clone()),
                A::ClassAssertion(C::not(C::ObjectIntersectionOf(cs.clone())), i),
            ]
        }
        A::DisjointClasses(cs) if cs.len() == 2 => {
            let i = witness();
            cs.iter()
                .map(|c| A::ClassAssertion(c.clone(), i.clone()))
                .collect()
        }
        A::SameIndividual(xs) if xs.len() == 2 => {
            vec![A::DifferentIndividuals(xs.iter().cloned().collect())]
        }
        A::DifferentIndividuals(xs) if xs.len() == 2 && xs.iter().next() != xs.iter().last() => {
            vec![A::SameIndividual(xs.iter().cloned().collect())]
        }
        A::SubObjectPropertyOf(sub, sup) => {
            use crate::SubObjectPropertyExpression as Sub;
            let chain = match sub {
                Sub::Expression(p) => std::slice::from_ref(p),
                Sub::Chain(ps) => ps.as_slice(),
            };
            let source = witness();
            let mut previous = source.clone();
            let mut rows = Vec::with_capacity(chain.len() + 1);
            for p in chain {
                let next = witness();
                rows.push(A::ObjectPropertyAssertion(
                    p.clone(),
                    previous,
                    next.clone(),
                ));
                previous = next;
            }
            rows.push(A::NegativeObjectPropertyAssertion(
                sup.clone(),
                source,
                previous,
            ));
            rows
        }
        A::ReflexiveObjectProperty(p) | A::IrreflexiveObjectProperty(p) => {
            let i = witness();
            if matches!(goal, A::ReflexiveObjectProperty(..)) {
                vec![A::NegativeObjectPropertyAssertion(p.clone(), i.clone(), i)]
            } else {
                vec![A::ObjectPropertyAssertion(p.clone(), i.clone(), i)]
            }
        }
        A::SymmetricObjectProperty(p) | A::AsymmetricObjectProperty(p) => {
            let (a, b) = (witness(), witness());
            let reverse = if matches!(goal, A::SymmetricObjectProperty(..)) {
                A::NegativeObjectPropertyAssertion(p.clone(), b.clone(), a.clone())
            } else {
                A::ObjectPropertyAssertion(p.clone(), b.clone(), a.clone())
            };
            vec![A::ObjectPropertyAssertion(p.clone(), a, b), reverse]
        }
        A::TransitiveObjectProperty(p) => {
            let (a, b, c) = (witness(), witness(), witness());
            vec![
                A::ObjectPropertyAssertion(p.clone(), a.clone(), b.clone()),
                A::ObjectPropertyAssertion(p.clone(), b, c.clone()),
                A::NegativeObjectPropertyAssertion(p.clone(), a, c),
            ]
        }
        A::FunctionalObjectProperty(p) | A::InverseFunctionalObjectProperty(p) => {
            let a = witness();
            let b = witness();
            let c = witness();
            let edge = |x: Individual| {
                if matches!(goal, A::FunctionalObjectProperty(..)) {
                    A::ObjectPropertyAssertion(p.clone(), a.clone(), x)
                } else {
                    A::ObjectPropertyAssertion(p.clone(), x, a.clone())
                }
            };
            vec![
                edge(b.clone()),
                edge(c.clone()),
                A::DifferentIndividuals(vec![b, c].into()),
            ]
        }
        A::ClassAssertion(c, i) => vec![A::ClassAssertion(C::not(c.clone()), i.clone())],
        A::ObjectPropertyAssertion(p, a, b) => vec![A::NegativeObjectPropertyAssertion(
            p.clone(),
            a.clone(),
            b.clone(),
        )],
        A::NegativeObjectPropertyAssertion(p, a, b) => {
            vec![A::ObjectPropertyAssertion(p.clone(), a.clone(), b.clone())]
        }
        A::DataPropertyAssertion(p, a, b) => vec![A::NegativeDataPropertyAssertion(
            p.clone(),
            a.clone(),
            b.clone(),
        )],
        A::NegativeDataPropertyAssertion(p, a, b) => {
            vec![A::DataPropertyAssertion(p.clone(), a.clone(), b.clone())]
        }
        A::ObjectPropertyDomain(p, c) | A::ObjectPropertyRange(p, c) => {
            let a = witness();
            let b = witness();
            let i = if matches!(goal, A::ObjectPropertyDomain(..)) {
                &a
            } else {
                &b
            };
            vec![
                A::ClassAssertion(C::not(c.clone()), i.clone()),
                A::ObjectPropertyAssertion(p.clone(), a, b),
            ]
        }
        _ => vec![],
    }
}

/// Return no verdict for axioms outside the named class hierarchy.
pub fn hierarchy_entails(t: &Taxonomy, goal: &A) -> Option<bool> {
    match goal {
        A::SubClassOf(C::Class(a), C::Class(b)) => Some(
            a == b
                || a == &crate::Class::nothing()
                || t.is_unsatisfiable(a)
                || b == &crate::Class::thing()
                || t.is_subclass(a, b),
        ),
        A::EquivalentClasses(cs) => {
            let mut classes = cs.iter().map(C::as_class);
            let a = classes.next()??;
            classes.try_fold(true, |ok, b| {
                let b = b?;
                Some(ok && t.is_subclass(a, b) && t.is_subclass(b, a))
            })
        }
        _ => None,
    }
}

/// Change RDF identities, including nested RDF 1.2 triple terms and literal
/// datatypes. Lexical values, language tags and blank node identities survive.
pub fn replace_iri(
    value: &mut oxrdf::Term,
    from: &oxrdf::NamedNode,
    to: &oxrdf::NamedNode,
) -> bool {
    use oxrdf::{Literal, NamedOrBlankNode, Term};
    match value {
        Term::NamedNode(n) if n == from => {
            *n = to.clone();
            true
        }
        Term::Literal(l) if l.language().is_none() && l.datatype() == from.as_ref() => {
            *l = Literal::new_typed_literal(l.value(), to.clone());
            true
        }
        Term::Triple(t) => {
            let mut changed = false;
            if let NamedOrBlankNode::NamedNode(n) = &mut t.subject
                && n == from
            {
                *n = to.clone();
                changed = true;
            }
            if t.predicate == *from {
                t.predicate = to.clone();
                changed = true;
            }
            replace_iri(&mut t.object, from, to) || changed
        }
        _ => false,
    }
}

#[test]
fn recursive_rename_keeps_lexical_values() {
    use oxrdf::{Literal, NamedNode, Term, Triple};
    let a = NamedNode::new_unchecked("urn:a");
    let b = NamedNode::new_unchecked("urn:b");
    let term = |n: &NamedNode| {
        Term::Triple(Box::new(Triple::new(
            n.clone(),
            n.clone(),
            Triple::new(
                n.clone(),
                n.clone(),
                Literal::new_typed_literal("urn:a", n.clone()),
            ),
        )))
    };
    let mut value = term(&a);
    assert!(replace_iri(&mut value, &a, &b));
    assert_eq!(value, term(&b));
}
