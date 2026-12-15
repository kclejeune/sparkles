//! A Horn projection preserving consistency, named subsumptions and types.
//! Start with a countermodel of the Horn projection. The following changes
//! recover a model of the ontology and preserve the chosen counterexample.
//!
//! * Empty the domain and range roles, their inverses and their subproperties.
//!   Every chain into an emptied role must have an empty link. Other occurrences
//!   must survive deleting those edges. This leaves all named types unchanged.
//! * Replace X ≡ {a,b,...} by asserted membership of every member. Outside
//!   those assertions allow X only as the subject of X ⊑ Y and the target
//!   of L ⊑ X for private L. Shrink X to its members and empty each L.
//!   For a counterexample with source X or L first move a private member
//!   of X to the counterexample element, retaining that element in the
//!   source. Keys are excluded because this can make an anonymous element
//!   named. A type counterexample needs no movement, only shrinking.
//! * Replace each X ≡ A ⊔ B ⊔ ... by its arm-to-parent inclusions. Require
//!   two arms that can be enlarged at elements of X in no arm. For any
//!   missing target Y, choose an arm other than Y at each such element.
//!   Continue until all covers hold. Adding to an arm keeps its parent
//!   inclusion and cannot conflict with a sibling or its children. A disjointness with
//!   another class is safe if the parent is already disjoint with it.
//!   Each step adds a membership and there are finitely many per element.
//!
//! Enumeration names and their private subclasses cannot occur in the
//! covers. Each arm has only one parent. All other uses of an arm being
//! enlarged must be positive, so these changes preserve the counterexample.

use super::*;
use SubObjectPropertyExpression::{Chain, Expression};

fn cover(ax: &K) -> Option<(&Class, &BTreeSet<C>)> {
    if let K::EquivalentClasses(cs) = ax
        && cs.len() == 2
        && let (Some(C::Class(x)), Some(C::ObjectUnionOf(arms))) = (cs.first(), cs.last())
    {
        return Some((x, arms));
    }
    None
}

fn ordinary(x: &Class) -> bool {
    !matches!(
        x.as_str(),
        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
    )
}

#[derive(Default)]
struct Member<'a> {
    owner: Option<&'a Class>,
    used: bool,
}

#[derive(Default)]
struct Arm<'a> {
    parent: Option<&'a Class>,
    blocked: bool,
}

