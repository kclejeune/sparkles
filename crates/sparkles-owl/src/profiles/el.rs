//! OWL 2 EL (OWL 2 Profiles §2).

use super::{Broken, EL_QL_FORBIDDEN_DATATYPES, broken, datatypes, individuals};
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

const ENTITIES: &str = "OWL 2 Profiles §2.2.1";
const PROPERTIES: &str = "OWL 2 Profiles §2.2.2";
const CLASSES: &str = "OWL 2 Profiles §2.2.3";
const RANGES: &str = "OWL 2 Profiles §2.2.4";
const AXIOMS: &str = "OWL 2 Profiles §2.2.5";
const GLOBAL: &str = "OWL 2 Profiles §2.2.6";

fn ope(p: &ObjectPropertyExpression, out: &mut Vec<Broken>) {
    if let ObjectPropertyExpression::InverseOf(_) = p {
        out.push(broken(PROPERTIES, "ObjectInverseOf is not allowed"));
    }
}

fn ce(c: &ClassExpression, out: &mut Vec<Broken>) {
    use ClassExpression as C;
    match c {
        C::Class(_) | C::DataHasValue(..) => {}
        C::ObjectIntersectionOf(cs) => cs.iter().for_each(|c| ce(c, out)),
        C::ObjectOneOf(is) => {
            if is.len() != 1 {
                out.push(broken(
                    CLASSES,
                    "ObjectOneOf with more than one individual is not allowed",
                ));
            }
        }
        C::ObjectSomeValuesFrom(p, c) => {
            ope(p, out);
            ce(c, out);
        }
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => ope(p, out),
        C::DataSomeValuesFrom(_, r) => dr(r, out),
        other => out.push(broken(
            CLASSES,
            format!("{} is not allowed", other.type_name()),
        )),
    }
}

fn dr(r: &DataRange, out: &mut Vec<Broken>) {
    match r {
        DataRange::Datatype(_) => {}
        DataRange::IntersectionOf(rs) => rs.iter().for_each(|r| dr(r, out)),
        DataRange::OneOf(ls) if ls.len() == 1 => {}
        DataRange::OneOf(_) => out.push(broken(
            RANGES,
            "DataOneOf with more than one literal is not allowed",
        )),
        DataRange::UnionOf(_) => out.push(broken(RANGES, "DataUnionOf is not allowed")),
        DataRange::ComplementOf(_) => out.push(broken(RANGES, "DataComplementOf is not allowed")),
        DataRange::DatatypeRestriction(..) => {
            out.push(broken(RANGES, "DatatypeRestriction is not allowed"))
        }
    }
}

/// The rules of one axiom.
pub(super) fn axiom(ax: &Axiom) -> Vec<Broken> {
    axiom_kind(&ax.kind)
}

/// The rules of one axiom, without its annotations.
pub(super) fn axiom_kind(kind: &AxiomKind) -> Vec<Broken> {
    axiom_kind_with(kind, false)
}

