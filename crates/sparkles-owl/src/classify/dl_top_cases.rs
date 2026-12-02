//! Model cases for class expressions over the universal object property.

use super::{Error, Limits, dl, poll};
use crate::model::*;
use crate::vocab;
use std::borrow::Cow;
use std::collections::BTreeSet;

use AxiomKind as K;
use ClassExpression as C;

const MAX_GLOBALS: usize = 5;
const MAX_AXIOMS: usize = 128;
const MAX_ENTITY_VISITS: usize = 1024;
const MAX_EXPRESSION_DEPTH: usize = 24;
const MAX_ENTITY_KIND: usize = 8;
const WITNESS: &str = "urn:sparkles:top-cases:witness";
const KEY: &str = "urn:sparkles:top-cases:key";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Nonempty<'a> {
    filler: &'a C,
    negated: bool,
}

impl<'a> Nonempty<'a> {
    fn new(mut filler: &'a C, mut negated: bool) -> Self {
        while let C::ObjectComplementOf(inner) = filler {
            filler = inner;
            negated = !negated;
        }
        Self { filler, negated }
    }

    fn constant(self) -> Option<bool> {
        match self.filler {
            C::Class(c) if c.as_str() == vocab::OWL_THING => Some(!self.negated),
            C::Class(c) if c.as_str() == vocab::OWL_NOTHING => Some(self.negated),
            C::ObjectOneOf(members) if !self.negated => Some(!members.is_empty()),
            _ => None,
        }
    }
}

pub(super) struct Plan<'a> {
    goals: [Option<Nonempty<'a>>; MAX_GLOBALS],
    fixed: [Option<bool>; MAX_GLOBALS],
    len: usize,
    anchor: &'a NamedIndividual,
    scratch: usize,
}

fn top(role: &ObjectPropertyExpression) -> bool {
    role.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
}

pub(super) fn truth(value: bool) -> C {
    C::Class(if value {
        Class::thing()
    } else {
        Class::nothing()
    })
}

pub(super) fn constant(c: &C) -> Option<bool> {
    Nonempty::new(c, false).constant()
}

/// Checks that a class expression stays within the planner's nesting bound and uses no
/// cardinality restrictions, without allocating.
fn supported_expr(c: &C, depth: usize) -> bool {
    if depth == MAX_EXPRESSION_DEPTH {
        return false;
    }
    let depth = depth + 1;
    match c {
        C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => supported_expr(f, depth),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            cs.iter().all(|c| supported_expr(c, depth))
        }
        C::ObjectComplementOf(inner) => supported_expr(inner, depth),
        C::ObjectMinCardinality(_, _, _)
        | C::ObjectMaxCardinality(_, _, _)
        | C::ObjectExactCardinality(_, _, _) => false,
        _ => true,
    }
}

/// Evaluates constant truth values (`owl:Thing` / `owl:Nothing`) of a class expression
/// without allocating, folding universal-property has-value/has-self restrictions and
/// boolean identities. Returns `Err(())` if the expression exceeds the planner's nesting
/// bound or contains a cardinality restriction.
fn const_truth(c: &C, depth: usize) -> Result<Option<bool>, ()> {
    if depth == MAX_EXPRESSION_DEPTH {
        return Err(());
    }
    let depth = depth + 1;
    match c {
        C::Class(cl) if cl.as_str() == vocab::OWL_THING => Ok(Some(true)),
        C::Class(cl) if cl.as_str() == vocab::OWL_NOTHING => Ok(Some(false)),
        C::ObjectOneOf(members) if members.is_empty() => Ok(Some(false)),
        C::ObjectHasValue(r, _) | C::ObjectHasSelf(r) if top(r) => Ok(Some(true)),
        C::ObjectComplementOf(inner) => Ok(const_truth(inner, depth)?.map(|v| !v)),
        C::ObjectIntersectionOf(cs) => {
            let mut all_true = true;
            for item in cs {
                match const_truth(item, depth)? {
                    Some(false) => {
                        if cs.iter().all(|x| supported_expr(x, depth)) {
                            return Ok(Some(false));
                        }
                        return Err(());
                    }
                    Some(true) => {}
                    None => all_true = false,
                }
            }
            Ok(all_true.then_some(true))
        }
        C::ObjectUnionOf(cs) => {
            let mut all_false = true;
            for item in cs {
                match const_truth(item, depth)? {
                    Some(true) => {
                        if cs.iter().all(|x| supported_expr(x, depth)) {
                            return Ok(Some(true));
                        }
                        return Err(());
                    }
                    Some(false) => {}
                    None => all_false = false,
                }
            }
            Ok(all_false.then_some(false))
        }
        C::ObjectSomeValuesFrom(r, f) => match const_truth(f, depth)? {
            Some(false) => Ok(Some(false)),
            Some(true) if top(r) => Ok(Some(true)),
            _ if top(r) => Ok(Nonempty::new(f, false).constant()),
            _ => Ok(None),
        },
        C::ObjectAllValuesFrom(r, f) => match const_truth(f, depth)? {
            Some(true) => Ok(Some(true)),
            Some(false) if top(r) => Ok(Some(false)),
            _ if top(r) => Ok(Nonempty::new(f, true).constant().map(|v| !v)),
            _ => Ok(None),
        },
        C::ObjectMinCardinality(_, _, _)
        | C::ObjectMaxCardinality(_, _, _)
        | C::ObjectExactCardinality(_, _, _) => Err(()),
        _ => Ok(None),
    }
}

