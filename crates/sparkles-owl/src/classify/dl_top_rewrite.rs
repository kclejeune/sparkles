//! Model-preserving simplifications inside a universal-property case.

use super::dl_top_cases::{boolean, negate, truth};
use super::{Error, Limits, poll};
use crate::model::*;
use crate::vocab::{OWL_NOTHING, OWL_THING};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use AxiomKind as K;
use ClassExpression as C;
use ObjectPropertyExpression as R;

type Axioms<'a> = Vec<Cow<'a, K>>;

/// Told object subproperties, including inverse inclusions.
struct Roles(BTreeMap<R, BTreeSet<R>>);

impl Roles {
    fn new(axioms: &[Cow<'_, K>], limits: &Limits) -> Result<Self, Error> {
        let mut roles = BTreeMap::<R, BTreeSet<R>>::new();
        let mut add = |sub: &R, sup: &R| {
            roles.entry(sub.clone()).or_default().insert(sup.clone());
            roles.entry(inverse(sub)).or_default().insert(inverse(sup));
        };
        for k in axioms {
            poll(limits)?;
            match k.as_ref() {
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                    add(sub, sup);
                }
                K::EquivalentObjectProperties(ps) => {
                    for a in ps {
                        for b in ps {
                            poll(limits)?;
                            if a != b {
                                add(a, b);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for start in roles.keys().cloned().collect::<Vec<_>>() {
            let mut todo: Vec<_> = roles[&start].iter().cloned().collect();
            let mut seen = BTreeSet::new();
            while let Some(r) = todo.pop() {
                poll(limits)?;
                if seen.insert(r.clone()) {
                    todo.extend(roles.get(&r).into_iter().flatten().cloned());
                }
            }
            roles.insert(start, seen);
        }
        Ok(Self(roles))
    }

    fn includes(&self, sub: &R, sup: &R) -> bool {
        sub == sup || self.0.get(sub).is_some_and(|r| r.contains(sup))
    }
}

fn inverse(r: &R) -> R {
    match r {
        R::Property(p) => R::InverseOf(p.clone()),
        R::InverseOf(p) => R::Property(p.clone()),
    }
}

fn top(c: &C) -> bool {
    matches!(c, C::Class(c) if c.as_str() == OWL_THING)
}

fn bottom(c: &C) -> bool {
    matches!(c, C::Class(c) if c.as_str() == OWL_NOTHING)
}

fn union_contains(union: &C, c: &C) -> bool {
    union == c || matches!(union, C::ObjectUnionOf(cs) if cs.iter().any(|f| union_contains(f, c)))
}

fn conjuncts<'a>(c: &'a C, out: &mut Vec<&'a C>) {
    if let C::ObjectIntersectionOf(cs) = c {
        for c in cs {
            conjuncts(c, out);
        }
    } else {
        out.push(c);
    }
}

/// A deliberately small told-subsumption closure. It uses subclass and equivalence
/// axioms, decomposing a union in a premise or an intersection in a conclusion.
fn supers<'a>(
    axioms: &'a [Cow<'_, K>],
    seed: &C,
    limits: &Limits,
) -> Result<BTreeSet<&'a C>, Error> {
    let direct = |c: &C, pending: &mut Vec<&'a C>| {
        for k in axioms {
            poll(limits)?;
            match k.as_ref() {
                K::SubClassOf(a, b) if union_contains(a, c) => conjuncts(b, pending),
                K::SubClassOf(C::ObjectComplementOf(a), b) if top(c) && bottom(b) => {
                    conjuncts(a, pending);
                }
                K::EquivalentClasses(cs) if cs.iter().any(|f| union_contains(f, c)) => {
                    for b in cs {
                        conjuncts(b, pending);
                    }
                }
                _ => {}
            }
        }
        Ok::<_, Error>(())
    };
    let mut known = BTreeSet::new();
    let mut pending = Vec::new();
    direct(seed, &mut pending)?;
    while let Some(c) = pending.pop() {
        if known.insert(c) {
            direct(c, &mut pending)?;
        }
    }
    Ok(known)
}

fn role_occurrences<'a>(c: &'a C, cb: &mut impl FnMut(&'a C)) {
    match c {
        C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
            cb(c);
            role_occurrences(f, cb);
        }
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for f in cs {
                role_occurrences(f, cb);
            }
        }
        C::ObjectComplementOf(f) => role_occurrences(f, cb),
        _ => {}
    }
}

