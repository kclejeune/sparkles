//! Exact rows for unions whose two alternatives have names in the Horn lower bound.
//!
//! Suppose X ≡ G ⊓ (B ⊔ F), B ⊑ X and P ≡ X ⊓ F. The first lower
//! bound keeps G ⊓ (B ⊔ F) ⊑ X and X ⊑ G. Every model of that bound
//! becomes a model of the original by shrinking X to B ∪ P. In particular,
//! the extension of X ⊓ F does not change, since it was already P.
//! The occurrence check below ensures that these changes can be made
//! simultaneously, with every other name and both alternatives fixed.
//!
//! Thus every counterexample with a non-projected source survives, even
//! when its target shrinks. The exact row of X is the intersection of the
//! rows of B and P. A second Horn run needs only their least common parents.

use super::*;

struct Cover<'a> {
    first: &'a Class,
    restriction: &'a C,
    second: Option<&'a Class>,
}

fn pair(cs: &BTreeSet<C>) -> Option<(&Class, &C)> {
    if cs.len() == 2
        && let C::Class(c) = cs.first()?
    {
        Some((c, cs.last()?))
    } else {
        None
    }
}

fn definition(ax: &K) -> Option<(&Class, Cover<'_>)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    let (x, C::ObjectIntersectionOf(and)) = pair(cs)? else {
        return None;
    };
    let (_, C::ObjectUnionOf(or)) = pair(and)? else {
        return None;
    };
    let (first, restriction) = pair(or)?;
    if matches!(
        x.as_str(),
        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
    ) || !matches!(restriction, C::ObjectSomeValuesFrom(_, f) if matches!(&**f, C::Class(_)))
    {
        return None;
    }
    Some((
        x,
        Cover {
            first,
            restriction,
            second: None,
        },
    ))
}

pub(super) fn candidate(ax: &K) -> bool {
    definition(ax).is_some()
}

pub(super) fn prove<'m>(
    triggers: &[&K],
    base: &[&K],
    tax: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'m>,
) -> Result<Option<MeteredAxioms<'m>>, Error> {
    let mut held = Held::new(s.meter);
    let mut covers = FxHashMap::default();
    let tick = || s.spend_with_poll_interval(1, 32);
    for &ax in triggers {
        if !tick()? {
            return Ok(None);
        }
        let Some((x, cover)) = definition(ax) else {
            return Ok(None);
        };
        let entry = held.map_entry(&mut covers, x, s)?;
        if Option::replace(entry, cover).is_some() {
            return Ok(None);
        }
    }
    // No nested occurrences of any projected name in a definition. In
    // the core, allow only B ⊑ ... ⊓ X and the definition of P.
    for (j, &ax) in triggers.iter().chain(base).enumerate() {
        if !tick()? {
            return Ok(None);
        }
        if matches!(ax, K::Declaration(_)) {
            continue;
        }
        let mut found = None;
        let mut invalid = false;
        visit_axiom_entities(ax, &mut |e| {
            if !tick()? {
                invalid = true;
            }
            if let EntityRef::Class(c) = e
                && covers.contains_key(c)
                && found.replace(c).is_some()
            {
                invalid = true;
            }
            Ok::<_, Error>(())
        })?;
        if invalid {
            return Ok(None);
        }
        let Some(x) = found else { continue };
        let Some(Some(cover)) = covers.get_mut(x) else {
            return Ok(None);
        };
        match ax {
            K::SubClassOf(C::Class(b), rhs) if b == cover.first => {
                if let C::ObjectIntersectionOf(cs) = rhs {
                    let mut direct = false;
                    for c in cs {
                        if !tick()? {
                            return Ok(None);
                        }
                        direct |= matches!(c, C::Class(a) if a == x);
                    }
                    if !direct {
                        return Ok(None);
                    }
                } else if !matches!(rhs, C::Class(a) if a == x) {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                let Some((p, C::ObjectIntersectionOf(and))) = pair(cs) else {
                    return Ok(None);
                };
                if j < triggers.len() && p == x {
                    continue;
                }
                let Some((a, f)) = pair(and) else {
                    return Ok(None);
                };
                if a != x || f != cover.restriction {
                    return Ok(None);
                }
                cover.second = Some(p);
            }
            _ => return Ok(None),
        }
    }
    let mut extra = MeteredAxioms::new(s.meter);
    let mut covered_by_child = Vec::<usize>::new();
    held.reserve_vec(&mut covered_by_child, tax.nodes().len(), s)?;
    for _ in tax.nodes() {
        if !tick()? {
            return Ok(None);
        }
        covered_by_child.push(usize::MAX);
    }
    // Follow input order so the work and admission sequence are independent
    // of the map's bucket order. A common node covers each of its parents.
    for (i, &ax) in triggers.iter().enumerate() {
        if !tick()? {
            return Ok(None);
        }
        let Some((x, _)) = definition(ax) else {
            return Ok(None);
        };
        let Some(cover) = &covers[x] else {
            return Ok(None);
        };
        let (Some(source), Some(a), Some(b)) = (
            tax.node_of(x),
            tax.node_of(cover.first),
            cover.second.and_then(|p| tax.node_of(p)),
        ) else {
            return Ok(None);
        };
        let (source, a, b) = (source as u32, a as u32, b as u32);
        if source == rows.bottom {
            continue;
        }
        if a != rows.bottom && !rows.has(a, source) {
            return Ok(None);
        }
        let add = |extra: &mut MeteredAxioms<'_>, y: &Class| -> Result<(), Error> {
            let mut staging = Held::new(s.meter);
            staging.grow(x.as_str().len().saturating_add(y.as_str().len()), s)?;
            extra.push(K::SubClassOf(C::Class(x.clone()), C::Class(y.clone())), s)
        };
        let (a, b) = if a == rows.bottom { (b, a) } else { (a, b) };
        let candidates = || std::iter::once(a).chain(rows.above[a as usize].iter().copied());
        for n in candidates() {
            if !tick()? {
                return Ok(None);
            }
            if b != rows.bottom && !rows.has(b, n) {
                continue;
            }
            for &p in &tax.node(n as usize).parents {
                if !tick()? {
                    return Ok(None);
                }
                covered_by_child[p] = i;
            }
        }
        for n in candidates() {
            if !tick()? {
                return Ok(None);
            }
            if covered_by_child[n as usize] == i
                || rows.has(source, n)
                || (b != rows.bottom && !rows.has(b, n))
            {
                continue;
            }
            let Some(y) = tax.node(n as usize).classes.first() else {
                return Ok(None);
            };
            add(&mut extra, y)?;
        }
    }
    Ok(Some(extra))
}