pub(super) fn negate(c: C) -> C {
    match c {
        C::ObjectComplementOf(inner) => *inner,
        _ => match constant(&c) {
            Some(v) if matches!(c, C::Class(_)) => truth(!v),
            _ => C::not(c),
        },
    }
}

pub(super) fn boolean(cs: impl IntoIterator<Item = C>, intersection: bool) -> C {
    let mut terms = BTreeSet::new();
    for c in cs {
        match constant(&c).filter(|_| matches!(c, C::Class(_))) {
            Some(v) if v != intersection => return truth(v),
            Some(_) => {}
            None => {
                terms.insert(c);
            }
        }
    }
    match terms.len() {
        0 => truth(intersection),
        1 => terms.pop_first().expect("one term"),
        _ if intersection => C::ObjectIntersectionOf(terms),
        _ => C::ObjectUnionOf(terms),
    }
}

fn no_top_uses(k: &K) -> bool {
    visit_axiom_entities(k, &mut |entity| {
        if matches!(entity, EntityRef::ObjectProperty(p) if p.as_str() == vocab::OWL_TOP_OBJECT_PROPERTY) {
            Err(())
        } else {
            Ok(())
        }
    })
    .is_ok()
}

fn bounded_insert<'a, T: Eq>(items: &mut [Option<&'a T>], value: &'a T) -> Result<(), ()> {
    if items.contains(&Some(value)) {
        return Ok(());
    }
    *items.iter_mut().find(|item| item.is_none()).ok_or(())? = Some(value);
    Ok(())
}

