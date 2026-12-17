//! OWL 2 EL (OWL 2 Profiles §2).

use super::{
    Broken, BrokenMsg, BrokenRef, EL_QL_FORBIDDEN_DATATYPES, broken, datatypes, individuals,
};
use crate::model::*;
use crate::vocab;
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
        | K::DisjointDataProperties(_)
        | K::DlSafeRule(_) => out.push(broken(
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
        | K::DisjointDataProperties(_)
        | K::DlSafeRule(_) => Ok(true),
        _ => Ok(false),
    }
}

/// Outcome of an allocation-free, cooperatively polled EL profile and item 805
/// rewrite-trigger scan of one logical axiom (after excluding `top_inclusion`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElTopScan {
    /// Inside OWL 2 EL (allowing anonymous individuals) and not a rewrite trigger.
    InEl,
    /// Outside OWL 2 EL and not a rewrite trigger.
    OutsideEl,
    /// Triggers item 805's rewrite planner (`HasKey` eligible for rewriting or a
    /// nontrivial mention of `owl:topObjectProperty`).
    RewriteTrigger,
}

/// First rule of [`axiom_kind_with`] (with `anonymous = true`) broken by `kind`, returning
/// a borrowed [`BrokenRef`] without allocating a `Vec<Broken>`, owned `String`s, or a
/// `BTreeSet` signature, while polling `poll` every `poll_step` AST nodes.
pub(super) fn first_with_anonymous_polled<'a, E>(
    kind: &'a AxiomKind,
    poll_step: usize,
    visited: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<BrokenRef<'a>>, E> {
    #[inline]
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
    #[inline]
    fn ope_first<'a>(p: &ObjectPropertyExpression) -> Option<BrokenRef<'a>> {
        matches!(p, ObjectPropertyExpression::InverseOf(_))
            .then(|| BrokenRef::static_msg(PROPERTIES, "ObjectInverseOf is not allowed"))
    }
    #[inline]
    fn note_dt<'a>(iri: &'a str, best: &mut Option<&'a str>) {
        if EL_QL_FORBIDDEN_DATATYPES.contains(&iri) && best.is_none_or(|b| iri < b) {
            *best = Some(iri);
        }
    }
    #[inline]
    fn note_lit<'a>(l: &'a Literal, best: &mut Option<&'a str>) {
        if l.language().is_none() {
            note_dt(l.datatype(), best);
        }
    }
    fn dr_first<'a, E>(
        r: &'a DataRange,
        best: &mut Option<&'a str>,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Option<BrokenRef<'a>>, E> {
        tick(visited, step, poll)?;
        match r {
            DataRange::Datatype(d) => {
                note_dt(d.as_str(), best);
                Ok(None)
            }
            DataRange::IntersectionOf(rs) => {
                for r in rs {
                    if let Some(b) = dr_first(r, best, step, visited, poll)? {
                        return Ok(Some(b));
                    }
                }
                Ok(None)
            }
            DataRange::OneOf(ls) if ls.len() == 1 => {
                if let Some(l) = ls.iter().next() {
                    note_lit(l, best);
                }
                Ok(None)
            }
            DataRange::OneOf(_) => Ok(Some(BrokenRef::static_msg(
                RANGES,
                "DataOneOf with more than one literal is not allowed",
            ))),
            DataRange::UnionOf(_) => Ok(Some(BrokenRef::static_msg(
                RANGES,
                "DataUnionOf is not allowed",
            ))),
            DataRange::ComplementOf(_) => Ok(Some(BrokenRef::static_msg(
                RANGES,
                "DataComplementOf is not allowed",
            ))),
            DataRange::DatatypeRestriction(..) => Ok(Some(BrokenRef::static_msg(
                RANGES,
                "DatatypeRestriction is not allowed",
            ))),
        }
    }
    fn ce_first<'a, E>(
        c: &'a ClassExpression,
        best: &mut Option<&'a str>,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Option<BrokenRef<'a>>, E> {
        use ClassExpression as C;
        tick(visited, step, poll)?;
        match c {
            C::Class(_) => Ok(None),
            C::DataHasValue(_, l) => {
                note_lit(l, best);
                Ok(None)
            }
            C::ObjectIntersectionOf(cs) => {
                for c in cs {
                    if let Some(b) = ce_first(c, best, step, visited, poll)? {
                        return Ok(Some(b));
                    }
                }
                Ok(None)
            }
            C::ObjectOneOf(is) => Ok((is.len() != 1).then(|| {
                BrokenRef::static_msg(
                    CLASSES,
                    "ObjectOneOf with more than one individual is not allowed",
                )
            })),
            C::ObjectSomeValuesFrom(p, inner) => {
                if let Some(b) = ope_first(p) {
                    return Ok(Some(b));
                }
                ce_first(inner, best, step, visited, poll)
            }
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => Ok(ope_first(p)),
            C::DataSomeValuesFrom(_, r) => dr_first(r, best, step, visited, poll),
            other => Ok(Some(BrokenRef {
                rule: CLASSES,
                msg: BrokenMsg::NotAllowed(other.type_name()),
            })),
        }
    }

    use AxiomKind as K;
    let step = poll_step.max(1);
    tick(visited, step, poll)?;
    let mut best: Option<&'a str> = None;
    let structural = match kind {
        K::Declaration(_) => return Ok(None),
        K::SubClassOf(a, b) => match ce_first(a, &mut best, step, visited, poll)? {
            Some(b) => Some(b),
            None => ce_first(b, &mut best, step, visited, poll)?,
        },
        K::EquivalentClasses(cs) => {
            let mut hit = None;
            for c in cs {
                if let Some(b) = ce_first(c, &mut best, step, visited, poll)? {
                    hit = Some(b);
                    break;
                }
            }
            hit
        }
        K::DisjointClasses(cs) => {
            let mut hit = None;
            for c in cs {
                if let Some(b) = ce_first(c, &mut best, step, visited, poll)? {
                    hit = Some(b);
                    break;
                }
            }
            hit
        }
        K::SubObjectPropertyOf(sub, sup) => {
            let sub_hit = match sub {
                SubObjectPropertyExpression::Expression(p) => ope_first(p),
                SubObjectPropertyExpression::Chain(ps) => {
                    let mut hit = None;
                    for p in ps {
                        tick(visited, step, poll)?;
                        if let Some(b) = ope_first(p) {
                            hit = Some(b);
                            break;
                        }
                    }
                    hit
                }
            };
            sub_hit.or_else(|| ope_first(sup))
        }
        K::EquivalentObjectProperties(ps) => {
            let mut hit = None;
            for p in ps {
                tick(visited, step, poll)?;
                if let Some(b) = ope_first(p) {
                    hit = Some(b);
                    break;
                }
            }
            hit
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => match ope_first(p) {
            Some(b) => Some(b),
            None => ce_first(c, &mut best, step, visited, poll)?,
        },
        K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => ope_first(p),
        K::DataPropertyDomain(_, c) => ce_first(c, &mut best, step, visited, poll)?,
        K::DataPropertyRange(_, r) => dr_first(r, &mut best, step, visited, poll)?,
        K::DatatypeDefinition(d, r) => {
            note_dt(d.as_str(), &mut best);
            dr_first(r, &mut best, step, visited, poll)?
        }
        K::HasKey(c, ops, _) => match ce_first(c, &mut best, step, visited, poll)? {
            Some(b) => Some(b),
            None => {
                let mut hit = None;
                for p in ops {
                    tick(visited, step, poll)?;
                    if let Some(b) = ope_first(p) {
                        hit = Some(b);
                        break;
                    }
                }
                hit
            }
        },
        K::ClassAssertion(c, _) => ce_first(c, &mut best, step, visited, poll)?,
        K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
            ope_first(p)
        }
        K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
            note_lit(l, &mut best);
            None
        }
        K::AnnotationAssertion(_, _, AnnotationValue::Literal(l)) => {
            note_lit(l, &mut best);
            None
        }
        K::DisjointUnion(..)
        | K::DisjointObjectProperties(_)
        | K::InverseObjectProperties(..)
        | K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::IrreflexiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::AsymmetricObjectProperty(_)
        | K::DisjointDataProperties(_)
        | K::DlSafeRule(_) => Some(BrokenRef {
            rule: AXIOMS,
            msg: BrokenMsg::NotAllowed(kind.axiom_type().name()),
        }),
        _ => None,
    };
    if structural.is_some() {
        return Ok(structural);
    }
    Ok(best.map(|d| BrokenRef {
        rule: ENTITIES,
        msg: BrokenMsg::ForbiddenDatatype(d),
    }))
}

