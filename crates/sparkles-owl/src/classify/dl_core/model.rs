//! Direct semantics over a decoded interpretation. No SAT variable for a
//! restriction, auxiliary count or Tseitin definition is visible to this checker.
use super::*;

pub(super) struct Model {
    pub slots: usize,
    pub classes: Vec<u64>,
    pub roles: Vec<u64>, // one successor mask per role and source
    pub names: Vec<usize>,
}
impl Model {
    fn domain(&self) -> u64 {
        u64::MAX >> (64 - self.slots)
    }
    fn class(&self, c: usize) -> u64 {
        match c {
            0 => self.domain(),
            1 => 0,
            _ => self.classes[c - 2],
        }
    }
    fn name(&self, i: &Individual, s: &Signature) -> Result<usize> {
        Ok(self.names[s.name(i)?])
    }
    fn name_bit(&self, n: &Individual, s: &Signature) -> Result<u64> {
        Ok(self.location_mask(s.name(n)?))
    }
    fn location_mask(&self, n: usize) -> u64 {
        self.names
            .get(n)
            .copied()
            .filter(|&p| p < self.slots)
            .map_or(0, |p| 1 << p)
    }
    fn edge(&self, p: &P, x: usize, s: &Signature, b: &mut Budget) -> Result<u64> {
        b.read()?;
        let base = s.role(p)? * self.slots;
        if matches!(p, P::Property(_)) {
            return Ok(self.roles[base + x]);
        }
        let mut out = 0;
        for y in 0..self.slots {
            b.read()?;
            out |= ((self.roles[base + y] >> x) & 1) << y;
        }
        Ok(out)
    }
    fn expr(&self, c: &C, s: &Signature, b: &mut Budget, depth: usize) -> Result<u64> {
        b.read()?;
        if depth > 64 {
            return Err(Stop::Limit);
        }
        let d = self.domain();
        let child = |c: &C, b: &mut Budget| self.expr(c, s, b, depth + 1);
        let (p, fill, lo, hi) = match c {
            C::Class(c) => return Ok(self.class(s.class(c)?)),
            C::ObjectOneOf(ns) => {
                let mut bits = 0;
                for n in ns {
                    b.read()?;
                    bits |= self.name_bit(n, s)?;
                }
                return Ok(bits);
            }
            C::ObjectComplementOf(c) => return Ok(d ^ child(c, b)?),
            C::ObjectIntersectionOf(xs) | C::ObjectUnionOf(xs) => {
                let and = matches!(c, C::ObjectIntersectionOf(_));
                let mut bits = if and { d } else { 0 };
                for x in xs {
                    let v = child(x, b)?;
                    bits = if and { bits & v } else { bits | v };
                }
                return Ok(bits);
            }
            C::ObjectSomeValuesFrom(p, f) => (p, child(f, b)?, 1, u32::MAX),
            C::ObjectAllValuesFrom(p, f) => (p, d ^ child(f, b)?, 0, 0),
            C::ObjectHasValue(p, n) => (p, self.name_bit(n, s)?, 1, u32::MAX),
            C::ObjectMinCardinality(n, p, f)
            | C::ObjectMaxCardinality(n, p, f)
            | C::ObjectExactCardinality(n, p, f) => {
                let fill = match f {
                    Some(f) => child(f, b)?,
                    None => d,
                };
                let lo = if matches!(c, C::ObjectMaxCardinality(..)) {
                    0
                } else {
                    *n
                };
                let hi = if matches!(c, C::ObjectMinCardinality(..)) {
                    u32::MAX
                } else {
                    *n
                };
                (p, fill, lo, hi)
            }
            _ => return Err(Stop::Limit),
        };
        let mut out = 0;
        for x in 0..self.slots {
            let count = (self.edge(p, x, s, b)? & fill).count_ones();
            if (lo..=hi).contains(&count) {
                out |= 1 << x;
            }
        }
        Ok(out)
    }
    fn chain(&self, p: &P, q: &P, r: &P, s: &Signature, b: &mut Budget) -> Result<bool> {
        for x in 0..self.slots {
            let mut mids = self.edge(p, x, s, b)?;
            let allowed = self.edge(r, x, s, b)?;
            while mids != 0 {
                let y = mids.trailing_zeros() as usize;
                mids &= mids - 1;
                if self.edge(q, y, s, b)? & !allowed != 0 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    pub(super) fn axiom(&self, ax: &K, s: &Signature, b: &mut Budget) -> Result<bool> {
        let eval = |c: &C, b: &mut Budget| self.expr(c, s, b, 0);

        if index::top_inclusion(ax) {
            return Ok(true);
        }
        match ax {
            K::Declaration(_) => Ok(true),
            K::SubClassOf(a, z) => Ok(eval(a, b)? & !eval(z, b)? == 0),
            K::EquivalentClasses(xs) => {
                let mut first = None;
                for x in xs {
                    let v = eval(x, b)?;
                    if *first.get_or_insert(v) != v {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            K::DisjointClasses(xs) => {
                let mut seen = 0;
                for x in xs {
                    let bits = eval(x, b)?;
                    if seen & bits != 0 {
                        return Ok(false);
                    }
                    seen |= bits;
                }
                Ok(true)
            }
            K::SameIndividual(xs) => {
                if let Some(first) = xs.first() {
                    for x in xs {
                        b.read()?;
                        if self.name(first, s)? != self.name(x, s)? {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            K::DifferentIndividuals(xs) => {
                let mut used = 0u64;
                for x in xs {
                    b.read()?;
                    let bit = self.name_bit(x, s)?;
                    if used & bit != 0 {
                        return Ok(false);
                    }
                    used |= bit;
                }
                Ok(true)
            }
            K::ClassAssertion(c, i) => {
                let bit = self.name_bit(i, s)?;
                Ok(bit == 0 || eval(c, b)? & bit != 0)
            }
            K::ObjectPropertyAssertion(p, a, z) | K::NegativeObjectPropertyAssertion(p, a, z) => {
                let src = self.name(a, s)?;
                let dest = self.name_bit(z, s)?;
                let present = src < self.slots && dest != 0 && self.edge(p, src, s, b)? & dest != 0;
                Ok(present == matches!(ax, K::ObjectPropertyAssertion(..)))
            }
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                let mask = eval(c, b)?;
                for x in 0..self.slots {
                    let es = self.edge(p, x, s, b)?;
                    if matches!(ax, K::ObjectPropertyRange(..)) {
                        if es & !mask != 0 {
                            return Ok(false);
                        }
                    } else if es != 0 && mask & (1 << x) == 0 {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), q) if ps.len() == 2 => {
                self.chain(&ps[0], &ps[1], q, s, b)
            }
            K::TransitiveObjectProperty(p) => self.chain(p, p, p, s, b),
            K::IrreflexiveObjectProperty(p) => {
                for x in 0..self.slots {
                    if self.edge(p, x, s, b)? & (1 << x) != 0 {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            K::SymmetricObjectProperty(p) => {
                for x in 0..self.slots {
                    let es = self.edge(p, x, s, b)?;
                    for y in 0..self.slots {
                        if (es >> y) & 1 != (self.edge(p, y, s, b)? >> x) & 1 {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), q) => {
                for x in 0..self.slots {
                    if self.edge(p, x, s, b)? & !self.edge(q, x, s, b)? != 0 {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            K::EquivalentObjectProperties(ps) => {
                for x in 0..self.slots {
                    let mut first = None;
                    for p in ps {
                        let es = self.edge(p, x, s, b)?;
                        if *first.get_or_insert(es) != es {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            K::InverseObjectProperties(p, q) => {
                for x in 0..self.slots {
                    let es = self.edge(p, x, s, b)?;
                    for y in 0..self.slots {
                        if (es >> y) & 1 != (self.edge(q, y, s, b)? >> x) & 1 {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            K::FunctionalObjectProperty(p) | K::InverseFunctionalObjectProperty(p) => {
                let mut seen = 0;
                for x in 0..self.slots {
                    let es = self.edge(p, x, s, b)?;
                    if matches!(ax, K::FunctionalObjectProperty(_)) {
                        if es.count_ones() > 1 {
                            return Ok(false);
                        }
                    } else if seen & es != 0 {
                        return Ok(false);
                    }
                    seen |= es;
                }
                Ok(true)
            }
            _ if !logical(ax) => Ok(true),
            _ => Err(Stop::Limit),
        }
    }
    pub(super) fn check(
        &self,
        rows: &[&K],
        s: &Signature,
        q: Query,
        b: &mut Budget,
    ) -> Result<bool> {
        self.check_component(rows, s, q, false, b)
    }
    /// Replace any chosen isolated named points of the verified ground model
    /// with the denotations in this component. Each remaining point keeps its
    /// original classes, nominals and empty incident roles, so its TBox and
    /// class assertions remain true. A name outside the component retains its
    /// own distinct ground point. There are no cross-component edges. Checking
    /// the TBox and ABox again on the new points therefore covers the union.
    pub(super) fn check_extension(
        &self,
        ground: isolated::Ground,
        q: Query,
        b: &mut Budget,
    ) -> Result<bool> {
        self.check_component(ground.rows, ground.signature, q, true, b)
    }
    fn check_component(
        &self,
        rows: &[&K],
        s: &Signature,
        q: Query,
        fresh: bool,
        b: &mut Budget,
    ) -> Result<bool> {
        b.evidence.model_checks += 1;
        if !(1..=64).contains(&self.slots)
            || self.classes.len() != s.classes.len()
            || Some(self.roles.len()) != s.roles.len().checked_mul(self.slots)
            || self.names.len() != s.names.len()
        {
            return Ok(false);
        }
        for &mask in self.classes.iter().chain(&self.roles) {
            b.read()?;
            if mask & !self.domain() != 0 {
                return Ok(false);
            }
        }
        for (i, &x) in self.names.iter().enumerate() {
            b.read()?;
            if x >= self.slots && (!fresh || Some(x) != self.slots.checked_add(i)) {
                return Ok(false);
            }
        }
        for ax in rows {
            b.read()?;
            if !self.axiom(ax, s, b)? {
                return Ok(false);
            }
        }
        Ok(match q {
            Query::Consistent => true,
            Query::Counter(src, t) => {
                let points = match src {
                    Source::Class(c) => self.class(c),
                    Source::Name(n) => self.location_mask(n),
                };
                points & !self.class(t) != 0
            }
        })
    }
    pub(super) fn excludes(&self, src: Source, t: usize) -> bool {
        let points = match src {
            Source::Class(c) => self.class(c),
            Source::Name(n) => self.location_mask(n),
        };
        points & !self.class(t) != 0
    }
}