impl<'a> Plan<'a> {
    pub(super) fn prepare(axioms: &[&'a K], limits: &Limits) -> Result<Option<Self>, Error> {
        if axioms.len() > MAX_AXIOMS {
            return Ok(None);
        }
        let mut anchor = None::<&NamedIndividual>;
        let mut visits = 0;
        let mut properties = [None; MAX_ENTITY_KIND];
        let mut individuals = [None; MAX_ENTITY_KIND];
        for &k in axioms {
            poll(limits)?;
            // Bound traversal and prevent collisions with the generated properties.
            if visit_axiom_entities(k, &mut |entity| {
                visits += 1;
                match entity {
                    EntityRef::NamedIndividual(i) => {
                        if anchor.is_none_or(|old| i < old) {
                            anchor = Some(i);
                        }
                        bounded_insert(&mut individuals, i)?;
                    }
                    EntityRef::ObjectProperty(p) => {
                        if matches!(p.as_str(), WITNESS | KEY) {
                            return Err(());
                        }
                        bounded_insert(&mut properties, p)?;
                    }
                    _ => {}
                }
                if visits > MAX_ENTITY_VISITS {
                    Err(())
                } else {
                    Ok(())
                }
            })
            .is_err()
            {
                return Ok(None);
            }
        }
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let mut plan = Self {
            goals: [None; MAX_GLOBALS],
            fixed: [None; MAX_GLOBALS],
            len: 0,
            anchor,
            scratch: 0,
        };
        let mut needed = false;
        for &k in axioms {
            poll(limits)?;
            needed |= !super::index::top_inclusion(k) && !no_top_uses(k);
            let supported = match k {
                K::SubClassOf(a, b) => match (const_truth(a, 0), const_truth(b, 0)) {
                    (Ok(Some(false)), Ok(_)) | (Ok(_), Ok(Some(true))) => {
                        supported_expr(a, 0) && supported_expr(b, 0)
                    }
                    (Ok(_), Ok(_)) if a == b => supported_expr(a, 0) && supported_expr(b, 0),
                    (Ok(_), Ok(_)) => plan.scan(a, 0) && plan.scan(b, 0),
                    _ => false,
                },
                K::EquivalentClasses(cs) => cs.iter().all(|c| plan.scan(c, 0)),
                K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                    cs.iter().all(|c| plan.scan(c, 0))
                }
                K::ClassAssertion(c, _)
                | K::ObjectPropertyDomain(_, c)
                | K::ObjectPropertyRange(_, c) => match const_truth(c, 0) {
                    Ok(Some(true)) => supported_expr(c, 0),
                    Ok(_) => plan.scan(c, 0),
                    Err(()) => false,
                },
                K::HasKey(c, roles, data) => {
                    !roles.is_empty() && data.is_empty() && plan.scan(c, 0)
                }
                K::ObjectPropertyAssertion(..) | K::NegativeObjectPropertyAssertion(..) => true,
                _ => super::index::top_inclusion(k) || no_top_uses(k),
            };
            if !supported {
                return Ok(None);
            }
        }
        if !needed {
            return Ok(None);
        }
        // An asserted top modality has its truth value in every original
        // model. Its nonemptiness guard remains in the compiled case even
        // when substitution eliminates the assertion that fixed the value.
        for &k in axioms {
            poll(limits)?;
            let c = match k {
                K::ClassAssertion(c, _) => c,
                K::SubClassOf(a, c) if a == &truth(true) => c,
                _ => continue,
            };
            let (goal, value) = match c {
                C::ObjectSomeValuesFrom(r, f) if top(r) => (Nonempty::new(f, false), true),
                C::ObjectAllValuesFrom(r, f) if top(r) => (Nonempty::new(f, true), false),
                _ => (Nonempty::new(c, false), true),
            };
            if let Some(i) = plan.goals.iter().position(|&g| g == Some(goal))
                && plan.fixed[i].replace(value).is_some_and(|old| old != value)
            {
                return Ok(None);
            }
        }
        let source = axioms.iter().try_fold(0usize, |used, k| {
            used.checked_add(super::axiom_retained_heap_bytes(k))?
                .checked_add(std::mem::size_of::<K>())
        });
        // Reserve for the bounded branch builders before they clone any payload.
        // The owned expressions in the nonemptiness pass are rooted at input
        // subexpressions, so a payload can be carried by at most one clone per
        // ancestor in each of its two worklists. The remaining allowance covers
        // the input, output and temporary axiom lists, and the bounded role graph.
        let Some(scratch) = source
            .filter(|&n| n <= 128 * 1024)
            .and_then(|n| n.checked_add(visits.checked_mul(std::mem::size_of::<C>())?))
            .and_then(|n| n.checked_mul(2 * MAX_EXPRESSION_DEPTH + 16))
        else {
            return Ok(None);
        };
        plan.scratch = scratch;
        Ok(Some(plan))
    }