/// First rule of [`axiom_kind_with`] (with `anonymous = true`) broken by `kind`, returning
/// on the first structural violation without allocating a `Vec<Broken>` or collecting the
/// axiom's signature in a `BTreeSet`.
pub(super) fn first_with_anonymous(kind: &AxiomKind) -> Option<Broken> {
    let mut visited = 0usize;
    first_with_anonymous_polled(kind, usize::MAX, &mut visited, &mut || {
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap_or_else(|e| match e {})
    .map(|b| b.to_broken())
}

/// Fused allocation-free, cooperatively polled EL profile check and item 805 rewrite
/// trigger scan for one axiom (caller must filter out non-logical axioms and
/// `index::top_inclusion` first). Accumulates AST-node ticks into `visited` across both
/// axioms and operands, polling `poll` every `poll_step` nodes.
pub(super) fn breaks_and_top_with_anonymous_polled<E>(
    kind: &AxiomKind,
    allow_data_keys: bool,
    poll_step: usize,
    visited: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<ElTopScan, E> {
    #[inline]
    fn is_top(p: &ObjectPropertyExpression) -> bool {
        p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
    }
    #[inline]
    fn forbidden_dt(iri: &str) -> bool {
        EL_QL_FORBIDDEN_DATATYPES.contains(&iri)
    }
    #[inline]
    fn lit_breaks(l: &Literal) -> bool {
        l.language().is_none() && forbidden_dt(l.datatype())
    }
    #[inline]
    fn ope_breaks(p: &ObjectPropertyExpression) -> bool {
        matches!(p, ObjectPropertyExpression::InverseOf(_))
    }
    #[inline]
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
    fn ce_has_top<E>(
        c: &ClassExpression,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use ClassExpression as C;
        tick(visited, step, poll)?;
        match c {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for elem in cs {
                    if ce_has_top(elem, step, visited, poll)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            C::ObjectComplementOf(f) => ce_has_top(f, step, visited, poll),
            C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => {
                Ok(is_top(p) || ce_has_top(f, step, visited, poll)?)
            }
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => Ok(is_top(p)),
            C::ObjectMinCardinality(_, p, f)
            | C::ObjectMaxCardinality(_, p, f)
            | C::ObjectExactCardinality(_, p, f) => {
                if is_top(p) {
                    return Ok(true);
                }
                match f {
                    Some(inner) => ce_has_top(inner, step, visited, poll),
                    None => Ok(false),
                }
            }
            _ => Ok(false),
        }
    }
    fn ce_scan<E>(
        c: &ClassExpression,
        el_broken: &mut bool,
        step: usize,
        visited: &mut usize,
        poll: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use ClassExpression as C;
        tick(visited, step, poll)?;
        match c {
            C::Class(_) => Ok(false),
            C::DataHasValue(_, l) => {
                if !*el_broken && lit_breaks(l) {
                    *el_broken = true;
                }
                Ok(false)
            }
            C::ObjectIntersectionOf(cs) => {
                for elem in cs {
                    if ce_scan(elem, el_broken, step, visited, poll)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            C::ObjectOneOf(is) => {
                if is.len() != 1 {
                    *el_broken = true;
                }
                Ok(false)
            }
            C::ObjectSomeValuesFrom(p, f) => {
                if is_top(p) {
                    return Ok(true);
                }
                if ope_breaks(p) {
                    *el_broken = true;
                }
                ce_scan(f, el_broken, step, visited, poll)
            }
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => {
                if is_top(p) {
                    return Ok(true);
                }
                if ope_breaks(p) {
                    *el_broken = true;
                }
                Ok(false)
            }
            C::DataSomeValuesFrom(_, r) => {
                if !*el_broken && dr_breaks(r, step, visited, poll)? {
                    *el_broken = true;
                }
                Ok(false)
            }
            C::ObjectUnionOf(cs) => {
                *el_broken = true;
                for elem in cs {
                    if ce_has_top(elem, step, visited, poll)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            C::ObjectComplementOf(f) => {
                *el_broken = true;
                ce_has_top(f, step, visited, poll)
            }
            C::ObjectAllValuesFrom(p, f) => {
                *el_broken = true;
                if is_top(p) {
                    return Ok(true);
                }
                ce_has_top(f, step, visited, poll)
            }
            C::ObjectMinCardinality(_, p, f)
            | C::ObjectMaxCardinality(_, p, f)
            | C::ObjectExactCardinality(_, p, f) => {
                *el_broken = true;
                if is_top(p) {
                    return Ok(true);
                }
                match f {
                    Some(inner) => ce_has_top(inner, step, visited, poll),
                    None => Ok(false),
                }
            }
            _ => {
                *el_broken = true;
                Ok(false)
            }
        }
    }

    use AxiomKind as K;
    let step = poll_step.max(1);
    tick(visited, step, poll)?;
    let mut el_broken = false;
    match kind {
        K::Declaration(_) => Ok(ElTopScan::InEl),
        K::SubClassOf(a, b) => {
            if ce_scan(a, &mut el_broken, step, visited, poll)?
                || ce_scan(b, &mut el_broken, step, visited, poll)?
            {
                return Ok(ElTopScan::RewriteTrigger);
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                if ce_scan(c, &mut el_broken, step, visited, poll)? {
                    return Ok(ElTopScan::RewriteTrigger);
                }
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                if ce_scan(c, &mut el_broken, step, visited, poll)? {
                    return Ok(ElTopScan::RewriteTrigger);
                }
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::DisjointUnion(_, cs) => {
            for c in cs {
                if ce_has_top(c, step, visited, poll)? {
                    return Ok(ElTopScan::RewriteTrigger);
                }
            }
            Ok(ElTopScan::OutsideEl)
        }
        K::SubObjectPropertyOf(sub, sup) => {
            if is_top(sup) {
                return Ok(ElTopScan::RewriteTrigger);
            }
            if ope_breaks(sup) {
                el_broken = true;
            }
            match sub {
                SubObjectPropertyExpression::Expression(p) => {
                    if is_top(p) {
                        return Ok(ElTopScan::RewriteTrigger);
                    }
                    if ope_breaks(p) {
                        el_broken = true;
                    }
                }
                SubObjectPropertyExpression::Chain(ps) => {
                    for p in ps {
                        tick(visited, step, poll)?;
                        if is_top(p) {
                            return Ok(ElTopScan::RewriteTrigger);
                        }
                        if ope_breaks(p) {
                            el_broken = true;
                        }
                    }
                }
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::EquivalentObjectProperties(ps) => {
            for p in ps {
                tick(visited, step, poll)?;
                if is_top(p) {
                    return Ok(ElTopScan::RewriteTrigger);
                }
                if ope_breaks(p) {
                    el_broken = true;
                }
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::DisjointObjectProperties(ps) => {
            for p in ps {
                tick(visited, step, poll)?;
                if is_top(p) {
                    return Ok(ElTopScan::RewriteTrigger);
                }
            }
            Ok(ElTopScan::OutsideEl)
        }
        K::InverseObjectProperties(p, q) => {
            if is_top(p) || is_top(q) {
                Ok(ElTopScan::RewriteTrigger)
            } else {
                Ok(ElTopScan::OutsideEl)
            }
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            if is_top(p) {
                return Ok(ElTopScan::RewriteTrigger);
            }
            if ope_breaks(p) {
                el_broken = true;
            }
            if ce_scan(c, &mut el_broken, step, visited, poll)? {
                return Ok(ElTopScan::RewriteTrigger);
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p) => {
            if is_top(p) {
                Ok(ElTopScan::RewriteTrigger)
            } else {
                Ok(ElTopScan::OutsideEl)
            }
        }
        K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => {
            if is_top(p) {
                Ok(ElTopScan::RewriteTrigger)
            } else if ope_breaks(p) {
                Ok(ElTopScan::OutsideEl)
            } else {
                Ok(ElTopScan::InEl)
            }
        }
        K::DataPropertyDomain(_, c) => {
            if ce_scan(c, &mut el_broken, step, visited, poll)? {
                return Ok(ElTopScan::RewriteTrigger);
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::DataPropertyRange(_, r) => Ok(if dr_breaks(r, step, visited, poll)? {
            ElTopScan::OutsideEl
        } else {
            ElTopScan::InEl
        }),
        K::DatatypeDefinition(d, r) => {
            if forbidden_dt(d.as_str()) || dr_breaks(r, step, visited, poll)? {
                Ok(ElTopScan::OutsideEl)
            } else {
                Ok(ElTopScan::InEl)
            }
        }
        K::HasKey(c, ops, ds) => {
            let object_key = !ops.is_empty() && ds.is_empty();
            let data_key = allow_data_keys && !ds.is_empty();
            if object_key || data_key {
                return Ok(ElTopScan::RewriteTrigger);
            }
            if ce_scan(c, &mut el_broken, step, visited, poll)? {
                return Ok(ElTopScan::RewriteTrigger);
            }
            for p in ops {
                tick(visited, step, poll)?;
                if is_top(p) {
                    return Ok(ElTopScan::RewriteTrigger);
                }
                if ope_breaks(p) {
                    el_broken = true;
                }
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::ClassAssertion(c, _) => {
            if ce_scan(c, &mut el_broken, step, visited, poll)? {
                return Ok(ElTopScan::RewriteTrigger);
            }
            Ok(if el_broken {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
            if is_top(p) {
                Ok(ElTopScan::RewriteTrigger)
            } else if ope_breaks(p) {
                Ok(ElTopScan::OutsideEl)
            } else {
                Ok(ElTopScan::InEl)
            }
        }
        K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
            Ok(if lit_breaks(l) {
                ElTopScan::OutsideEl
            } else {
                ElTopScan::InEl
            })
        }
        K::AnnotationAssertion(_, _, AnnotationValue::Literal(l)) => Ok(if lit_breaks(l) {
            ElTopScan::OutsideEl
        } else {
            ElTopScan::InEl
        }),
        K::DisjointDataProperties(_) | K::DlSafeRule(_) => Ok(ElTopScan::OutsideEl),
        _ => Ok(ElTopScan::InEl),
    }
}

/// The global restriction of §2.2.6 on the ranges of property chains.
pub(super) struct El {
    sup: BTreeMap<ObjectProperty, BTreeSet<ObjectProperty>>,
    direct: BTreeMap<ObjectProperty, BTreeSet<ClassExpression>>,
}

impl El {
    pub(super) fn new<'a>(axioms: impl Iterator<Item = &'a Axiom>) -> El {
        Self::new_polled(axioms, &mut || Ok::<_, std::convert::Infallible>(())).unwrap()
    }

    pub(super) fn new_polled<'a, E>(
        axioms: impl Iterator<Item = &'a Axiom>,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<El, E> {
        let mut steps = 0;
        let mut sup: BTreeMap<ObjectProperty, BTreeSet<ObjectProperty>> = BTreeMap::new();
        let mut direct: BTreeMap<ObjectProperty, BTreeSet<ClassExpression>> = BTreeMap::new();
        for ax in axioms {
            super::dl::tick(&mut steps, stop)?;
            match &ax.kind {
                AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Expression(ObjectPropertyExpression::Property(a)),
                    ObjectPropertyExpression::Property(b),
                ) => {
                    sup.entry(a.clone()).or_default().insert(b.clone());
                }
                AxiomKind::ObjectPropertyRange(ObjectPropertyExpression::Property(p), c)
                    if !super::exceeds_reader_nesting(ax, || {
                        super::dl::tick(&mut steps, stop)
                    })? =>
                {
                    direct.entry(p.clone()).or_default().insert(c.clone());
                }
                AxiomKind::EquivalentObjectProperties(ps) => {
                    // EL projects onto named members before choosing the hub.
                    let mut hub: Option<&ObjectProperty> = None;
                    for role in ps {
                        super::dl::tick(&mut steps, stop)?;
                        let ObjectPropertyExpression::Property(p) = role else {
                            continue;
                        };
                        if let Some(a) = hub {
                            sup.entry(a.clone()).or_default().insert(p.clone());
                            sup.entry(p.clone()).or_default().insert(a.clone());
                        } else {
                            hub = Some(p);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(El { sup, direct })
    }

    fn ranges<E>(
        &self,
        p: &ObjectProperty,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<BTreeSet<&ClassExpression>, E> {
        let mut steps = 0;
        let mut seen = BTreeSet::new();
        super::walk_roles(&self.sup, p, &mut seen, &mut steps, stop, |_| false)?;
        let mut ranges = BTreeSet::new();
        for role in seen {
            super::dl::tick(&mut steps, stop)?;
            if let Some(direct) = self.direct.get(role) {
                for range in direct {
                    super::dl::tick(&mut steps, stop)?;
                    ranges.insert(range);
                }
            }
        }
        Ok(ranges)
    }

    pub(super) fn chain_ranges(&self, ax: &Axiom) -> Vec<Broken> {
        self.chain_ranges_polled(ax, &mut || Ok::<_, std::convert::Infallible>(()))
            .unwrap()
    }

    pub(super) fn chain_ranges_polled<E>(
        &self,
        ax: &Axiom,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<Broken>, E> {
        let AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(ps),
            ObjectPropertyExpression::Property(p),
        ) = &ax.kind
        else {
            return Ok(Vec::new());
        };
        let Some(ObjectPropertyExpression::Property(last)) = ps.last() else {
            return Ok(Vec::new());
        };
        if self.direct.is_empty() || p == last {
            return Ok(Vec::new());
        }
        let want = self.ranges(p, stop)?;
        if want.is_empty() {
            return Ok(Vec::new());
        }
        let have = self.ranges(last, stop)?;
        let mut out = Vec::new();
        for c in want.difference(&have) {
            stop()?;
            out.push(broken(
                GLOBAL,
                format!(
                    "the range {c} of <{}> is not a range of the chain's last property <{}>",
                    p.as_str(),
                    last.as_str()
                ),
            ));
        }
        Ok(out)
    }
}
