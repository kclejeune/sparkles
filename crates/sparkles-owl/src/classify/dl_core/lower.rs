//! Sound forward memberships for arbitrary elements, including the subject of
//! a counterexample. Every temporary column represents its original expression.
//! Named points get additional premises only from assertions and enumerations.
use super::*;

struct Rule {
    first: usize,
    second: usize,
    head: usize,
}
#[derive(Clone, Copy)]
enum Restriction<'a> {
    All(&'a std::collections::BTreeSet<Individual>),
    Value(&'a Individual),
    AtMostOne,
}
struct Feature<'a> {
    prop: &'a P,
    kind: Restriction<'a>,
    id: usize,
}
pub(super) struct Rules<'a> {
    pub(super) cols: usize,
    role_base: usize,
    rules: Vec<Rule>,
    nominals: Vec<(usize, Vec<usize>)>,
    seeds: Vec<(usize, usize)>,
    alternatives: Vec<(usize, Vec<usize>)>,
    features: Vec<Feature<'a>>,
}
impl<'a> Rules<'a> {
    fn exists(&self, p: &P, inverse: bool, s: &Signature) -> Result<usize> {
        Ok(self.role_base + 2 * s.role(p)? + usize::from(inverse ^ matches!(p, P::InverseOf(_))))
    }
    fn fresh(&mut self) -> Result<usize> {
        let id = self.cols;
        self.cols = id.checked_add(1).ok_or(Stop::Limit)?;
        Ok(id)
    }
    fn imply(&mut self, first: usize, second: usize, head: usize, b: &mut Budget) -> Result<()> {
        if first != head && second != head {
            b.push(
                &mut self.rules,
                Rule {
                    first,
                    second,
                    head,
                },
            )?;
        }
        Ok(())
    }
    fn concept(&mut self, e: &'a C, s: &Signature, b: &mut Budget) -> Result<usize> {
        b.read()?;
        if let C::Class(c) = e {
            return s.class(c);
        }
        let id = self.fresh()?;
        let requires_edge = match e {
            C::ObjectSomeValuesFrom(p, _) | C::ObjectHasValue(p, _) => Some(p),
            C::ObjectMinCardinality(n, p, _) | C::ObjectExactCardinality(n, p, _) if *n > 0 => {
                Some(p)
            }
            _ => None,
        };
        if let Some(p) = requires_edge {
            let exists = self.exists(p, false, s)?;
            self.imply(id, 0, exists, b)?;
            if matches!(e,C::ObjectSomeValuesFrom(_,f) if matches!(&**f,C::Class(c) if c.as_str()==vocab::OWL_THING))
            {
                self.imply(exists, 0, id, b)?;
            }
        }
        let feature = match e {
            C::ObjectIntersectionOf(es) | C::ObjectUnionOf(es) => {
                let meet = matches!(e, C::ObjectIntersectionOf(_));
                let mut conjunction = 0;
                let mut alternatives = Vec::new();
                for term in es {
                    let part = self.concept(term, s, b)?;
                    if meet {
                        self.imply(id, 0, part, b)?;
                        if conjunction == 0 {
                            conjunction = part
                        } else {
                            let next = self.fresh()?;
                            self.imply(conjunction, part, next, b)?;
                            conjunction = next;
                        }
                    } else {
                        b.push(&mut alternatives, part)?;
                        self.imply(part, 0, id, b)?
                    }
                }
                if meet {
                    self.imply(conjunction, 0, id, b)?
                } else if !alternatives.is_empty() {
                    b.push(&mut self.alternatives, (id, alternatives))?;
                }
                return Ok(id);
            }
            C::ObjectOneOf(ns) => {
                let mut members = Vec::new();
                for n in ns {
                    let name = s.name(n)?;
                    b.push(&mut self.seeds, (name, id))?;
                    b.push(&mut members, name)?;
                }
                if !members.is_empty() {
                    b.push(&mut self.nominals, (id, members))?;
                }
                return Ok(id);
            }
            C::ObjectAllValuesFrom(p, f) => match &**f {
                C::ObjectOneOf(ns) => (p, Restriction::All(ns)),
                _ => return Ok(id),
            },
            C::ObjectHasValue(p, n) => (p, Restriction::Value(n)),
            C::ObjectMaxCardinality(1, p, f) | C::ObjectExactCardinality(1, p, f)
                if f.as_deref()
                    .is_none_or(|f| matches!(f,C::Class(c) if c.as_str()==vocab::OWL_THING)) =>
            {
                // Exact-one implies max-one. The converse is invalid.
                let bound = if matches!(e, C::ObjectExactCardinality(..)) {
                    let at_most = self.fresh()?;
                    self.imply(id, 0, at_most, b)?;
                    at_most
                } else {
                    id
                };
                b.push(
                    &mut self.features,
                    Feature {
                        prop: p,
                        kind: Restriction::AtMostOne,
                        id: bound,
                    },
                )?;
                return Ok(id);
            }
            _ => return Ok(id),
        };
        b.push(
            &mut self.features,
            Feature {
                prop: feature.0,
                kind: feature.1,
                id,
            },
        )?;
        Ok(id)
    }

