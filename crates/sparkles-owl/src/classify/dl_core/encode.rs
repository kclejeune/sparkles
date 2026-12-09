//! Ground constraints over a table of represented elements. In the unrestricted
//! database the active rows are an injective image of the denotations of the names
//! and one arbitrary query witness. Edges to other elements may always exist.
//! Every unrestricted model therefore induces a satisfying assignment to these
//! clauses. A refutation uses a fresh database, with no finite-domain premises.
use super::{
    model::Model,
    sat::{Lit, Sat},
    *,
};
mod replay;

pub(super) const SLOTS: usize = 32;
type Values = [Lit; SLOTS];
const YES: Lit = 1;
const NO: Lit = -1;
#[derive(Clone, Copy, PartialEq)]
enum Domain {
    Component,
    Finite,
    Unrestricted,
}
struct Table<'s, 'a> {
    db: Sat,
    sig: &'s Signature<'a>,
    n: usize,
    domain: Domain,
    active: Values,
    classes: Vec<Values>,
    names: Vec<Values>,
    edges: Vec<Values>,
    enumerated_roles: Vec<&'a P>,
    source_starts: Vec<usize>,
}
impl Table<'_, '_> {
    fn pair(&mut self, l: Lit, r: Lit, and: bool, b: &mut Budget) -> Result<Lit> {
        b.read()?;
        if !and {
            return Ok(-self.pair(-l, -r, true, b)?);
        }
        if l == NO || r == NO || l == -r {
            return Ok(NO);
        }
        if l == YES || l == r {
            return Ok(r);
        }
        if r == YES {
            return Ok(l);
        }
        let v = self.db.var(b)?;
        self.db.clause([-v, l], b)?;
        self.db.clause([-v, r], b)?;
        self.db.clause([v, -l, -r], b)?;
        Ok(v)
    }
    fn implies(&mut self, l: Lit, r: Lit, b: &mut Budget) -> Result<()> {
        b.read()?;
        if l != NO && r != YES && l != r {
            self.db.clause([-l, r], b)?;
        }
        Ok(())
    }
    fn arr(&mut self, b: &mut Budget) -> Result<Values> {
        let mut xs = [NO; SLOTS];
        for x in &mut xs[..self.n] {
            *x = self.db.var(b)?
        }
        Ok(xs)
    }
    fn class(&self, c: usize) -> Values {
        match c {
            0 => [YES; SLOTS],
            1 => [NO; SLOTS],
            _ => self.classes[c - 2],
        }
    }
    fn edge(&self, p: &P, x: usize, y: usize) -> Result<Lit> {
        let (x, y) = if matches!(p, P::Property(_)) {
            (x, y)
        } else {
            (y, x)
        };
        Ok(self.edges[self.sig.role(p)? * self.n + x][y])
    }
    fn expr(&mut self, c: &C, depth: usize, b: &mut Budget) -> Result<Values> {
        b.read()?;
        if depth >= 32 {
            return Err(Stop::Limit);
        }
        let mut out = [NO; SLOTS];
        let (p, fill, lo, hi, named_fill) = match c {
            C::Class(c) => return Ok(self.class(self.sig.class(c)?)),
            C::ObjectComplementOf(f) => {
                let xs = self.expr(f, depth + 1, b)?;
                for x in 0..self.n {
                    b.read()?;
                    out[x] = -xs[x]
                }
                return Ok(out);
            }
            C::ObjectIntersectionOf(xs) | C::ObjectUnionOf(xs) => {
                let and = matches!(c, C::ObjectIntersectionOf(_));
                if and {
                    out.fill(YES)
                }
                for f in xs {
                    let v = self.expr(f, depth + 1, b)?;
                    for x in 0..self.n {
                        out[x] = self.pair(out[x], v[x], and, b)?
                    }
                }
                return Ok(out);
            }
            C::ObjectOneOf(ns) => {
                for i in ns {
                    let v = self.names[self.sig.name(i)?];
                    for x in 0..self.n {
                        out[x] = self.pair(out[x], v[x], false, b)?
                    }
                }
                return Ok(out);
            }
            C::ObjectHasValue(p, i) => (p, self.names[self.sig.name(i)?], 1, None, true),
            C::ObjectSomeValuesFrom(p, f) => (
                p,
                self.expr(f, depth + 1, b)?,
                1,
                None,
                matches!(**f, C::ObjectOneOf(_)),
            ),
            C::ObjectAllValuesFrom(p, f) => {
                let mut vs = self.expr(f, depth + 1, b)?;
                for v in &mut vs[..self.n] {
                    *v = -*v
                }
                (p, vs, 0, Some(0), false)
            }
            C::ObjectMinCardinality(n, p, f)
            | C::ObjectMaxCardinality(n, p, f)
            | C::ObjectExactCardinality(n, p, f) => {
                let fill = match f {
                    Some(f) => self.expr(f, depth + 1, b)?,
                    None => [YES; SLOTS],
                };
                let lo = if matches!(c, C::ObjectMaxCardinality(..)) {
                    0
                } else {
                    *n
                };
                let hi = (!matches!(c, C::ObjectMinCardinality(..))).then_some(*n);
                (
                    p,
                    fill,
                    lo,
                    hi,
                    matches!(f.as_deref(), Some(C::ObjectOneOf(_))),
                )
            }
            _ => return Err(Stop::Limit),
        };
        let mut closed = self.domain != Domain::Unrestricted || named_fill;
        if !closed {
            for r in &self.enumerated_roles {
                b.read()?;
                closed |= *r == p;
            }
        }
        let depth_needed = (hi.map_or(lo as usize, |h| (h as usize).saturating_add(1))).min(self.n);
        for (x, o) in out.iter_mut().enumerate().take(self.n) {
            let mut at_least = [NO; SLOTS + 1];
            at_least[0] = YES;
            for (y, &qualifies) in fill.iter().enumerate().take(self.n) {
                let edge = self.edge(p, x, y)?;
                let next = self.pair(edge, qualifies, true, b)?;
                for k in (1..=depth_needed.min(y + 1)).rev() {
                    let more = self.pair(at_least[k - 1], next, true, b)?;
                    at_least[k] = self.pair(at_least[k], more, false, b)?;
                }
            }
            let min = at_least.get(lo as usize).copied().unwrap_or(NO);
            let over = hi
                .and_then(|h| at_least.get((h as usize).saturating_add(1)))
                .copied()
                .unwrap_or(NO);
            let min = if closed || min == YES {
                min
            } else {
                let unknown = self.db.var(b)?;
                self.pair(min, unknown, false, b)?
            };
            let max = if closed || hi.is_none() {
                -over
            } else {
                let unknown = self.db.var(b)?;
                self.pair(-over, unknown, true, b)?
            };
            *o = self.pair(min, max, true, b)?;
        }
        Ok(out)
    }
    fn gci(&mut self, a: Values, z: Values, b: &mut Budget) -> Result<()> {
        for x in 0..self.n {
            b.read()?;
            if a[x] != NO && z[x] != YES && a[x] != z[x] {
                self.db.clause([-self.active[x], -a[x], z[x]], b)?;
            }
        }
        Ok(())
    }
    fn chain(&mut self, p: &P, q: &P, r: &P, b: &mut Budget) -> Result<()> {
        for x in 0..self.n {
            for y in 0..self.n {
                for z in 0..self.n {
                    self.db.clause(
                        [
                            -self.edge(p, x, y)?,
                            -self.edge(q, y, z)?,
                            self.edge(r, x, z)?,
                        ],
                        b,
                    )?;
                }
            }
        }
        Ok(())
    }
    // Sparse components leave unmentioned predicates empty and unmentioned
    // names at their checked isolated points. Allocate a column only when
    // the query or a newly added source axiom constrains that symbol.
    fn prepare_class(&mut self, c: usize, b: &mut Budget) -> Result<()> {
        if c >= 2 && self.classes[c - 2][0] == 0 {
            self.classes[c - 2] = self.arr(b)?;
        }
        Ok(())
    }
    fn prepare_name(&mut self, i: usize, b: &mut Budget) -> Result<()> {
        if self.names[i][0] == 0 {
            let row = self.arr(b)?;
            let mut seen = NO;
            for &l in &row[..self.n] {
                self.implies(l, -seen, b)?;
                seen = self.pair(seen, l, false, b)?;
            }
            self.names[i] = row;
        }
        Ok(())
    }
    fn prepare_row(&mut self, k: &K, b: &mut Budget) -> Result<()> {
        if index::top_inclusion(k) || !logical(k) {
            return Ok(());
        }
        visit_axiom_entities(k, &mut |e| {
            b.read()?;
            match e {
                EntityRef::Class(c) => self.prepare_class(self.sig.class(c)?, b)?,
                EntityRef::NamedIndividual(n) => self.prepare_name(
                    self.sig
                        .names
                        .binary_search(&n)
                        .map_err(|_| Stop::Invalid)?,
                    b,
                )?,
                EntityRef::ObjectProperty(p) => {
                    let start = self
                        .sig
                        .roles
                        .binary_search(&p)
                        .map_err(|_| Stop::Invalid)?
                        * self.n;
                    if self.edges[start][0] == 0 {
                        for x in start..start + self.n {
                            self.edges[x] = self.arr(b)?;
                        }
                    }
                }
                _ => (),
            }
            Ok(())
        })
    }
    fn row(&mut self, k: &K, b: &mut Budget) -> Result<()> {
        if index::top_inclusion(k) {
            return Ok(());
        }
        match k {
            K::Declaration(_) => (),
            K::SubClassOf(a, z) => {
                let a = self.expr(a, 0, b)?;
                let z = self.expr(z, 0, b)?;
                self.gci(a, z, b)?
            }
            K::EquivalentClasses(xs) => {
                let mut first = None;
                for e in xs {
                    let es = self.expr(e, 0, b)?;
                    if let Some(f) = first {
                        self.gci(f, es, b)?;
                        self.gci(es, f, b)?
                    } else {
                        first = Some(es)
                    }
                }
            }
            K::DisjointClasses(xs) => {
                let mut seen = [NO; SLOTS];
                for e in xs {
                    let es = self.expr(e, 0, b)?;
                    for x in 0..self.n {
                        self.db.clause([-self.active[x], -seen[x], -es[x]], b)?;
                        seen[x] = self.pair(seen[x], es[x], false, b)?;
                    }
                }
            }
            K::ObjectPropertyRange(p, c) | K::ObjectPropertyDomain(p, c) => {
                let vs = self.expr(c, 0, b)?;
                for x in 0..self.n {
                    for y in 0..self.n {
                        let i = if matches!(k, K::ObjectPropertyRange(..)) {
                            y
                        } else {
                            x
                        };
                        self.implies(self.edge(p, x, y)?, vs[i], b)?;
                    }
                }
            }
            K::ClassAssertion(c, i) => {
                let cs = self.expr(c, 0, b)?;
                self.gci(self.names[self.sig.name(i)?], cs, b)?
            }
            K::SameIndividual(xs) => {
                if let Some(first) = xs.first() {
                    let fs = self.names[self.sig.name(first)?];
                    for i in xs {
                        self.gci(fs, self.names[self.sig.name(i)?], b)?
                    }
                }
            }
            K::DifferentIndividuals(xs) => {
                let mut seen = [NO; SLOTS];
                for i in xs {
                    let ns = self.names[self.sig.name(i)?];
                    for x in 0..self.n {
                        self.implies(seen[x], -ns[x], b)?;
                        seen[x] = self.pair(seen[x], ns[x], false, b)?;
                    }
                }
            }
            K::ObjectPropertyAssertion(p, i, j) | K::NegativeObjectPropertyAssertion(p, i, j) => {
                let is = self.names[self.sig.name(i)?];
                let js = self.names[self.sig.name(j)?];
                for (x, &a) in is.iter().enumerate().take(self.n) {
                    for (y, &z) in js.iter().enumerate().take(self.n) {
                        let edge = self.edge(p, x, y)?;
                        self.db.clause(
                            [
                                -a,
                                -z,
                                if matches!(k, K::ObjectPropertyAssertion(..)) {
                                    edge
                                } else {
                                    -edge
                                },
                            ],
                            b,
                        )?;
                    }
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), q) if ps.len() == 2 => {
                self.chain(&ps[0], &ps[1], q, b)?
            }
            K::TransitiveObjectProperty(p) => self.chain(p, p, p, b)?,
            K::IrreflexiveObjectProperty(p) => {
                for x in 0..self.n {
                    self.db.clause([-self.edge(p, x, x)?], b)?;
                }
            }
            K::SymmetricObjectProperty(p) => {
                for x in 0..self.n {
                    for y in 0..self.n {
                        self.implies(self.edge(p, x, y)?, self.edge(p, y, x)?, b)?;
                    }
                }
            }
            K::FunctionalObjectProperty(p) | K::InverseFunctionalObjectProperty(p) => {
                for x in 0..self.n {
                    let mut seen = NO;
                    for y in 0..self.n {
                        let e = if matches!(k, K::FunctionalObjectProperty(_)) {
                            self.edge(p, x, y)?
                        } else {
                            self.edge(p, y, x)?
                        };
                        self.implies(seen, -e, b)?;
                        seen = self.pair(seen, e, false, b)?;
                    }
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), q)
            | K::InverseObjectProperties(p, q) => {
                for x in 0..self.n {
                    for y in 0..self.n {
                        let a = self.edge(p, x, y)?;
                        if matches!(k, K::InverseObjectProperties(..)) {
                            let z = self.edge(q, y, x)?;
                            self.implies(a, z, b)?;
                            self.implies(z, a, b)?
                        } else {
                            self.implies(a, self.edge(q, x, y)?, b)?
                        }
                    }
                }
            }
            K::EquivalentObjectProperties(ps) => {
                if let Some(first) = ps.first() {
                    for p in ps {
                        for x in 0..self.n {
                            for y in 0..self.n {
                                let a = self.edge(first, x, y)?;
                                let z = self.edge(p, x, y)?;
                                self.implies(a, z, b)?;
                                self.implies(z, a, b)?;
                            }
                        }
                    }
                }
            }
            _ if !logical(k) => (),
            _ => return Err(Stop::Limit),
        }
        Ok(())
    }
}

