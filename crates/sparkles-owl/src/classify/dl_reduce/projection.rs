//! Model projection for named class classification and realization (item 1706).
//! A removable role has a simultaneous empty interpretation. A removable enumeration
//! can shrink to its expressly typed members. One privately used member can denote a
//! chosen counterexample when the enumerated class is the source of a subsumption query.
use super::*;
use AxiomKind as K;
use ClassExpression as C;

fn enumeration(ax: &K) -> Option<(&Class, &BTreeSet<Individual>)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let mut iter = cs.iter();
    match (iter.next()?, iter.next()?) {
        (C::Class(c), C::ObjectOneOf(ms)) | (C::ObjectOneOf(ms), C::Class(c))
            if (2..=64).contains(&ms.len())
                && !matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING) =>
        {
            Some((c, ms))
        }
        _ => None,
    }
}

pub(in crate::classify) fn trigger(ax: &K) -> bool {
    enumeration(ax).is_some()
        || matches!(
            ax,
            K::ObjectPropertyDomain(_, C::ObjectUnionOf(_))
                | K::ObjectPropertyRange(_, C::ObjectUnionOf(_))
        )
}

fn inclusion(ax: &K) -> bool {
    matches!(
        ax,
        K::SubObjectPropertyOf(..)
            | K::InverseObjectProperties(..)
            | K::EquivalentObjectProperties(..)
    )
}

/// Every enumerand must have an independent retained membership assertion. Every
/// occurrence of the class outside those rows and its definition must allow shrinking.
/// A private member can be reassigned even when other members have explicit inequalities.
fn can_shrink<E, P: FnMut() -> Result<(), E>>(
    axioms: &[&K],
    definition: usize,
    class: &Class,
    members: &BTreeSet<Individual>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    let mut names = [None; 64];
    for (i, member) in members.iter().enumerate() {
        let Individual::Named(n) = member else {
            return Ok(false);
        };
        names[i] = Some(n);
    }
    let mask = u64::MAX >> (64 - members.len());
    let mut typed = 0;
    let mut private = mask;
    let bit = |n: &NamedIndividual| {
        names[..members.len()]
            .binary_search(&Some(n))
            .ok()
            .map_or(0, |i| 1u64 << i)
    };
    for (i, &ax) in axioms.iter().enumerate() {
        poller.tick()?;
        if i == definition || !super::super::logical(ax) || matches!(ax, K::Declaration(_)) {
            continue;
        }
        match ax {
            K::ClassAssertion(C::Class(c), Individual::Named(n)) if c == class => {
                let row = bit(n);
                if row == 0 {
                    return Ok(false);
                }
                typed |= row;
            }
            K::SubClassOf(C::Class(c), C::Class(_)) if c == class => {}
            _ => {
                let mut used = false;
                visit_axiom_entities(ax, &mut |e| {
                    poller.tick()?;
                    match e {
                        EntityRef::Class(c) => used |= c == class,
                        EntityRef::NamedIndividual(n) => private &= !bit(n),
                        _ => {}
                    }
                    Ok::<_, E>(())
                })?;
                if used || private == 0 {
                    return Ok(false);
                }
            }
        }
    }
    Ok(typed == mask && private != 0)
}

/// Over a small union the class signature remains visible through declarations. All
/// nested role occurrences are protected in the role analysis even for a removed union.
fn union_declared(c: &C, classes: &[&Class]) -> bool {
    let C::ObjectUnionOf(xs) = c else {
        return false;
    };
    xs.len() <= 64
        && xs.iter().all(|x| {
            let leaf = match x {
                C::ObjectSomeValuesFrom(_, f) => f.as_ref(),
                other => other,
            };
            matches!(leaf, C::Class(c) if classes.binary_search(&c).is_ok())
        })
}

