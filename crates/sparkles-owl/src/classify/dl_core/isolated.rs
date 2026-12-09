//! A finite interpretation can contain many isolated points. Check 64 at a
//! time without allocating a quadratic role matrix. The named points are
//! mandatory. Each optional point represents an arbitrary member of one
//! named source class. All proper roles are empty on the entire interpretation.
use super::*;

#[derive(Clone, Copy)]
struct Block {
    first: usize,
    domain: u64,
    names: usize,
}
impl Block {
    fn point(self, p: usize) -> u64 {
        p.checked_sub(self.first)
            .and_then(|i| 1u64.checked_shl(i.try_into().ok()?))
            .unwrap_or(0)
            & self.domain
    }
    fn name(self, i: &Individual, s: &Signature) -> Result<u64> {
        Ok(self.point(s.name(i)?))
    }
}

/// Evaluates class expressions in a concrete role-empty interpretation. Different
/// names denote different points only in this model. A role test is constant on
/// the whole domain, including when a filler names an individual in another tile.
fn extension(c: &C, v: &[u64], s: &Signature, g: Block, b: &mut Budget) -> Result<u64> {
    b.read()?;
    Ok(match c {
        C::Class(n) => match s.class(n)? {
            0 => g.domain,
            1 => 0,
            i => v[i],
        },
        C::ObjectOneOf(ns) => {
            let mut a = 0;
            for n in ns {
                b.read()?;
                a |= g.name(n, s)?;
            }
            a
        }
        C::ObjectComplementOf(e) => g.domain ^ extension(e, v, s, g, b)?,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            let and = matches!(c, C::ObjectIntersectionOf(_));
            let mut a = if and { g.domain } else { 0 };
            for e in cs {
                let part = extension(e, v, s, g, b)?;
                a = if and { a & part } else { a | part };
            }
            a
        }
        C::ObjectSomeValuesFrom(..) | C::ObjectHasValue(..) => 0,
        C::ObjectAllValuesFrom(..) | C::ObjectMaxCardinality(..) => g.domain,
        C::ObjectMinCardinality(n, ..) | C::ObjectExactCardinality(n, ..) => {
            if *n == 0 {
                g.domain
            } else {
                0
            }
        }
        _ => return Err(Stop::Limit),
    })
}
fn check(rows: &[&K], v: &[u64], s: &Signature, g: Block, b: &mut Budget) -> Result<u64> {
    b.evidence.model_checks += 1;
    let mut bad = 0;
    for &k in rows {
        b.read()?;
        let ev = |e: &C, b: &mut Budget| extension(e, v, s, g, b);
        match k {
            K::Declaration(_) => (),
            K::SubClassOf(a, z) => bad |= ev(a, b)? & !ev(z, b)?,
            K::EquivalentClasses(es) => {
                let mut first = None;
                for e in es {
                    let vals = ev(e, b)?;
                    bad |= *first.get_or_insert(vals) ^ vals;
                }
            }
            K::DisjointClasses(es) => {
                let mut seen = 0;
                for e in es {
                    let vals = ev(e, b)?;
                    bad |= seen & vals;
                    seen |= vals;
                }
            }
            K::ClassAssertion(c, i) => bad |= g.name(i, s)? & !ev(c, b)?,
            K::DifferentIndividuals(ns) => {
                let mut seen = 0;
                for n in ns {
                    b.read()?;
                    let p = g.name(n, s)?;
                    bad |= seen & p;
                    seen |= p;
                }
            }
            K::SameIndividual(ns) => {
                let mut first = None;
                for n in ns {
                    b.read()?;
                    let p = g.name(n, s)?;
                    bad |= *first.get_or_insert(p) ^ p;
                }
            }
            K::ObjectPropertyAssertion(_, a, _) => bad |= g.name(a, s)?,
            K::NegativeObjectPropertyAssertion(..)
            | K::SubObjectPropertyOf(..)
            | K::FunctionalObjectProperty(_)
            | K::InverseFunctionalObjectProperty(_)
            | K::EquivalentObjectProperties(_)
            | K::InverseObjectProperties(..)
            | K::ObjectPropertyRange(..)
            | K::ObjectPropertyDomain(..)
            | K::TransitiveObjectProperty(_)
            | K::SymmetricObjectProperty(_)
            | K::IrreflexiveObjectProperty(_) => (),
            _ if !logical(k) => (),
            _ => return Err(Stop::Limit),
        }
    }
    Ok(g.domain & !bad)
}