/// The rules of one axiom, without its annotations, and without the rule against
/// anonymous individuals when `anonymous` allows them.
pub(super) fn axiom_kind_with(kind: &AxiomKind, anonymous: bool) -> Vec<Broken> {
    use AxiomKind as K;
    let mut out = Vec::new();
    match kind {
        K::SubClassOf(a, b) => {
            ce(a, &mut out);
            ce(b, &mut out);
        }
        K::EquivalentClasses(cs) => cs.iter().for_each(|c| ce(c, &mut out)),
        K::DisjointClasses(cs) => cs.iter().for_each(|c| ce(c, &mut out)),
        K::SubObjectPropertyOf(sub, sup) => {
            match sub {
                SubObjectPropertyExpression::Expression(p) => ope(p, &mut out),
                SubObjectPropertyExpression::Chain(ps) => ps.iter().for_each(|p| ope(p, &mut out)),
            }
            ope(sup, &mut out);
        }
        K::EquivalentObjectProperties(ps) => ps.iter().for_each(|p| ope(p, &mut out)),
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            ope(p, &mut out);
            ce(c, &mut out);
        }
        K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => ope(p, &mut out),
        K::DataPropertyDomain(_, c) => ce(c, &mut out),
        K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => dr(r, &mut out),
        K::HasKey(c, ops, _) => {
            ce(c, &mut out);
            ops.iter().for_each(|p| ope(p, &mut out));
        }
        K::ClassAssertion(c, _) => ce(c, &mut out),
        K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
            ope(p, &mut out)
        }
        K::DisjointUnion(..)
        | K::DisjointObjectProperties(_)
        | K::InverseObjectProperties(..)
        | K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::IrreflexiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::AsymmetricObjectProperty(_)
        | K::DisjointDataProperties(_) => out.push(broken(
            AXIOMS,
            format!("{} is not allowed", kind.axiom_type().name()),
        )),
        _ => {}
    }
    for d in datatypes(kind) {
        if EL_QL_FORBIDDEN_DATATYPES.contains(&d.as_str()) {
            out.push(broken(
                ENTITIES,
                format!("the datatype <{d}> is not allowed"),
            ));
        }
    }
    if !anonymous
        && individuals(kind)
            .iter()
            .any(|i| matches!(i, Individual::Anonymous(_)))
    {
        out.push(broken(ENTITIES, "anonymous individuals are not allowed"));
    }
    out
}

/// Whether an axiom certainly breaks no rule of [`axiom_kind`], decided without
/// allocating. It answers `false` for every axiom that breaks a rule and for some that
/// break none, such as those with data ranges or literals, whose datatypes only
/// [`axiom_kind`] checks, so a caller that needs the rules falls back to it then.
pub(super) fn certainly_el(kind: &AxiomKind) -> bool {
    use AxiomKind as K;
    fn named(i: &Individual) -> bool {
        matches!(i, Individual::Named(_))
    }
    fn plain(p: &ObjectPropertyExpression) -> bool {
        matches!(p, ObjectPropertyExpression::Property(_))
    }
    // SAFETY: `.text.sparkles_idx` is a valid Linux ELF executable `.text.*` input section.
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".text.sparkles_idx"))]
    fn ce(c: &ClassExpression) -> bool {
        use ClassExpression as C;
        match c {
            C::Class(_) => true,
            C::ObjectIntersectionOf(cs) => cs.iter().all(ce),
            C::ObjectOneOf(is) => is.len() == 1 && is.iter().all(named),
            C::ObjectSomeValuesFrom(p, c) => plain(p) && ce(c),
            C::ObjectHasValue(p, i) => plain(p) && named(i),
            C::ObjectHasSelf(p) => plain(p),
            // the data restrictions name datatypes, and the rest are outside OWL 2 EL
            _ => false,
        }
    }
    match kind {
        // a declaration names a datatype without using it
        K::Declaration(_) => true,
        K::SubClassOf(a, b) => ce(a) && ce(b),
        K::EquivalentClasses(cs) => cs.iter().all(ce),
        K::DisjointClasses(cs) => cs.iter().all(ce),
        K::SubObjectPropertyOf(sub, sup) => {
            plain(sup)
                && match sub {
                    SubObjectPropertyExpression::Expression(p) => plain(p),
                    SubObjectPropertyExpression::Chain(ps) => ps.iter().all(plain),
                }
        }
        K::EquivalentObjectProperties(ps) => ps.iter().all(plain),
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => plain(p) && ce(c),
        K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => plain(p),
        K::ClassAssertion(c, i) => ce(c) && named(i),
        K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => {
            plain(p) && named(a) && named(b)
        }
        K::SameIndividual(is) => is.iter().all(named),
        K::DifferentIndividuals(is) => is.iter().all(named),
        // the remaining types are left to the full check
        _ => false,
    }
}

