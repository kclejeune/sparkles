//! OWL 2 RL (OWL 2 Profiles §4).

use super::GrammarSink;
use super::{Broken, broken};
use crate::model::*;
use crate::vocab;

const ENTITIES: &str = "OWL 2 Profiles §4.2.1";
const CLASSES: &str = "OWL 2 Profiles §4.2.3";
const RANGES: &str = "OWL 2 Profiles §4.2.4";
const AXIOMS: &str = "OWL 2 Profiles §4.2.5";

fn is_thing(c: &ClassExpression) -> bool {
    matches!(c, ClassExpression::Class(c) if c.as_str() == vocab::OWL_THING)
}

fn thing<E>(out: &mut GrammarSink<'_, E>, position: &str) -> Result<(), E> {
    out(None)?;
    out(Some((
        CLASSES,
        format_args!("owl:Thing is not allowed as a {position} expression"),
    )))?;
    Ok(())
}

/// subClassExpression of §4.2.3.
fn sub<E>(c: &ClassExpression, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    use ClassExpression as C;
    match c {
        C::Class(_) if is_thing(c) => thing(out, "subclass")?,
        C::Class(_) | C::ObjectOneOf(_) | C::ObjectHasValue(..) | C::DataHasValue(..) => {}
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                sub(c, out)?;
            }
        }
        C::ObjectSomeValuesFrom(_, f) => {
            if !is_thing(f) {
                sub(f, out)?;
            }
        }
        C::DataSomeValuesFrom(_, r) => dr(r, out)?,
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

/// superClassExpression of §4.2.3.
fn sup<E>(c: &ClassExpression, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    use ClassExpression as C;
    match c {
        C::Class(_) if is_thing(c) => thing(out, "superclass")?,
        C::Class(_) | C::ObjectHasValue(..) | C::DataHasValue(..) => {}
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                sup(c, out)?;
            }
        }
        C::ObjectComplementOf(c) => sub(c, out)?,
        C::ObjectAllValuesFrom(_, c) => sup(c, out)?,
        C::ObjectMaxCardinality(n, _, f) => {
            if *n > 1 {
                out(Some((
                    CLASSES,
                    format_args!("ObjectMaxCardinality above 1 is not allowed"),
                )))?;
            }
            if let Some(f) = f
                && !is_thing(f)
            {
                sub(f, out)?;
            }
        }
        C::DataAllValuesFrom(_, r) => dr(r, out)?,
        C::DataMaxCardinality(n, _, r) => {
            if *n > 1 {
                out(Some((
                    CLASSES,
                    format_args!("DataMaxCardinality above 1 is not allowed"),
                )))?;
            }
            if let Some(r) = r {
                dr(r, out)?;
            }
        }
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

/// equivClassExpression of §4.2.3.
fn equiv<E>(c: &ClassExpression, out: &mut GrammarSink<'_, E>) -> Result<(), E> {
    out(None)?;
    use ClassExpression as C;
    match c {
        C::Class(_) if is_thing(c) => thing(out, "equivalent class")?,
        C::Class(_) | C::ObjectHasValue(..) | C::DataHasValue(..) => {}
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                equiv(c, out)?;
            }
        }
        other => out(Some((
            CLASSES,
            format_args!("{} is not allowed in EquivalentClasses", other.type_name()),
        )))?,
    }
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
                equiv(c, out)?;
            }
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                sub(c, out)?;
            }
        }
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c) => sup(c, out)?,
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => dr(r, out)?,
        K::HasKey(c, ..) => sub(c, out)?,
        K::ClassAssertion(c, _) => sup(c, out)?,
        K::DisjointUnion(..) | K::ReflexiveObjectProperty(_) | K::DlSafeRule(_) => out(Some((
            AXIOMS,
            format_args!("{} is not allowed", ax.axiom_type().name()),
        )))?,
        _ => {}
    }
    if matches!(ax.kind, K::Declaration(_)) {
        return Ok(());
    }
    const TYPES: [&str; 2] = [vocab::OWL_REAL, vocab::OWL_RATIONAL];
    const PROPERTIES: [&str; 4] = [
        vocab::OWL_TOP_OBJECT_PROPERTY,
        vocab::OWL_BOTTOM_OBJECT_PROPERTY,
        vocab::OWL_TOP_DATA_PROPERTY,
        vocab::OWL_BOTTOM_DATA_PROPERTY,
    ];
    let mut types = [false; TYPES.len()];
    let mut objects = [false; PROPERTIES.len()];
    let mut data = [false; PROPERTIES.len()];
    visit_axiom_entities(&ax.kind, &mut |entity| {
        out(None)?;
        match entity {
            EntityRef::Datatype(d) => {
                if let Some(i) = TYPES.iter().position(|&s| s == d) {
                    types[i] = true;
                }
            }
            EntityRef::ObjectProperty(p) => {
                if let Some(i) = PROPERTIES.iter().position(|&s| s == p.as_str()) {
                    objects[i] = true;
                }
            }
            EntityRef::DataProperty(p) => {
                if let Some(i) = PROPERTIES.iter().position(|&s| s == p.as_str()) {
                    data[i] = true;
                }
            }
            _ => {}
        }
        Ok::<(), E>(())
    })?;
    super::report_terms(TYPES, types, ENTITIES, "datatype", out)?;
    super::report_terms(PROPERTIES, objects, ENTITIES, "property", out)?;
    super::report_terms(PROPERTIES, data, ENTITIES, "property", out)
}