    fn links(&mut self, b: &mut Budget) -> Result<()> {
        let fs = std::mem::take(&mut self.features);
        for a in &fs {
            for z in &fs {
                b.read()?;
                if a.id == z.id || a.prop != z.prop {
                    continue;
                }
                match (a.kind, z.kind) {
                    (Restriction::All(xs), Restriction::All(ys)) => {
                        let mut subset = true;
                        for n in xs {
                            b.read()?;
                            if !ys.contains(n) {
                                subset = false;
                                break;
                            }
                        }
                        if subset {
                            self.imply(a.id, 0, z.id, b)?;
                        }
                    }
                    (Restriction::Value(x), Restriction::Value(y)) if x == y => {
                        self.imply(a.id, 0, z.id, b)?
                    }
                    (Restriction::AtMostOne, Restriction::AtMostOne) => {
                        self.imply(a.id, 0, z.id, b)?
                    }
                    (Restriction::Value(x), Restriction::All(ys)) if ys.contains(x) => {
                        for f in &fs {
                            b.read()?;
                            if a.prop == f.prop && matches!(f.kind, Restriction::AtMostOne) {
                                self.imply(a.id, f.id, z.id, b)?;
                            }
                        }
                    }
                    _ => (),
                }
            }
        }
        Ok(())
    }
    /// If every denotation in an enumeration has a proved type, the
    /// enumeration is a subclass of that type, even when names coincide.
    fn common_types(&mut self, s: &Signature, b: &mut Budget) -> Result<()> {
        let groups = std::mem::take(&mut self.nominals);
        if groups.is_empty() {
            return Ok(());
        }
        let cols = s.classes.len() + 2;
        let mut possible = b.zeros(cols.checked_mul(groups.len()).ok_or(Stop::Limit)?, true)?;
        let mut v = b.zeros(self.cols, 0u64)?;
        for first in (0..s.names.len()).step_by(64) {
            let len = (s.names.len() - first).min(64);
            let mask = u64::MAX >> (64 - len);
            for val in &mut v {
                b.read()?;
                *val = 0
            }
            v[0] = mask;
            let point = |n: usize| {
                if (first..first + len).contains(&n) {
                    1 << (n - first)
                } else {
                    0
                }
            };
            self.label(&mut v, point, mask, b)?;
            for (i, (_, members)) in groups.iter().enumerate() {
                let mut xs = 0;
                for &n in members {
                    b.read()?;
                    xs |= point(n);
                }
                if xs == 0 {
                    continue;
                }
                for (ok, &known) in possible[i * cols..(i + 1) * cols].iter_mut().zip(&v) {
                    b.read()?;
                    *ok &= xs & !known == 0;
                }
            }
        }
        for (i, (id, _)) in groups.iter().enumerate() {
            for c in 1..cols {
                b.read()?;
                if possible[i * cols + c] {
                    self.imply(*id, 0, c, b)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn compile(rows: &[&'a K], s: &Signature, b: &mut Budget) -> Result<Self> {
        let mut out = Self {
            role_base: s.classes.len() + 2,
            cols: (s.classes.len() + 2)
                .checked_add(2 * s.roles.len())
                .ok_or(Stop::Limit)?,
            rules: vec![],
            nominals: vec![],
            seeds: vec![],
            alternatives: vec![],
            features: vec![],
        };
        for &k in rows {
            b.read()?;
            if index::top_inclusion(k) {
                continue;
            }
            match k {
                K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                    let exists = out.exists(p, matches!(k, K::ObjectPropertyRange(..)), s)?;
                    let z = out.concept(c, s, b)?;
                    out.imply(exists, 0, z, b)?;
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), q) => {
                    for inverse in [false, true] {
                        let a = out.exists(p, inverse, s)?;
                        let z = out.exists(q, inverse, s)?;
                        out.imply(a, 0, z, b)?;
                    }
                }
                K::ObjectPropertyAssertion(p, a, z) => {
                    let from = out.exists(p, false, s)?;
                    let to = out.exists(p, true, s)?;
                    b.push(&mut out.seeds, (s.name(a)?, from))?;
                    b.push(&mut out.seeds, (s.name(z)?, to))?;
                }
                K::SubClassOf(x, y) => {
                    let a = out.concept(x, s, b)?;
                    let z = out.concept(y, s, b)?;
                    out.imply(a, 0, z, b)?;
                }
                K::EquivalentClasses(cs) => {
                    let mut first = None;
                    for e in cs {
                        let id = out.concept(e, s, b)?;
                        if let Some(f) = first {
                            out.imply(f, 0, id, b)?;
                            out.imply(id, 0, f, b)?
                        } else {
                            first = Some(id)
                        }
                    }
                }
                K::ClassAssertion(c, n) => {
                    let id = out.concept(c, s, b)?;
                    b.push(&mut out.seeds, (s.name(n)?, id))?;
                }
                K::FunctionalObjectProperty(p) => b.push(
                    &mut out.features,
                    Feature {
                        prop: p,
                        kind: Restriction::AtMostOne,
                        id: 0,
                    },
                )?,
                _ => (),
            }
        }
        out.links(b)?;
        out.common_types(s, b)?;
        Ok(out)
    }
    pub(super) fn label(
        &self,
        v: &mut [u64],
        point: impl Fn(usize) -> u64,
        domain: u64,
        b: &mut Budget,
    ) -> Result<()> {
        for &(n, c) in &self.seeds {
            b.read()?;
            v[c] |= point(n)
        }
        self.close(v, domain, b)
    }
    /// Adds choices only to proposed model points. The caller re-evaluates the
    /// source axioms on them and keeps these labels out of the proof columns.
    pub(super) fn choose(
        &self,
        v: &mut [u64],
        points: u64,
        round: usize,
        b: &mut Budget,
    ) -> Result<bool> {
        let mut any = false;
        loop {
            let mut changed = false;
            for (union, members) in &self.alternatives {
                b.read()?;
                let mut missing = v[*union] & points;
                for &m in members {
                    b.read()?;
                    missing &= !v[m]
                }
                if missing != 0 {
                    v[members[round % members.len()]] |= missing;
                    changed = true;
                }
            }
            if !changed {
                return Ok(any);
            }
            any = true;
            self.close(v, v[0], b)?;
        }
    }
    fn close(&self, v: &mut [u64], domain: u64, b: &mut Budget) -> Result<()> {
        loop {
            let mut changed = false;
            for r in &self.rules {
                b.read()?;
                let new = v[r.first] & v[r.second] & !v[r.head];
                if new != 0 {
                    v[r.head] |= new;
                    changed = true
                }
            }
            if !changed {
                return Ok(());
            }
            debug_assert_eq!(v[0], domain);
        }
    }
}
