//! Original-source eligibility. Check shape and depth before the recursive
//! entity visitor. A certificate never hides an unsupported constructor.
use super::*;

fn expr(
    c: &C,
    depth: usize,
    b: &mut Budget,
    role: &mut impl FnMut(&P) -> Result<()>,
) -> Result<()> {
    b.read()?;
    if depth >= 32 {
        return Err(Stop::Limit);
    }
    match c {
        C::Class(_) | C::ObjectHasValue(..) | C::ObjectOneOf(_) => (),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                expr(c, depth + 1, b, role)?
            }
        }
        C::ObjectComplementOf(f) | C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
            expr(f, depth + 1, b, role)?
        }
        C::ObjectMinCardinality(_, p, f)
        | C::ObjectMaxCardinality(_, p, f)
        | C::ObjectExactCardinality(_, p, f) => {
            role(p)?;
            if let Some(f) = f {
                expr(f, depth + 1, b, role)?
            }
        }
        _ => return Err(Stop::Limit),
    }
    Ok(())
}
fn visit(k: &K, b: &mut Budget, role: &mut impl FnMut(&P) -> Result<()>) -> Result<()> {
    match k {
        K::SubClassOf(a, z) => {
            expr(a, 0, b, role)?;
            expr(z, 0, b, role)?;
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                expr(c, 0, b, role)?
            }
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                expr(c, 0, b, role)?
            }
        }
        K::ClassAssertion(c, _) | K::ObjectPropertyRange(_, c) | K::ObjectPropertyDomain(_, c) => {
            expr(c, 0, b, role)?
        }
        K::IrreflexiveObjectProperty(p)
        | K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p) => role(p)?,
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), _) if ps.len() != 2 => {
            return Err(Stop::Limit);
        }
        K::SubObjectPropertyOf(..)
        | K::TransitiveObjectProperty(_)
        | K::SymmetricObjectProperty(_)
        | K::InverseObjectProperties(..)
        | K::EquivalentObjectProperties(_)
        | K::Declaration(_)
        | K::SameIndividual(_)
        | K::DifferentIndividuals(_)
        | K::ObjectPropertyAssertion(..)
        | K::NegativeObjectPropertyAssertion(..) => (),
        _ if !logical(k) => (),
        _ => return Err(Stop::Limit),
    }
    Ok(())
}
pub(super) fn axiom(k: &K, b: &mut Budget) -> Result<()> {
    visit(k, b, &mut |_| Ok(()))
}

pub(super) fn simple_roles(rows: &[&K], s: &Signature, b: &mut Budget) -> Result<()> {
    let n = s.roles.len();
    let mut composite = b.zeros(n, false)?;
    // Non-strict edges express subproperty and inverse equivalence. A strict
    // edge is required for a nonrecursive chain member in the OWL regular order.
    let mut edges = vec![];
    for &k in rows {
        b.read()?;
        if index::top_inclusion(k) {
            continue;
        }
        let mut edge = |p: &P, q: &P, strict| b.push(&mut edges, (s.role(p)?, s.role(q)?, strict));
        match k {
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), q) => {
                edge(p, q, false)?
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), q) => {
                composite[s.role(q)?] = true;
                for p in ps {
                    if p != q {
                        edge(p, q, true)?
                    }
                }
            }
            K::TransitiveObjectProperty(p) => composite[s.role(p)?] = true,
            K::InverseObjectProperties(p, q) => {
                edge(p, q, false)?;
                edge(q, p, false)?;
            }
            K::EquivalentObjectProperties(ps) => {
                if let Some(p) = ps.first() {
                    for q in ps {
                        edge(p, q, false)?;
                        edge(q, p, false)?
                    }
                }
            }
            _ => (),
        }
    }
    if !composite.iter().any(|c| *c) {
        return Ok(());
    }
    let mut ranks = b.zeros(n, 0usize)?;
    loop {
        let mut changed = false;
        for &(p, q, strict) in &edges {
            b.read()?;
            let rank = ranks[p] + usize::from(strict);
            if rank >= n {
                return Err(Stop::Limit);
            }
            if rank > ranks[q] {
                ranks[q] = rank;
                changed = true;
            }
            if !strict && composite[p] && !composite[q] {
                changed = true;
                composite[q] = true;
            }
        }
        if !changed {
            break;
        }
    }
    for ax in rows {
        b.read()?;
        if index::top_inclusion(ax) {
            continue;
        }
        visit(ax, b, &mut |p| {
            if composite[s.role(p)?] {
                Err(Stop::Limit)
            } else {
                Ok(())
            }
        })?;
    }
    Ok(())
}