pub(super) fn exact<'a>(
    base: &[&'a K],
    triggers: &[&'a K],
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let mut held = Held::new(s.meter);
    let mut empty = FxHashSet::default();
    let mut enums = FxHashSet::default();
    let mut members = FxHashMap::<_, Member>::default();
    let mut arms = FxHashMap::<_, Arm>::default();
    let mut parents = FxHashMap::<_, usize>::default();
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for &ax in triggers {
        scan.step()?;
        if let K::ObjectPropertyDomain(p, _) | K::ObjectPropertyRange(p, _) = ax {
            held.insert_set(&mut empty, p.named(), s)?;
        } else if let Some((C::Class(x), C::ObjectOneOf(ns))) = enumerated(ax) {
            if !ordinary(x) || !held.insert_set(&mut enums, x, s)? {
                return Ok(false);
            }
            for n in ns {
                scan.step()?;
                let Individual::Named(n) = n else {
                    return Ok(false);
                };
                if held
                    .map_entry(&mut members, n, s)?
                    .owner
                    .replace(x)
                    .is_some()
                {
                    return Ok(false);
                }
            }
        } else if let Some((x, cs)) = cover(ax) {
            if !ordinary(x) || parents.contains_key(x) {
                return Ok(false);
            }
            held.map_entry(&mut parents, x, s)?;
            for c in cs {
                scan.step()?;
                let C::Class(a) = c else { return Ok(false) };
                if !ordinary(a) || held.map_entry(&mut arms, a, s)?.parent.replace(x).is_some() {
                    return Ok(false);
                }
            }
        } else {
            return Ok(false);
        }
    }
    let mut leaves = FxHashSet::default();
    let mut edges = Vec::new();
    let mut chains = Vec::new();
    let mut disjoint = FxHashSet::default();
    for &ax in base {
        scan.step()?;
        match ax {
            K::HasKey(..) => return Ok(false),
            K::SubClassOf(C::Class(a), C::Class(x)) if enums.contains(x) => {
                if !ordinary(a) || enums.contains(a) || !held.insert_set(&mut leaves, a, s)? {
                    return Ok(false);
                }
            }
            K::DisjointClasses(cs) if !arms.is_empty() && cs.len() == 2 => {
                if let (Some(C::Class(a)), Some(C::Class(b))) =
                    (cs.as_slice().first(), cs.as_slice().last())
                {
                    held.insert_set(&mut disjoint, (a, b), s)?;
                    held.insert_set(&mut disjoint, (b, a), s)?;
                }
            }
            K::SubObjectPropertyOf(Expression(p), q) => {
                held.push_vec(&mut edges, (q.named(), p.named()), s)?
            }
            K::InverseObjectProperties(p, q) => {
                held.push_vec(&mut edges, (p.named(), q.named()), s)?;
                held.push_vec(&mut edges, (q.named(), p.named()), s)?;
            }
            K::SubObjectPropertyOf(Chain(ps), q) => {
                held.push_vec(&mut chains, (ps, q.named()), s)?
            }
            _ => {}
        }
    }
    let shrinking = |c: &Class| enums.contains(c) || leaves.contains(c);
    for &c in arms.keys().chain(parents.keys()) {
        scan.step()?;
        if shrinking(c) {
            return Ok(false);
        }
    }
    loop {
        let before = empty.len();
        for &(p, q) in &edges {
            if !s.spend(1)? {
                return Ok(false);
            }
            if empty.contains(p) {
                held.insert_set(&mut empty, q, s)?;
            }
        }
        if empty.len() == before {
            break;
        }
    }
    for (ps, q) in chains {
        scan.step()?;
        if empty.contains(q) {
            let mut found = false;
            for p in ps {
                scan.step()?;
                found |= empty.contains(p.named());
            }
            if !found {
                return Ok(false);
            }
        }
    }
    for &p in &empty {
        scan.step()?;
        if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY {
            return Ok(false);
        }
    }
    for &(a, b) in &disjoint {
        scan.step()?;
        if a == b {
            return Ok(false);
        }
        let other = arms.get(b).and_then(|arm| arm.parent);
        // A child of a sibling would already put the element in an
        // arm via the arm-to-parent inclusions in the projection.
        let grandparent = other.and_then(|p| arms.get(p)?.parent);
        if let Some(arm) = arms.get_mut(a)
            && let Some(x) = arm.parent
            && other != Some(x)
            && grandparent != Some(x)
            && !disjoint.contains(&(x, b))
        {
            arm.blocked = true;
        }
    }
    for &ax in base {
        scan.step()?;
        match ax {
            K::Declaration(_) | K::SubObjectPropertyOf(..) | K::InverseObjectProperties(..) => {
                continue;
            }
            K::ClassAssertion(C::Class(x), Individual::Named(a)) if enums.contains(x) => {
                if members.get(a).and_then(|m| m.owner) != Some(x) {
                    return Ok(false);
                }
                continue;
            }
            K::SubClassOf(C::Class(a), C::Class(x)) => {
                if leaves.contains(x) || (leaves.contains(a) && !enums.contains(x)) {
                    return Ok(false);
                }
                if let Some(arm) = arms.get_mut(a)
                    && arm.parent != Some(x)
                {
                    arm.blocked = true;
                }
                continue;
            }
            K::DisjointClasses(cs)
                if cs.len() == 2
                    && matches!(
                        (cs.as_slice().first(), cs.as_slice().last()),
                        (Some(C::Class(_)), Some(C::Class(_)))
                    ) =>
            {
                continue;
            }
            K::ObjectPropertyDomain(_, C::Class(y)) | K::ObjectPropertyRange(_, C::Class(y))
                if !shrinking(y) =>
            {
                continue;
            }
            K::SubClassOf(C::Class(x), C::ObjectAllValuesFrom(_, f))
                if !arms.contains_key(x)
                    && !shrinking(x)
                    && matches!(f.as_ref(),C::Class(y) if !shrinking(y)) =>
            {
                continue;
            }
            _ => {}
        }
        let mut bad = false;
        visit_axiom_entities(ax, &mut |e| {
            scan.step()?;
            match e {
                EntityRef::Class(c) => {
                    bad |= shrinking(c);
                    if let Some(arm) = arms.get_mut(c) {
                        arm.blocked = true;
                    }
                }
                EntityRef::ObjectProperty(p) => bad |= empty.contains(p),
                EntityRef::NamedIndividual(n) => {
                    if let Some(m) = members.get_mut(n) {
                        m.used = true;
                    }
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if bad {
            return Ok(false);
        }
    }
    for arm in arms.values() {
        scan.step()?;
        if !arm.blocked
            && let Some(parent) = arm.parent
        {
            *parents.get_mut(parent).unwrap() += 1;
        }
    }
    for &n in parents.values() {
        scan.step()?;
        if n < 2 {
            return Ok(false);
        }
    }
    for member in members.values() {
        scan.step()?;
        if !member.used
            && let Some(x) = member.owner
        {
            enums.remove(x);
        }
    }
    Ok(enums.is_empty())
}

pub(super) fn project(triggers: &[&K], names: &mut Vec<K>, s: &Scratch<'_>) -> Result<(), Error> {
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for &ax in triggers {
        scan.step()?;
        if let Some((x, C::ObjectOneOf(ns))) = enumerated(ax) {
            for n in ns {
                scan.step()?;
                let Individual::Named(name) = n else {
                    unreachable!()
                };
                s.grow(dl_reduce::ce_retained_bytes(x) + name.as_str().len())?;
                s.push(names, K::ClassAssertion(x.clone(), n.clone()))?;
            }
        } else if let Some((x, cs)) = cover(ax) {
            for c in cs {
                scan.step()?;
                s.grow(dl_reduce::ce_retained_bytes(c) + x.as_str().len())?;
                s.push(names, K::SubClassOf(c.clone(), C::Class(x.clone())))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{classify, ontology};
    use super::*;

    const BASE: &str = "
        SubObjectPropertyOf(:s :r)
        InverseObjectProperties(:t :s)
        SubObjectPropertyOf(ObjectPropertyChain(:t :other) :t)
        SubClassOf(:Source ObjectAllValuesFrom(:r :Source))
        SubClassOf(:Leaf :E)
        SubClassOf(:E :Kind)
        ClassAssertion(:Kind :b)
        SubClassOf(:D :P)
        ClassAssertion(:P :v)
        DisjointClasses(:B :C)
        DisjointClasses(:A :B)
        DisjointClasses(:A :C)
        DisjointClasses(:B1 :B2)
        DisjointClasses(:B1 :C)
        SubClassOf(:A :Other)";
    const TRIGGERS: &str = "
        EquivalentClasses(:P ObjectUnionOf(:A :B :C))
        EquivalentClasses(:B ObjectUnionOf(:B1 :B2))
        EquivalentClasses(:E ObjectOneOf(:a :b))
        ObjectPropertyDomain(:r ObjectUnionOf(:D :E))
        ObjectPropertyRange(:s ObjectUnionOf(:D :E))";

    fn check(extra: &str, expected: bool) {
        let base = ontology(&format!("{BASE} {extra}"));
        let triggers = ontology(TRIGGERS);
        let mut rows: Vec<_> = base.iter().map(|a| &a.kind).collect();
        let choices: Vec<_> = triggers.iter().map(|a| &a.kind).collect();
        let limits = Limits {
            bounds: false,
            ..Limits::default()
        };
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        assert_eq!(exact(&rows, &choices, &s).unwrap(), expected, "{extra}");
        assert_eq!(meter.live(), 0);
        if expected {
            let mut additions = Vec::new();
            project(&choices, &mut additions, &s).unwrap();
            let mut full = rows.clone();
            full.extend(choices);
            let (reference, original) = classify(&full, &limits);
            rows.extend(&additions);
            let (result, projected) = classify(&rows, &limits);
            assert!(
                reference.complete && result.complete && reference.consistent && result.consistent
            );
            assert_eq!(result.taxonomy.nodes(), reference.taxonomy.nodes());
            assert_eq!(projected.realization(), original.realization());
        }
    }

    #[test]
    fn empty_roles_private_members_and_nested_covers_preserve_answers() {
        check("", true);
        check("ClassAssertion(:E :a) SubClassOf(:B :P)", true);
    }

    #[test]
    fn forced_edges_used_members_and_constrained_arms_prevent_projection() {
        for ax in [
            "ObjectPropertyAssertion(:t :u :v)",
            "SubObjectPropertyOf(ObjectPropertyChain(:u :v) :s)",
            "SubClassOf(:Kind ObjectSomeValuesFrom(:t :D))",
            "DifferentIndividuals(:a :b)",
            "ClassAssertion(:Leaf :z)",
            "SubClassOf(:Leaf :D)",
            "SubClassOf(:B2 :Other)",
            "DisjointClasses(:B2 :D)",
            "SubClassOf(:C ObjectSomeValuesFrom(:other :D))",
            "HasKey(:D (:other) ())",
        ] {
            check(ax, false);
        }
    }
}