/// Whether an axiom breaks any local rule of OWL 2 EL (without the global property-chain
/// range restriction and allowing anonymous individuals, matching
/// `!axiom_kind_with(kind, true).is_empty()`), decided without heap allocation and
/// polling `poll` every `poll_step` AST nodes.
pub(super) fn breaks_with_anonymous_polled<E>(
    kind: &AxiomKind,
    poll_step: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    fn forbidden_dt(iri: &str) -> bool {
        EL_QL_FORBIDDEN_DATATYPES.contains(&iri)
    }
    fn lit_breaks(l: &Literal) -> bool {
        l.language().is_none() && forbidden_dt(l.datatype())
    }
    fn ope_breaks(p: &ObjectPropertyExpression) -> bool {
        matches!(p, ObjectPropertyExpression::InverseOf(_))
    }
    fn tick<E>(
        visited: &mut usize,
        step: usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        *visited += 1;
        if (*visited).is_multiple_of(step) {
            poll()?;
        }
        Ok(())
    }
    fn dr_breaks<E>(
        r: &DataRange,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        tick(visited, step, poll)?;
        match r {
            DataRange::Datatype(d) => Ok(forbidden_dt(d.as_str())),
            DataRange::IntersectionOf(rs) => {
                for r in rs {
                    if dr_breaks(r, step, visited, poll)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            DataRange::OneOf(ls) => Ok(ls.len() != 1 || ls.iter().any(lit_breaks)),
            DataRange::UnionOf(_)
            | DataRange::ComplementOf(_)
            | DataRange::DatatypeRestriction(..) => Ok(true),
        }
    }
    fn ce_breaks<E>(
        c: &ClassExpression,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use ClassExpression as C;
        tick(visited, step, poll)?;
        match c {
            C::Class(_) => Ok(false),
            C::DataHasValue(_, l) => Ok(lit_breaks(l)),
            C::ObjectIntersectionOf(cs) => {
                for c in cs {
                    if ce_breaks(c, step, visited, poll)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            C::ObjectOneOf(is) => Ok(is.len() != 1),
            C::ObjectSomeValuesFrom(p, c) => {
                if ope_breaks(p) {
                    return Ok(true);
                }
                ce_breaks(c, step, visited, poll)
            }
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => Ok(ope_breaks(p)),
            C::DataSomeValuesFrom(_, r) => dr_breaks(r, step, visited, poll),
            _ => Ok(true),
        }
    }

    use AxiomKind as K;
    let step = poll_step.max(1);
    let mut visited = 0usize;
    tick(&mut visited, step, poll)?;
    match kind {
        // Declarations name a datatype without using it (`datatypes()` clears them).
        K::Declaration(_) => Ok(false),
        K::SubClassOf(a, b) => {
            Ok(ce_breaks(a, step, &mut visited, poll)? || ce_breaks(b, step, &mut visited, poll)?)
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                if ce_breaks(c, step, &mut visited, poll)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                if ce_breaks(c, step, &mut visited, poll)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::SubObjectPropertyOf(sub, sup) => {
            if ope_breaks(sup) {
                return Ok(true);
            }
            match sub {
                SubObjectPropertyExpression::Expression(p) => Ok(ope_breaks(p)),
                SubObjectPropertyExpression::Chain(ps) => {
                    for p in ps {
                        tick(&mut visited, step, poll)?;
                        if ope_breaks(p) {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                }
            }
        }
        K::EquivalentObjectProperties(ps) => {
            for p in ps {
                tick(&mut visited, step, poll)?;
                if ope_breaks(p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            Ok(ope_breaks(p) || ce_breaks(c, step, &mut visited, poll)?)
        }
        K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => Ok(ope_breaks(p)),
        K::DataPropertyDomain(_, c) => ce_breaks(c, step, &mut visited, poll),
        K::DataPropertyRange(_, r) => dr_breaks(r, step, &mut visited, poll),
        K::DatatypeDefinition(d, r) => {
            Ok(forbidden_dt(d.as_str()) || dr_breaks(r, step, &mut visited, poll)?)
        }
        K::HasKey(c, ops, _) => {
            if ce_breaks(c, step, &mut visited, poll)? {
                return Ok(true);
            }
            for p in ops {
                tick(&mut visited, step, poll)?;
                if ope_breaks(p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::ClassAssertion(c, _) => ce_breaks(c, step, &mut visited, poll),
        K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
            Ok(ope_breaks(p))
        }
        K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
            Ok(lit_breaks(l))
        }
        K::AnnotationAssertion(_, _, AnnotationValue::Literal(l)) => Ok(lit_breaks(l)),
        K::DisjointUnion(..)
        | K::DisjointObjectProperties(_)
        | K::InverseObjectProperties(..)
        | K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::IrreflexiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::AsymmetricObjectProperty(_)
        | K::DisjointDataProperties(_) => Ok(true),
        _ => Ok(false),
    }
}

/// The global restriction of §2.2.6 on the ranges of property chains.
pub(super) struct El {
    /// the ranges each object property has, through its superproperties
    ranges: BTreeMap<ObjectProperty, BTreeSet<ClassExpression>>,
}

impl El {
    pub(super) fn new<'a>(axioms: impl Iterator<Item = &'a Axiom>) -> El {
        let mut sup: BTreeMap<ObjectProperty, BTreeSet<ObjectProperty>> = BTreeMap::new();
        let mut direct: BTreeMap<ObjectProperty, BTreeSet<ClassExpression>> = BTreeMap::new();
        for ax in axioms {
            match &ax.kind {
                AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(ObjectPropertyExpression::Property(a)),
                    ObjectPropertyExpression::Property(b),
                ) => {
                    sup.entry(a.clone()).or_default().insert(b.clone());
                }
                AxiomKind::ObjectPropertyRange(ObjectPropertyExpression::Property(p), c) => {
                    direct.entry(p.clone()).or_default().insert(c.clone());
                }
                // equivalent properties are subproperties of each other
                AxiomKind::EquivalentObjectProperties(ps) => {
                    let named: Vec<&ObjectProperty> = ps
                        .iter()
                        .filter_map(|p| match p {
                            ObjectPropertyExpression::Property(p) => Some(p),
                            ObjectPropertyExpression::InverseOf(_) => None,
                        })
                        .collect();
                    for a in &named {
                        for b in &named {
                            if a != b {
                                sup.entry((*a).clone()).or_default().insert((*b).clone());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let mut props: BTreeSet<ObjectProperty> = sup.keys().cloned().collect();
        props.extend(direct.keys().cloned());
        let mut ranges = BTreeMap::new();
        for p in props {
            let mut seen = BTreeSet::new();
            let mut stack = vec![p.clone()];
            let mut rs = BTreeSet::new();
            while let Some(q) = stack.pop() {
                if !seen.insert(q.clone()) {
                    continue;
                }
                if let Some(d) = direct.get(&q) {
                    rs.extend(d.iter().cloned());
                }
                if let Some(s) = sup.get(&q) {
                    stack.extend(s.iter().cloned());
                }
            }
            ranges.insert(p, rs);
        }
        El { ranges }
    }

    pub(super) fn chain_ranges(&self, ax: &Axiom) -> Vec<Broken> {
        let AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(ps),
            ObjectPropertyExpression::Property(p),
        ) = &ax.kind
        else {
            return Vec::new();
        };
        let Some(ObjectPropertyExpression::Property(last)) = ps.last() else {
            return Vec::new();
        };
        let empty = BTreeSet::new();
        let want = self.ranges.get(p).unwrap_or(&empty);
        let have = self.ranges.get(last).unwrap_or(&empty);
        want.iter()
            .filter(|c| !have.contains(*c))
            .map(|c| {
                broken(
                    GLOBAL,
                    format!(
                        "the range {c} of <{}> is not a range of the chain's last property <{}>",
                        p.as_str(),
                        last.as_str()
                    ),
                )
            })
            .collect()
    }
}