pub(super) fn plan<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    axioms: &[&K],
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Plan, E> {
    let (mut nr, mut nc, mut ni, mut triggers) = (0usize, 0usize, 0usize, 0usize);
    for &ax in axioms {
        poller.tick()?;
        // A checker can report gaps during saturation, after the original report
        // would have been restored. Keep those axioms on the ordinary route.
        if matches!(ax, K::HasKey(..)) || crate::classify::dtcheck::comp::axiom_may_trigger(ax) {
            return Ok(Plan::NotNeeded);
        }
        nr += matches!(ax, K::Declaration(Entity::ObjectProperty(_))) as usize;
        nc += matches!(ax, K::Declaration(Entity::Class(_))) as usize;
        ni += inclusion(ax) as usize;
        triggers += trigger(ax) as usize;
    }
    // Limit the optional search. The original classifier handles every declined case.
    if triggers == 0 || triggers > 64 || nr > 1024 {
        return Ok(Plan::NotNeeded);
    }
    let bytes = (nr + nc + ni)
        .saturating_mul(size_of::<&K>())
        .saturating_add(nr)
        .saturating_add(axioms.len());
    if !budget.try_add(bytes) {
        return Ok(Plan::Declined);
    }
    let mut roles = Vec::with_capacity(nr);
    let mut classes = Vec::with_capacity(nc);
    let mut rbox = Vec::with_capacity(ni);
    for &ax in axioms {
        poller.tick()?;
        match ax {
            K::Declaration(Entity::ObjectProperty(r)) => roles.push(r),
            K::Declaration(Entity::Class(c)) => classes.push(c),
            _ if inclusion(ax) => rbox.push(ax),
            _ => {}
        }
    }
    super::super::dl_rules::sort_polled(&mut roles, &mut |_| poller.tick())?;
    super::super::dl_rules::sort_polled(&mut classes, &mut |_| poller.tick())?;
    roles.dedup();
    let index = |p: &ObjectProperty| roles.binary_search(&p).ok();
    let mut live = vec![false; roles.len()];
    if let Ok(i) = roles.binary_search_by_key(&vocab::OWL_TOP_OBJECT_PROPERTY, |r| r.as_str()) {
        live[i] = true;
    }
    for &ax in axioms {
        poller.tick()?;
        if !super::super::logical(ax) {
            continue;
        }
        // Removing an edge from these axioms can only relax its restriction. For a
        // domain or range skip its leading property, but protect roles in the filler.
        let mut skip_first = matches!(ax, K::ObjectPropertyDomain(..) | K::ObjectPropertyRange(..));
        let relaxed = inclusion(ax)
            || matches!(
                ax,
                K::Declaration(_)
                    | K::TransitiveObjectProperty(_)
                    | K::FunctionalObjectProperty(_)
                    | K::InverseFunctionalObjectProperty(_)
                    | K::SymmetricObjectProperty(_)
                    | K::IrreflexiveObjectProperty(_)
                    | K::AsymmetricObjectProperty(_)
                    | K::DisjointObjectProperties(_)
            )
            || matches!(ax, K::SubClassOf(C::Class(_), C::ObjectAllValuesFrom(_, f)) if matches!(f.as_ref(),C::Class(_)));
        let mut reserved = false;
        visit_axiom_entities(ax, &mut |e| {
            poller.tick()?;
            reserved |= e.iri_str().is_some_and(|iri| iri.starts_with(PREFIX));
            if let EntityRef::ObjectProperty(r) = e
                && !relaxed
            {
                if skip_first {
                    skip_first = false
                } else if let Some(i) = index(r) {
                    live[i] = true
                }
            }
            Ok::<_, E>(())
        })?;
        if reserved {
            return Ok(Plan::NotNeeded);
        }
    }
    loop {
        let mut changed = false;
        for &ax in &rbox {
            poller.tick()?;
            let active = |p: &ObjectPropertyExpression| index(p.named()).is_none_or(|i| live[i]);
            let mut mark = |p: &ObjectPropertyExpression, live: &mut [bool]| {
                if let Some(i) = index(p.named()) {
                    changed |= !live[i];
                    live[i] = true;
                }
            };
            match ax {
                K::SubObjectPropertyOf(sub, sup) => {
                    let needed = match sub {
                        SubObjectPropertyExpression::Expression(p) => active(p),
                        SubObjectPropertyExpression::Chain(ps) => {
                            let mut all = true;
                            for p in ps {
                                poller.tick()?;
                                all &= active(p);
                            }
                            all
                        }
                    };
                    if needed {
                        mark(sup, &mut live)
                    }
                }
                K::InverseObjectProperties(a, b) => {
                    if active(a) || active(b) {
                        mark(a, &mut live);
                        mark(b, &mut live);
                    }
                }
                K::EquivalentObjectProperties(ps) => {
                    let mut any = false;
                    for p in ps {
                        poller.tick()?;
                        any |= active(p);
                    }
                    if any {
                        for p in ps {
                            poller.tick()?;
                            mark(p, &mut live);
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        if !changed {
            break;
        }
    }
    let mut replaced = vec![false; axioms.len()];
    let mut any = false;
    for (i, &ax) in axioms.iter().enumerate() {
        poller.tick()?;
        let remove = match ax {
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                index(p.named()).is_some_and(|i| !live[i]) && union_declared(c, &classes)
            }
            _ => {
                if let Some((c, ms)) = enumeration(ax) {
                    can_shrink(axioms, i, c, ms, poller)?
                } else {
                    false
                }
            }
        };
        if !remove && !dl::is_horn_polled(ax, &mut || poller.tick())? {
            return Ok(Plan::NotNeeded);
        }
        replaced[i] = remove;
        any |= remove;
    }
    if !any {
        return Ok(Plan::NotNeeded);
    }
    Ok(Plan::Ready(Reduction {
        axioms: Vec::new(),
        origin: Vec::new(),
        replaced,
        hub: None,
        data: false,
        key_bounds: BTreeMap::new(),
        axiom_heap_bytes: 0,
        projection: true,
    }))
}
