//! OWL 2 QL (OWL 2 Profiles §3).

use super::GrammarSink;
use super::{Broken, EL_QL_FORBIDDEN_DATATYPES, broken};
use crate::model::*;

const ENTITIES: &str = "OWL 2 Profiles §3.2.1";
const CLASSES: &str = "OWL 2 Profiles §3.2.3";
const RANGES: &str = "OWL 2 Profiles §3.2.4";
const AXIOMS: &str = "OWL 2 Profiles §3.2.5";

// IrreflexiveObjectProperty is not allowed: the ObjectPropertyAxiom production of
// §3.2.5 omits it, although the feature list of §3 names it. The W3C test case
// New-Feature-IrreflexiveProperty-001 follows the grammar.

fn is_thing(c: &ClassExpression) -> bool {
    matches!(c, ClassExpression::Class(c) if c.as_str() == crate::vocab::OWL_THING)
}

/// subClassExpression := Class | ObjectSomeValuesFrom(OPE owl:Thing) |
/// DataSomeValuesFrom(DPE DataRange)
fn sub<E>(c: &ClassExpression, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    use ClassExpression as C;
    match c {
        C::Class(_) => {}
        C::ObjectSomeValuesFrom(_, f) if is_thing(f) => {}
        C::ObjectSomeValuesFrom(..) => out(Some((
            CLASSES,
            format_args!(
                "ObjectSomeValuesFrom with a filler other than owl:Thing is not allowed as a subclass expression"
            ),
        )))?,
        C::DataSomeValuesFrom(ps, r) => data_some(ps, r, out)?,
        other => out(Some((
            CLASSES,
            format_args!(
                "{} is not allowed as a subclass expression",
                other.type_name()
            ),
        )))?,
    }
    Ok(())
}

/// superClassExpression := Class | ObjectIntersectionOf(super…) |
/// ObjectComplementOf(sub) | ObjectSomeValuesFrom(OPE Class) | DataSomeValuesFrom
fn sup<E>(c: &ClassExpression, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    use ClassExpression as C;
    match c {
        C::Class(_) => {}
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                sup(c, out)?;
            }
        }
        C::ObjectComplementOf(c) => sub(c, out)?,
        C::ObjectSomeValuesFrom(_, f) if matches!(**f, C::Class(_)) => {}
        C::ObjectSomeValuesFrom(..) => out(Some((
            CLASSES,
            format_args!(
                "ObjectSomeValuesFrom with a filler other than a class is not allowed as a superclass expression"
            ),
        )))?,
        C::DataSomeValuesFrom(ps, r) => data_some(ps, r, out)?,
        other => out(Some((
            CLASSES,
            format_args!(
                "{} is not allowed as a superclass expression",
                other.type_name()
            ),
        )))?,
    }
    Ok(())
}

fn data_some<E>(ps: &[DataProperty], r: &DataRange, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    if ps.len() != 1 {
        out(Some((
            CLASSES,
            format_args!("DataSomeValuesFrom with several data properties is not allowed"),
        )))?;
    }
    dr(r, out)?;
    Ok(())
}

fn dr<E>(r: &DataRange, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    match r {
        DataRange::Datatype(_) => {}
        DataRange::IntersectionOf(rs) => {
            for r in rs {
                dr(r, out)?;
            }
        }
        other => out(Some((
            RANGES,
            format_args!(
                "{} is not allowed",
                match other {
                    DataRange::UnionOf(_) => "DataUnionOf",
                    DataRange::ComplementOf(_) => "DataComplementOf",
                    DataRange::OneOf(_) => "DataOneOf",
                    _ => "DatatypeRestriction",
                }
            ),
        )))?,
    }
    Ok(())
}

pub(super) fn axiom(ax: &Axiom) -> Vec<Broken> {
    let mut result = Vec::new();
    visit(ax, &mut |event| {
        if let Some((rule, message)) = event {
            result.push(broken(rule, message.to_string()));
        }
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap_or_else(|never| match never {});
    result
}

/// Visit the grammar and entity constraints of one axiom without building
/// a signature, individual list or intermediate diagnostic vector.
pub fn visit<E>(ax: &Axiom, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    use AxiomKind as K;
    match &ax.kind {
        K::SubClassOf(a, b) => {
            sub(a, out)?;
            sup(b, out)?;
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                sub(c, out)?;
            }
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                sub(c, out)?;
            }
        }
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(_), _) => out(Some((
            AXIOMS,
            format_args!("SubObjectPropertyOf with a property chain is not allowed"),
        )))?,
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c) => sup(c, out)?,
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => dr(r, out)?,
        K::ClassAssertion(c, _) => {
            if !matches!(c, ClassExpression::Class(_)) {
                out(Some((
                    AXIOMS,
                    format_args!(
                        "ClassAssertion with a class expression other than a class is not allowed"
                    ),
                )))?;
            }
        }
        K::DisjointUnion(..)
        | K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::IrreflexiveObjectProperty(_)
        | K::TransitiveObjectProperty(_)
        | K::FunctionalDataProperty(_)
        | K::HasKey(..)
        | K::SameIndividual(_)
        | K::NegativeObjectPropertyAssertion(..)
        | K::NegativeDataPropertyAssertion(..)
        | K::DlSafeRule(_) => out(Some((
            AXIOMS,
            format_args!("{} is not allowed", ax.axiom_type().name()),
        )))?,
        _ => {}
    }
    let mut forbidden = [false; EL_QL_FORBIDDEN_DATATYPES.len()];
    let mut anonymous = false;
    if !matches!(ax.kind, K::Declaration(_)) {
        visit_axiom_entities(&ax.kind, &mut |entity| {
            out(None)?;
            match entity {
                EntityRef::Datatype(d) => {
                    if let Some(i) = EL_QL_FORBIDDEN_DATATYPES.iter().position(|&s| s == d) {
                        forbidden[i] = true;
                    }
                }
                EntityRef::AnonymousIndividual if !matches!(ax.kind, K::DlSafeRule(_)) => {
                    anonymous = true
                }
                _ => {}
            }
            Ok::<(), E>(())
        })?;
    }
    super::report_terms(
        EL_QL_FORBIDDEN_DATATYPES,
        forbidden,
        ENTITIES,
        "datatype",
        out,
    )?;
    if anonymous {
        out(Some((
            ENTITIES,
            format_args!("anonymous individuals are not allowed"),
        )))?;
    }
    Ok(())
}