    fn scan(&mut self, c: &'a C, depth: usize) -> bool {
        if depth == MAX_EXPRESSION_DEPTH {
            return false;
        }
        match const_truth(c, depth) {
            Ok(Some(_)) => return supported_expr(c, depth),
            Err(()) => return false,
            Ok(None) => {}
        }
        let depth = depth + 1;
        match c {
            C::ObjectSomeValuesFrom(r, f) | C::ObjectAllValuesFrom(r, f) => {
                if !self.scan(f, depth) {
                    return false;
                }
                if top(r) {
                    let g = Nonempty::new(f, matches!(c, C::ObjectAllValuesFrom(..)));
                    if g.constant().is_none() && !self.goals.contains(&Some(g)) {
                        if self.len == MAX_GLOBALS {
                            return false;
                        }
                        self.goals[self.len] = Some(g);
                        self.len += 1;
                    }
                }
                true
            }
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                cs.iter().all(|c| self.scan(c, depth))
            }
            C::ObjectComplementOf(inner) => self.scan(inner, depth),
            C::ObjectMinCardinality(_, _, _)
            | C::ObjectMaxCardinality(_, _, _)
            | C::ObjectExactCardinality(_, _, _) => false,
            _ => true,
        }
    }

    pub(super) fn leaves(&self) -> usize {
        1 << self.depth()
    }

    pub(super) fn depth(&self) -> usize {
        self.fixed[..self.len]
            .iter()
            .filter(|v| v.is_none())
            .count()
    }

    pub(super) fn scratch(&self) -> usize {
        self.scratch
    }

    fn value(&self, g: Nonempty<'_>, assignment: usize) -> bool {
        g.constant().unwrap_or_else(|| {
            let bit = self
                .goals
                .iter()
                .position(|&known| known == Some(g))
                .expect("scanned top filler");
            self.fixed[bit].unwrap_or_else(|| {
                let free = self.fixed[..bit].iter().filter(|v| v.is_none()).count();
                assignment & (1 << free) != 0
            })
        })
    }

    fn ce(&self, c: &C, assignment: usize) -> C {
        if let Ok(Some(v)) = const_truth(c, 0) {
            return truth(v);
        }
        match c {
            C::ObjectSomeValuesFrom(r, f) | C::ObjectAllValuesFrom(r, f) => {
                let universal = matches!(c, C::ObjectAllValuesFrom(..));
                if top(r) {
                    truth(self.value(Nonempty::new(f, universal), assignment) != universal)
                } else {
                    let filler = self.ce(f, assignment);
                    if constant(&filler) == Some(universal) && matches!(filler, C::Class(_)) {
                        filler
                    } else if universal {
                        C::all(r.clone(), filler)
                    } else {
                        C::some(r.clone(), filler)
                    }
                }
            }
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => boolean(
                cs.iter().map(|c| self.ce(c, assignment)),
                matches!(c, C::ObjectIntersectionOf(_)),
            ),
            C::ObjectComplementOf(inner) => negate(self.ce(inner, assignment)),
            C::ObjectHasValue(r, _) | C::ObjectHasSelf(r) if top(r) => truth(true),
            _ => c.clone(),
        }
    }

    fn rewrite(&self, k: &'a K, mask: usize) -> Option<Cow<'a, K>> {
        let ce = |c: &C| self.ce(c, mask);
        let rw = match k {
            K::SubClassOf(a, b) => {
                if a == b
                    || const_truth(a, 0) == Ok(Some(false))
                    || const_truth(b, 0) == Ok(Some(true))
                {
                    return None;
                }
                let (a, b) = (ce(a), ce(b));
                if a == b || a == truth(false) || b == truth(true) {
                    return None;
                }
                K::SubClassOf(a, b)
            }
            K::EquivalentClasses(cs) => {
                let cs: BTreeSet<_> = cs.iter().map(ce).collect();
                if cs.len() < 2 {
                    return None;
                }
                K::EquivalentClasses(cs)
            }
            K::DisjointClasses(cs) => K::DisjointClasses(cs.iter().map(ce).collect()),
            K::DisjointUnion(c, cs) => K::DisjointUnion(c.clone(), cs.iter().map(ce).collect()),
            K::ClassAssertion(c, i) => {
                if const_truth(c, 0) == Ok(Some(true)) {
                    return None;
                }
                K::ClassAssertion(ce(c), i.clone())
            }
            K::ObjectPropertyDomain(r, c) | K::ObjectPropertyRange(r, c) if top(r) => {
                if const_truth(c, 0) == Ok(Some(true)) {
                    return None;
                }
                K::SubClassOf(truth(true), ce(c))
            }
            K::ObjectPropertyDomain(r, c) => {
                if const_truth(c, 0) == Ok(Some(true)) {
                    return None;
                }
                K::ObjectPropertyDomain(r.clone(), ce(c))
            }
            K::ObjectPropertyRange(r, c) => {
                if const_truth(c, 0) == Ok(Some(true)) {
                    return None;
                }
                K::ObjectPropertyRange(r.clone(), ce(c))
            }
            K::HasKey(c, roles, data) => {
                let mut roles: BTreeSet<_> = roles.iter().filter(|r| !top(r)).cloned().collect();
                if roles.is_empty() {
                    roles.insert(ObjectProperty::new(KEY).into());
                }
                K::HasKey(ce(c), roles, data.clone())
            }
            K::ObjectPropertyAssertion(r, _, _) if top(r) => return None,
            K::NegativeObjectPropertyAssertion(r, _, _) if top(r) => {
                K::SubClassOf(truth(true), truth(false))
            }
            _ => return Some(Cow::Borrowed(k)),
        };
        Some(Cow::Owned(rw))
    }

    pub(super) fn branch(
        &self,
        axioms: &[&'a K],
        names: &[NamedIndividual],
        classes: &[Class],
        mask: usize,
        limits: &Limits,
    ) -> Result<Vec<Cow<'a, K>>, Error> {
        let mut branch =
            Vec::with_capacity(axioms.len() + 2 * names.len() + classes.len() + self.len);
        let mut private_key = false;
        for &k in axioms {
            poll(limits)?;
            match k {
                K::HasKey(_, roles, _) if !roles.is_empty() && roles.iter().all(top) => {
                    private_key = true;
                }
                _ => {}
            }
            if let Some(k) = self.rewrite(k, mask) {
                branch.push(k);
            }
        }
        if private_key {
            let role = ObjectPropertyExpression::from(ObjectProperty::new(KEY));
            for n in names {
                branch.push(Cow::Owned(K::ObjectPropertyAssertion(
                    role.clone(),
                    Individual::Named(n.clone()),
                    Individual::Named(self.anchor.clone()),
                )));
            }
        }
        let fillers: Vec<_> = self
            .goals
            .iter()
            .flatten()
            .map(|g| {
                let f = self.ce(g.filler, mask);
                if g.negated { negate(f) } else { f }
            })
            .collect();
        let omit_witness: Vec<_> = inhabited(&branch, &fillers, limits)?;
        for (goal, (c, known)) in self
            .goals
            .iter()
            .flatten()
            .zip(fillers.into_iter().zip(omit_witness))
        {
            let live = self.value(*goal, mask);
            if (!live && known) || (live && c == truth(false)) {
                branch.clear();
                branch.push(Cow::Owned(K::SubClassOf(truth(true), truth(false))));
                break;
            }
            if !live {
                branch.push(Cow::Owned(K::SubClassOf(c, truth(false))));
            } else if !known {
                branch.push(Cow::Owned(K::ClassAssertion(
                    C::some(ObjectProperty::new(WITNESS), c),
                    Individual::Named(self.anchor.clone()),
                )));
            }
        }
        branch.extend(
            names
                .iter()
                .map(|i| Cow::Owned(K::Declaration(Entity::NamedIndividual(i.clone())))),
        );
        branch.extend(
            classes
                .iter()
                .map(|c| Cow::Owned(K::Declaration(Entity::Class(c.clone())))),
        );
        Ok(branch)
    }
}