impl<'s, 'a> Table<'s, 'a> {
    fn build(
        domain: Domain,
        n: usize,
        sig: &'s Signature<'a>,
        rows: &[&'a K],
        q: Query,
        b: &mut Budget,
    ) -> Result<Self> {
        if !(1..=SLOTS).contains(&n) {
            return Err(Stop::Limit);
        }
        let mut t = Self {
            db: Sat::new(),
            sig,
            n,
            domain,
            active: [YES; SLOTS],
            classes: vec![],
            names: vec![],
            edges: vec![],
            enumerated_roles: vec![],
            source_starts: vec![],
        };
        if t.db.var(b)? != YES {
            return Err(Stop::Invalid);
        }
        t.db.clause([YES], b)?;
        if domain == Domain::Unrestricted {
            // The injection always fits, even when every original name and the
            // witness denote different elements. No domain-cover axiom is emitted.
            if n <= sig.names.len() {
                return Err(Stop::Invalid);
            }
            t.active = t.arr(b)?;
            t.db.clause([t.active[0]], b)?;
            for &k in rows {
                b.read()?;
                if let K::ObjectPropertyRange(p, C::ObjectOneOf(_)) = k {
                    b.push(&mut t.enumerated_roles, p)?
                }
            }
        }
        if domain == Domain::Component {
            t.classes = b.zeros(sig.classes.len(), [0; SLOTS])?;
            t.names = b.zeros(sig.names.len(), [0; SLOTS])?;
            t.edges = b.zeros(
                sig.roles.len().checked_mul(n).ok_or(Stop::Limit)?,
                [0; SLOTS],
            )?;
        } else {
            for _ in &sig.classes {
                let row = t.arr(b)?;
                b.push(&mut t.classes, row)?
            }
            for _ in &sig.names {
                let row = t.arr(b)?;
                let mut seen = NO;
                for (x, &l) in row.iter().enumerate().take(n) {
                    t.implies(l, -seen, b)?;
                    t.implies(l, t.active[x], b)?;
                    seen = t.pair(seen, l, false, b)?;
                }
                t.db.clause([seen], b)?;
                b.push(&mut t.names, row)?;
            }
            for _ in &sig.roles {
                for x in 0..n {
                    let row = t.arr(b)?;
                    if domain == Domain::Unrestricted {
                        for (y, &l) in row.iter().enumerate().take(n) {
                            t.implies(l, t.active[x], b)?;
                            t.implies(l, t.active[y], b)?
                        }
                    }
                    b.push(&mut t.edges, row)?;
                }
            }
        }
        if let Query::Counter(from, to) = q {
            let from = match from {
                Source::Class(c) => {
                    t.prepare_class(c, b)?;
                    t.class(c)[0]
                }
                Source::Name(i) => {
                    t.prepare_name(i, b)?;
                    t.names[i][0]
                }
            };
            t.prepare_class(to, b)?;
            t.db.clause([from], b)?;
            t.db.clause([-t.class(to)[0]], b)?;
        }
        for ax in rows {
            b.read()?;
            if domain == Domain::Unrestricted {
                b.push(&mut t.source_starts, t.db.clause_count())?;
            }
            if domain != Domain::Component {
                t.row(ax, b)?;
            }
        }
        Ok(t)
    }
}
pub(super) fn refuted(sig: &Signature, rows: &[&K], q: Query, b: &mut Budget) -> Result<bool> {
    let n = sig.names.len().checked_add(1).ok_or(Stop::Limit)?;
    if n > SLOTS {
        return Ok(false);
    }
    let mut t = Table::build(Domain::Unrestricted, n, sig, rows, q, b)?;
    let initial = t.db.clause_count();
    let refuted = !t.db.solve(b)?;
    if refuted {
        replay::premises(&t, rows, q, initial, b)?;
    }
    b.evidence.refutations += usize::from(refuted);
    Ok(refuted)
}
pub(super) fn witness(
    sig: &Signature,
    rows: &[&K],
    n: usize,
    q: Query,
    b: &mut Budget,
) -> Result<Option<Model>> {
    let t = Table::build(Domain::Finite, n, sig, rows, q, b)?;
    decoded(t, rows, q, None, b)
}
pub(super) fn component(
    ground: isolated::Ground,
    n: usize,
    q: Query,
    known: Option<&Answers>,
    b: &mut Budget,
) -> Result<Option<Model>> {
    let mut t = Table::build(Domain::Component, n, ground.signature, ground.rows, q, b)?;
    if let (Some(a), Query::Counter(src, _)) = (known, q) {
        let row = match src {
            Source::Class(i) => i,
            Source::Name(i) => a.cols + i,
        };
        for c in 2..a.cols {
            b.read()?;
            if a.proved(row, c) {
                t.prepare_class(c, b)?;
                t.db.clause([t.class(c)[0]], b)?;
            }
        }
    }
    decoded(t, ground.rows, q, Some(ground), b)
}
fn decoded(
    mut t: Table,
    rows: &[&K],
    q: Query,
    ground: Option<isolated::Ground>,
    b: &mut Budget,
) -> Result<Option<Model>> {
    let n = t.n;
    let sig = t.sig;

    let mut included = if ground.is_some() {
        b.zeros(rows.len(), false)?
    } else {
        vec![]
    };
    loop {
        if !t.db.solve(b)? {
            return Ok(None);
        }
        let mark = b.memory.mark();
        let mask = |row: &Values, b: &mut Budget| -> Result<u64> {
            let mut bits = 0;
            if row[0] == 0 {
                return Ok(0);
            }
            for (x, &l) in row.iter().enumerate().take(n) {
                b.read()?;
                if t.db.value(l) > 0 {
                    bits |= 1 << x
                }
            }
            Ok(bits)
        };
        let mut m = Model {
            slots: n,
            classes: vec![],
            names: vec![],
            roles: vec![],
        };
        for row in &t.classes {
            let bits = mask(row, b)?;
            b.push(&mut m.classes, bits)?;
        }
        for row in &t.edges {
            let bits = mask(row, b)?;
            b.push(&mut m.roles, bits)?;
        }
        for row in &t.names {
            let bits = mask(row, b)?;
            if bits == 0 && ground.is_some() {
                let outside = n.checked_add(m.names.len()).ok_or(Stop::Limit)?;
                b.push(&mut m.names, outside)?;
                continue;
            }
            if bits.count_ones() != 1 {
                return Err(Stop::Invalid);
            }
            b.push(&mut m.names, bits.trailing_zeros() as usize)?;
        }
        if ground.is_some() {
            // Propose sparse models from the query and just the original axioms a
            // candidate violates. Adding a row strengthens only this finite search.
            // The independent final check still ranges over every source axiom.
            let mut missing = Vec::new();
            for (i, &k) in rows.iter().enumerate() {
                b.read()?;
                if !m.axiom(k, sig, b)? {
                    if included[i] {
                        return Err(Stop::Invalid);
                    }
                    b.push(&mut missing, i)?;
                }
            }
            if !missing.is_empty() {
                drop(m);
                let retained = vec_bytes(&missing);
                b.memory.settle(mark, 0, retained);
                t.db.restart(b)?;
                for &i in &missing {
                    b.read()?;
                    included[i] = true;
                    t.prepare_row(rows[i], b)?;
                    t.row(rows[i], b)?;
                }
                drop(missing);
                b.memory.free(retained);
                continue;
            }
        }
        let valid = match ground {
            Some(g) => m.check_extension(g, q, b)?,
            None => m.check(rows, sig, q, b)?,
        };
        if !valid {
            return Err(Stop::Invalid);
        }
        b.evidence.models += 1;
        return Ok(Some(m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replays_unrestricted_source_forms_and_query_assumptions() {
        let axioms = super::super::tests::ontology(
            "
            ObjectPropertyRange(:p ObjectOneOf(:a :b))
            ObjectPropertyDomain(:p ObjectIntersectionOf(:A ObjectComplementOf(:B)))
            EquivalentClasses(:U ObjectUnionOf(:A :B))
            DisjointClasses(:A :B :C)
            SubClassOf(:A ObjectSomeValuesFrom(:p :B))
            SubClassOf(:B ObjectAllValuesFrom(:open :C))
            SubClassOf(:C ObjectHasValue(ObjectInverseOf(:p) :a))
            ClassAssertion(ObjectExactCardinality(1 :open :B) :b)
            SubClassOf(:U ObjectMinCardinality(4 :open))
            SubClassOf(:U ObjectMaxCardinality(1 :open ObjectOneOf(:b)))
            SameIndividual(:a :b) DifferentIndividuals(:a :b)
            ObjectPropertyAssertion(:p :a :b) NegativeObjectPropertyAssertion(:open :a :b)
            FunctionalObjectProperty(:p) InverseFunctionalObjectProperty(:open)
            SymmetricObjectProperty(:s) IrreflexiveObjectProperty(:s) TransitiveObjectProperty(:t)
            SubObjectPropertyOf(ObjectPropertyChain(:s :p) :t)
            SubObjectPropertyOf(:s :open) EquivalentObjectProperties(:p :q)
            InverseObjectProperties(:q :s)",
        );
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        super::super::tests::run_test(|b| {
            let sig = Signature::read(&rows, b).unwrap();
            for q in [
                Query::Counter(Source::Class(2), 3),
                Query::Counter(Source::Name(1), 1),
            ] {
                let t = Table::build(Domain::Unrestricted, 3, &sig, &rows, q, b).unwrap();
                replay::premises(&t, &rows, q, t.db.clause_count(), b).unwrap();
            }
        });
    }

    #[test]
    fn rejects_a_corrupted_source_linked_initial_clause() {
        let axioms = super::super::tests::ontology(
            "ClassAssertion(:C :a) ClassAssertion(ObjectComplementOf(:C) :a)",
        );
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        super::super::tests::run_test(|b| {
            let sig = Signature::read(&rows, b).unwrap();
            let q = Query::Consistent;
            let mut t = Table::build(Domain::Unrestricted, 2, &sig, &rows, q, b).unwrap();
            let initial = t.db.clause_count();
            assert!(!t.db.solve(b).unwrap());
            replay::premises(&t, &rows, q, initial, b).unwrap();
            let substituted = [rows[0], rows[0]];
            assert!(matches!(
                replay::premises(&t, &substituted, q, initial, b),
                Err(Stop::Invalid)
            ));
            t.db.flip_first_literal(t.source_starts[1]);
            assert!(matches!(
                replay::premises(&t, &rows, q, initial, b),
                Err(Stop::Invalid)
            ));
        });
    }
}