fn class_roots(k: &K) -> impl Iterator<Item = &C> {
    let (simple, set) = match k {
        K::SubClassOf(a, b) => ([Some(a), Some(b)], None),
        K::EquivalentClasses(cs) => ([None, None], Some(cs)),
        K::ClassAssertion(c, _)
        | K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::HasKey(c, ..) => ([Some(c), None], None),
        _ => ([None, None], None),
    };
    simple
        .into_iter()
        .flatten()
        .chain(set.into_iter().flatten())
}

fn has_edge(axioms: &[Cow<'_, K>], roles: &Roles, source: &Individual, role: &R) -> bool {
    axioms.iter().any(|k| match k.as_ref() {
        K::ObjectPropertyAssertion(r, a, b) => {
            a == source && roles.includes(r, role)
                || b == source && roles.includes(&inverse(r), role)
        }
        _ => false,
    })
}

/// If every member of a nominal cover already has an r-successor and any
/// instance of ∀r.C must be in the cover, r is serial. Elements with no r-successor
/// would satisfy the universal vacuously and contradict the cover's edge facts.
fn serial_classes(
    axioms: &[Cow<'_, K>],
    roles: &Roles,
    limits: &Limits,
) -> Result<BTreeSet<Class>, Error> {
    let mut universals = BTreeSet::new();
    for k in axioms {
        poll(limits)?;
        for c in class_roots(k.as_ref()) {
            role_occurrences(c, &mut |r| {
                if matches!(r, C::ObjectAllValuesFrom(..)) {
                    universals.insert(r);
                }
            });
        }
    }
    let mut serial = BTreeSet::new();
    for c in universals {
        let C::ObjectAllValuesFrom(role, _) = c else {
            unreachable!();
        };
        if supers(axioms, c, limits)?.iter().any(|b| {
            matches!(b, C::ObjectOneOf(ns) if ns.iter().all(|n| has_edge(axioms, roles, n, role)))
        }) {
            serial.insert(role);
            serial.extend(roles.0.get(role).into_iter().flatten());
        }
    }
    let mut forced = BTreeSet::new();
    for role in serial {
        let seed = C::some(role.clone(), truth(true));
        forced.extend(
            supers(axioms, &seed, limits)?
                .into_iter()
                .filter_map(|c| c.as_class().filter(|c| c.as_str() != OWL_THING).cloned()),
        );
    }
    Ok(forced)
}

fn map(c: &C, replace: &impl Fn(&C) -> Option<C>) -> C {
    if let Some(r) = replace(c) {
        return r;
    }
    match c {
        C::ObjectIntersectionOf(cs) => boolean(cs.iter().map(|c| map(c, replace)), true),
        C::ObjectUnionOf(cs) => boolean(cs.iter().map(|c| map(c, replace)), false),
        C::ObjectComplementOf(f) => negate(map(f, replace)),
        C::ObjectSomeValuesFrom(r, f) => {
            let f = map(f, replace);
            if bottom(&f) { f } else { C::some(r.clone(), f) }
        }
        C::ObjectAllValuesFrom(r, f) => {
            let f = map(f, replace);
            if top(&f) { f } else { C::all(r.clone(), f) }
        }
        _ => c.clone(),
    }
}

fn transform(k: &K, ce: &impl Fn(&C) -> C) -> Option<K> {
    Some(match k {
        K::SubClassOf(a, b) => {
            let (a, b) = (ce(a), ce(b));
            if a == b || top(&b) || bottom(&a) {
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
        K::ClassAssertion(c, i) => K::ClassAssertion(ce(c), i.clone()),
        K::ObjectPropertyDomain(r, c) => K::ObjectPropertyDomain(r.clone(), ce(c)),
        K::ObjectPropertyRange(r, c) => K::ObjectPropertyRange(r.clone(), ce(c)),
        K::HasKey(c, rs, ds) => K::HasKey(ce(c), rs.clone(), ds.clone()),
        _ => k.clone(),
    })
}

fn dominates(roles: &Roles, strong: &K, weak: &K) -> bool {
    let (K::HasKey(a, ar, ad), K::HasKey(b, br, bd)) = (strong, weak) else {
        return false;
    };
    ad.is_empty()
        && bd.is_empty()
        && (a == b || top(a))
        && ar.iter().all(|s| br.iter().any(|r| roles.includes(r, s)))
}

fn minimize_keys(axioms: &mut Axioms<'_>, roles: &Roles, limits: &Limits) -> Result<(), Error> {
    let mut keys = BTreeSet::new();
    for axiom in axioms.iter() {
        poll(limits)?;
        if let K::HasKey(c, ps, ds) = axiom.as_ref() {
            let mut keep = BTreeSet::new();
            for r in ps {
                poll(limits)?;
                if !ps
                    .iter()
                    .any(|s| s != r && roles.includes(s, r) && (!roles.includes(r, s) || s < r))
                {
                    keep.insert(r.clone());
                }
            }
            keys.insert(K::HasKey(c.clone(), keep, ds.clone()));
        }
    }
    axioms.retain(|k| !matches!(k.as_ref(), K::HasKey(..)));
    for k in &keys {
        poll(limits)?;
        if !keys.iter().any(|other| {
            other != k && dominates(roles, other, k) && (!dominates(roles, k, other) || other < k)
        }) {
            axioms.push(Cow::Owned(k.clone()));
        }
    }
    Ok(())
}

fn replace_global_classes<'a>(
    axioms: &[Cow<'a, K>],
    facts: &BTreeSet<Class>,
    limits: &Limits,
) -> Result<Axioms<'a>, Error> {
    let mut rewritten = Vec::with_capacity(axioms.len().saturating_add(facts.len()));
    for k in axioms {
        poll(limits)?;
        if facts.is_empty() || class_roots(k.as_ref()).next().is_none() {
            rewritten.push(k.clone());
        } else if let Some(k) = transform(k.as_ref(), &|c| {
            map(c, &|part| {
                part.as_class()
                    .filter(|cl| facts.contains(*cl))
                    .map(|_| truth(true))
            })
        }) {
            rewritten.push(Cow::Owned(k));
        }
    }
    // Preserve the proof of each substituted class equivalence in the actual case.
    rewritten.extend(
        facts
            .iter()
            .map(|c| Cow::Owned(K::SubClassOf(truth(true), C::Class(c.clone())))),
    );
    Ok(rewritten)
}

pub(super) fn simplify<'a>(axioms: &[Cow<'a, K>], limits: &Limits) -> Result<Axioms<'a>, Error> {
    let roles = Roles::new(axioms, limits)?;
    let thing = truth(true);
    let facts: BTreeSet<_> = supers(axioms, &thing, limits)?
        .into_iter()
        .filter_map(|c| {
            c.as_class()
                .filter(|c| c.as_str() != OWL_THING && c.as_str() != OWL_NOTHING)
                .cloned()
        })
        .collect();
    let mut rewritten = replace_global_classes(axioms, &facts, limits)?;
    let serial: BTreeSet<_> = serial_classes(&rewritten, &roles, limits)?
        .into_iter()
        .filter(|c| !facts.contains(c) && c.as_str() != OWL_NOTHING)
        .collect();
    if !serial.is_empty() {
        rewritten = replace_global_classes(&rewritten, &serial, limits)?;
    }
    minimize_keys(&mut rewritten, &roles, limits)?;
    Ok(rewritten)
}