/// A class assertion, a nonempty enumeration, or an existential of an inhabited class
/// can prove a branch witness redundant. Only the rewritten source axioms feed this
/// closure, so an omitted guard cannot support its own omission.
fn inhabited(axioms: &[Cow<'_, K>], candidates: &[C], limits: &Limits) -> Result<Vec<bool>, Error> {
    let mut known = BTreeSet::<C>::new();
    known.insert(truth(true));
    for k in axioms {
        poll(limits)?;
        match k.as_ref() {
            K::ClassAssertion(c, _) => {
                known.insert(c.clone());
            }
            K::ObjectPropertyAssertion(r, a, b) => {
                known.insert(C::ObjectHasValue(r.clone(), b.clone()));
                let inverse = match r {
                    ObjectPropertyExpression::Property(p) => {
                        ObjectPropertyExpression::InverseOf(p.clone())
                    }
                    ObjectPropertyExpression::InverseOf(p) => {
                        ObjectPropertyExpression::Property(p.clone())
                    }
                };
                known.insert(C::ObjectHasValue(inverse, a.clone()));
            }
            _ => {}
        }
    }
    fn holds(known: &BTreeSet<C>, c: &C) -> bool {
        known.contains(c)
            || matches!(c, C::ObjectOneOf(is) if !is.is_empty())
            || matches!(c, C::ObjectUnionOf(cs) if cs.iter().any(|c| holds(known, c)))
    }
    loop {
        let mut added = Vec::new();
        for k in axioms {
            poll(limits)?;
            match k.as_ref() {
                K::SubClassOf(a, b) if holds(&known, a) && !holds(&known, b) => {
                    added.push(b.clone())
                }
                K::EquivalentClasses(cs) if cs.iter().any(|c| holds(&known, c)) => {
                    added.extend(cs.iter().filter(|c| !holds(&known, c)).cloned());
                }
                _ => {}
            }
        }
        for c in &known {
            poll(limits)?;
            match c {
                C::ObjectIntersectionOf(cs) => {
                    added.extend(cs.iter().filter(|c| !holds(&known, c)).cloned());
                }
                C::ObjectSomeValuesFrom(_, f) if !holds(&known, f) => added.push((**f).clone()),
                _ => {}
            }
        }
        if added.is_empty() {
            return Ok(candidates.iter().map(|c| holds(&known, c)).collect());
        }
        known.extend(added);
    }
}

pub(super) fn needs_key_reduction(branch: &[Cow<'_, K>]) -> bool {
    branch.iter().any(|k| matches!(k.as_ref(), K::HasKey(..)))
        && branch.iter().all(|k| dl::shape(k).horn)
}