/// Witness to the existence of a checked finite model for these exact rows.
#[derive(Clone, Copy)]
pub(super) struct Ground<'s, 'a> {
    pub(super) rows: &'s [&'a K],
    pub(super) signature: &'s Signature<'a>,
    _checked: (),
}
pub(super) struct Rows<'s, 'a> {
    pub(super) ground: Ground<'s, 'a>,
    /// Each set bit is a positive named membership justified by forward steps.
    pub(super) columns: Vec<u64>,
    pub(super) valid: Vec<u64>,
    pub(super) negative: Vec<u64>,
}
pub(super) fn try_model<'s, 'a>(
    rows: &'s [&'a K],
    s: &'s Signature<'a>,
    b: &mut Budget,
) -> Result<Option<Rows<'s, 'a>>> {
    let rules = lower::Rules::compile(rows, s, b)?;
    let names = s.names.len();
    let cols = s.classes.len() + 2;
    let points = names.checked_add(cols).ok_or(Stop::Limit)?;
    let words = points.div_ceil(64);
    let mut out = Rows {
        ground: Ground {
            rows,
            signature: s,
            _checked: (),
        },
        columns: b.zeros(words.checked_mul(cols).ok_or(Stop::Limit)?, 0)?,
        valid: b.zeros(words, 0)?,
        negative: b.zeros(words.checked_mul(cols).ok_or(Stop::Limit)?, 0)?,
    };
    let mut v = b.zeros(rules.cols, 0)?;
    let mut trial = b.zeros(rules.cols, 0)?;
    let mut witnessed = 0;
    let mut exact = 0;
    for word in 0..words {
        let first = 64 * word;
        let g = Block {
            first,
            domain: u64::MAX >> (64 - (points - first).min(64)),
            names,
        };
        for (c, val) in v.iter_mut().enumerate() {
            b.read()?;
            *val = if c < cols { g.point(g.names + c) } else { 0 };
        }
        v[0] = g.domain;
        rules.label(&mut v, |n| g.point(n), g.domain, b)?;
        let good = check(rows, &v, s, g, b)?;
        let named = u64::MAX
            .checked_shr((64 - names.saturating_sub(first).min(64)) as u32)
            .unwrap_or(0);
        // The denotation of every original name must be present and satisfy
        // every axiom, even when the outstanding obligation has no names.
        if named & (!good | v[1]) != 0 {
            return Ok(None);
        }
        let valid = good & !v[1];
        witnessed += valid.count_ones() as usize;
        let settled = valid | v[1];
        exact += settled.count_ones() as usize;
        out.valid[word] = settled;
        let remaining = g.domain & !settled & !named;
        if remaining != 0 {
            for round in 0..3 {
                for (dst, src) in trial.iter_mut().zip(&v) {
                    b.read()?;
                    *dst = *src;
                }
                if !rules.choose(&mut trial, remaining, round, b)? {
                    break;
                }
                let accepted = check(rows, &trial, s, g, b)? & remaining;
                if accepted != 0 {
                    for (c, &val) in trial[..cols].iter().enumerate() {
                        b.read()?;
                        out.negative[c * words + word] |= accepted & !val;
                    }
                }
            }
        }
        for (c, &val) in v[..cols].iter().enumerate() {
            b.read()?;
            out.columns[c * words + word] = val;
        }
    }
    if witnessed == 0 {
        return Ok(None);
    }
    b.evidence.models += 1;
    b.evidence.isolated_rows = exact;
    Ok(Some(out))
}