/// The finite cover of a role's range comes from its own declared ranges or the
/// ranges of a told superproperty. It is a restriction on targets of the role,
/// never an assertion that the complement of a filler is globally finite.
struct RangeCases<'a> {
    ranges: BTreeMap<&'a R, &'a BTreeSet<Individual>>,
    tests: Vec<(&'a Class, &'a Individual)>,
}

fn negative_filler(c: &C) -> Option<(&R, &Class, bool)> {
    match c {
        C::ObjectSomeValuesFrom(r, f) => {
            if let C::ObjectComplementOf(c) = f.as_ref() {
                Some((r, c.as_class()?, false))
            } else {
                None
            }
        }
        C::ObjectAllValuesFrom(r, f) => Some((r, f.as_class()?, true)),
        _ => None,
    }
    .filter(|(_, c, _)| !matches!(c.as_str(), OWL_THING | OWL_NOTHING))
}

impl<'a> RangeCases<'a> {
    fn find(axioms: &'a [Cow<'_, K>], limits: &Limits) -> Result<Self, Error> {
        let mut result = Self {
            ranges: BTreeMap::new(),
            tests: Vec::new(),
        };
        let roles = Roles::new(axioms, limits)?;
        let thing = truth(true);
        let mut covers = Vec::new();
        let mut add_range = |role, filler| -> Result<(), Error> {
            for c in std::iter::once(filler).chain(supers(axioms, filler, limits)?) {
                if let C::ObjectOneOf(ns) = c
                    && (1..=2).contains(&ns.len())
                    && ns.iter().all(|n| matches!(n, Individual::Named(_)))
                {
                    covers.push((role, ns));
                }
            }
            Ok(())
        };
        for c in supers(axioms, &thing, limits)? {
            if let C::ObjectAllValuesFrom(role, filler) = c {
                add_range(role, filler)?;
            }
        }
        for k in axioms {
            poll(limits)?;
            if let K::ObjectPropertyRange(r, f) = k.as_ref() {
                add_range(r, f)?;
            }
        }
        for k in axioms {
            poll(limits)?;
            let K::SubClassOf(lhs, _) = k.as_ref() else {
                continue;
            };
            let Some((r, c, true)) = negative_filler(lhs) else {
                continue;
            };
            if let Some(&(_, ns)) = covers
                .iter()
                .filter(|(sup, _)| roles.includes(r, sup))
                .min_by_key(|(_, ns)| (ns.len(), *ns))
            {
                result.ranges.insert(r, ns);
                result.tests.extend(ns.iter().map(|n| (c, n)));
                break;
            }
        }
        Ok(result)
    }

    fn leaves(&self) -> usize {
        1 << self.tests.len()
    }

    fn branch<'b>(
        &self,
        axioms: &[Cow<'b, K>],
        mask: usize,
        limits: &Limits,
    ) -> Result<Axioms<'b>, Error> {
        let mut branch = Vec::with_capacity(axioms.len() + self.tests.len());
        let is_member = |c: &Class, n: &Individual| {
            self.tests
                .iter()
                .position(|&pair| pair == (c, n))
                .map(|i| mask & (1 << i) != 0)
        };
        let class = |term: &C| {
            map(term, &|part| {
                let (r, c, universal) = negative_filler(part)?;
                let ns = self.ranges.get(r)?;
                if ns.iter().any(|n| is_member(c, n).is_none()) {
                    return None;
                }
                let disjunction = boolean(
                    ns.iter()
                        .filter(|n| is_member(c, n) == Some(false))
                        .map(|n| C::ObjectHasValue(r.clone(), n.clone())),
                    false,
                );
                Some(if universal {
                    negate(disjunction)
                } else {
                    disjunction
                })
            })
        };
        for k in axioms {
            poll(limits)?;
            // Leave explicit range certificates in the branch, even when an
            // equivalent restriction can itself be shortened using that range.
            if matches!(k.as_ref(), K::ObjectPropertyRange(..))
                || matches!(k.as_ref(), K::SubClassOf(a, C::ObjectAllValuesFrom(..)) if top(a))
                || matches!(k.as_ref(), K::EquivalentClasses(..))
                || class_roots(k.as_ref()).next().is_none()
            {
                branch.push(k.clone());
            } else if let Some(k) = transform(k.as_ref(), &class) {
                branch.push(Cow::Owned(k));
            }
        }
        // Keep the entailed cover as an explicit certificate even if another
        // transformed axiom was part of its derivation.
        branch.extend(self.ranges.iter().map(|(&r, &ns)| {
            Cow::Owned(K::ObjectPropertyRange(
                r.clone(),
                C::ObjectOneOf(ns.clone()),
            ))
        }));
        for (i, &(c, n)) in self.tests.iter().enumerate() {
            let c = C::Class(c.clone());
            branch.push(Cow::Owned(K::ClassAssertion(
                if mask & (1 << i) == 0 { negate(c) } else { c },
                n.clone(),
            )));
        }
        Ok(branch)
    }
}

pub(super) fn members(axioms: &[Cow<'_, K>], limits: &Limits) -> Result<usize, Error> {
    Ok(RangeCases::find(axioms, limits)?.leaves())
}

pub(super) fn assign<'a>(
    axioms: &[Cow<'a, K>],
    mask: usize,
    limits: &Limits,
) -> Result<Axioms<'a>, Error> {
    RangeCases::find(axioms, limits)?.branch(axioms, mask, limits)
}
