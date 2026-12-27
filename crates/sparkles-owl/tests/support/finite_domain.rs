//! Shared OWL builders and bit-matrix operations for finite interpretations.

use sparkles_owl::model::*;

pub(super) const EX: &str = "http://ex.org/";
pub(super) const MAX_DOMAIN: usize = 5;

pub(super) fn cls(name: &str) -> Class {
    Class::new(format!("{EX}{name}"))
}

pub(super) fn ce(name: &str) -> ClassExpression {
    cls(name).into()
}

pub(super) fn prop(name: &str) -> ObjectProperty {
    ObjectProperty::new(format!("{EX}{name}"))
}

pub(super) fn ope(name: &str) -> ObjectPropertyExpression {
    prop(name).into()
}

pub(super) fn inv(name: &str) -> ObjectPropertyExpression {
    ObjectPropertyExpression::InverseOf(prop(name))
}

pub(super) fn ind(name: &str) -> Individual {
    Individual::named(format!("{EX}{name}"))
}

pub(super) fn ax(kind: AxiomKind) -> Axiom {
    Axiom::new(kind)
}

pub(super) type Rel = [u8; MAX_DOMAIN];

#[inline]
pub(super) fn top_mask(n: usize) -> u8 {
    ((1u16 << n) - 1) as u8
}

#[inline]
pub(super) fn transpose(r: Rel, n: usize) -> Rel {
    let mut out = [0u8; MAX_DOMAIN];
    for (x, &row) in r.iter().enumerate().take(n) {
        let mut bits = row;
        while bits != 0 {
            let y = bits.trailing_zeros() as usize;
            out[y] |= 1u8 << x;
            bits &= bits - 1;
        }
    }
    out
}

#[inline]
pub(super) fn compose(r1: Rel, r2: Rel, n: usize) -> Rel {
    let mut out = [0u8; MAX_DOMAIN];
    for x in 0..n {
        let mut row = 0u8;
        let mut bits = r1[x];
        while bits != 0 {
            let y = bits.trailing_zeros() as usize;
            row |= r2[y];
            bits &= bits - 1;
        }
        out[x] = row;
    }
    out
}

#[inline]
pub(super) fn rel_subset(a: Rel, b: Rel, n: usize) -> bool {
    (0..n).all(|x| (a[x] & !b[x]) == 0)
}

#[inline]
pub(super) fn rel_functional(r: Rel, n: usize) -> bool {
    (0..n).all(|x| r[x].count_ones() <= 1)
}

#[inline]
pub(super) fn rel_transitive(r: Rel, n: usize) -> bool {
    rel_subset(compose(r, r, n), r, n)
}
