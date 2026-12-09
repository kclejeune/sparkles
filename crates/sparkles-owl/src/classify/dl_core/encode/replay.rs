//! Replay the initial parents of a resolution proof in source order. A cursor
//! binds primitive atoms and fresh gate variables independently of the solver.
//! Each source obligation must consume precisely its own interval of clauses.
use super::*;

struct Replay<'t, 's, 'a> {
    table: &'t Table<'s, 'a>,
    rows: &'t [&'a K],
    next_var: Lit,
    next_clause: usize,
}

impl Replay<'_, '_, '_> {
    fn fresh(&mut self) -> Result<Lit> {
        self.next_var = self.next_var.checked_add(1).ok_or(Stop::Invalid)?;
        Ok(self.next_var)
    }

    fn clause(&mut self, expected: &[Lit], b: &mut Budget) -> Result<()> {
        b.read()?;
        if self.table.db.premise(self.next_clause) != Some(expected) {
            return Err(Stop::Invalid);
        }
        self.next_clause += 1;
        Ok(())
    }

    fn and(&mut self, a: Lit, z: Lit, b: &mut Budget) -> Result<Lit> {
        b.read()?;
        if a == NO || z == NO || a == -z {
            return Ok(NO);
        }
        if a == YES || a == z {
            return Ok(z);
        }
        if z == YES {
            return Ok(a);
        }
        let p = self.fresh()?;
        self.clause(&[-p, a], b)?;
        self.clause(&[-p, z], b)?;
        self.clause(&[p, -a, -z], b)?;
        Ok(p)
    }

    fn or(&mut self, a: Lit, z: Lit, b: &mut Budget) -> Result<Lit> {
        Ok(-self.and(-a, -z, b)?)
    }

    fn implies(&mut self, a: Lit, z: Lit, b: &mut Budget) -> Result<()> {
        b.read()?;
        if a != NO && z != YES && a != z {
            self.clause(&[-a, z], b)?;
        }
        Ok(())
    }

    fn subset(&mut self, a: Values, z: Values, b: &mut Budget) -> Result<()> {
        for x in 0..self.table.n {
            b.read()?;
            if a[x] != NO && z[x] != YES && a[x] != z[x] {
                self.clause(&[-self.table.active[x], -a[x], z[x]], b)?;
            }
        }
        Ok(())
    }

    fn edge(&self, role: &P, from: usize, to: usize) -> Result<Lit> {
        let column = self.table.sig.role(role)? * self.table.n;
        Ok(match role {
            P::Property(_) => self.table.edges[column + from][to],
            P::InverseOf(_) => self.table.edges[column + to][from],
        })
    }

    fn individual(&self, i: &Individual) -> Result<Values> {
        Ok(self.table.names[self.table.sig.name(i)?])
    }

    fn expr(&mut self, e: &C, b: &mut Budget) -> Result<Values> {
        b.read()?;
        let n = self.table.n;
        let mut out = [NO; SLOTS];
        let (role, fill, lower, upper, finite_fill) = match e {
            C::Class(c) => return Ok(self.table.class(self.table.sig.class(c)?)),
            C::ObjectComplementOf(inner) => return Ok(self.expr(inner, b)?.map(|l| -l)),
            C::ObjectIntersectionOf(xs) | C::ObjectUnionOf(xs) => {
                let intersection = matches!(e, C::ObjectIntersectionOf(_));
                if intersection {
                    out.fill(YES);
                }
                for term in xs {
                    let values = self.expr(term, b)?;
                    for x in 0..n {
                        out[x] = if intersection {
                            self.and(out[x], values[x], b)?
                        } else {
                            self.or(out[x], values[x], b)?
                        };
                    }
                }
                return Ok(out);
            }
            C::ObjectOneOf(names) => {
                for i in names {
                    let v = self.individual(i)?;
                    for x in 0..n {
                        out[x] = self.or(out[x], v[x], b)?;
                    }
                }
                return Ok(out);
            }
            C::ObjectHasValue(r, i) => (r, self.individual(i)?, 1, None, true),
            C::ObjectAllValuesFrom(r, f) => (r, self.expr(f, b)?.map(|l| -l), 0, Some(0), false),
            C::ObjectSomeValuesFrom(r, f) => (
                r,
                self.expr(f, b)?,
                1,
                None,
                matches!(f.as_ref(), C::ObjectOneOf(_)),
            ),
            C::ObjectMinCardinality(k, r, f)
            | C::ObjectMaxCardinality(k, r, f)
            | C::ObjectExactCardinality(k, r, f) => {
                let values = match f {
                    Some(f) => self.expr(f, b)?,
                    None => [YES; SLOTS],
                };
                let (lo, hi) = match e {
                    C::ObjectMinCardinality(..) => (*k, None),
                    C::ObjectMaxCardinality(..) => (0, Some(*k)),
                    _ => (*k, Some(*k)),
                };
                (
                    r,
                    values,
                    lo,
                    hi,
                    matches!(f.as_deref(), Some(C::ObjectOneOf(_))),
                )
            }
            _ => return Err(Stop::Invalid),
        };
        // Closing a role over represented points requires an original range
        // axiom, independently of the encoder's list of closed roles.
        let mut closed = finite_fill;
        if !closed {
            for &row in self.rows {
                b.read()?;
                if matches!(row, K::ObjectPropertyRange(p,C::ObjectOneOf(_)) if p == role) {
                    closed = true;
                    break;
                }
            }
        }
        let depth = upper
            .map_or(lower as usize, |v| (v as usize).saturating_add(1))
            .min(n);
        for (x, value) in out.iter_mut().enumerate().take(n) {
            let mut counts = [NO; SLOTS + 1];
            counts[0] = YES;
            for (y, &qualifies) in fill.iter().enumerate().take(n) {
                let member = self.and(self.edge(role, x, y)?, qualifies, b)?;
                for k in (1..=depth.min(y + 1)).rev() {
                    let with = self.and(counts[k - 1], member, b)?;
                    counts[k] = self.or(counts[k], with, b)?;
                }
            }
            let mut enough = counts.get(lower as usize).copied().unwrap_or(NO);
            if !closed && enough != YES {
                let outside = self.fresh()?;
                enough = self.or(enough, outside, b)?;
            }
            let mut within = upper
                .and_then(|k| counts.get((k as usize).saturating_add(1)))
                .map_or(YES, |v| -*v);
            if !closed && upper.is_some() {
                let outside = self.fresh()?;
                within = self.and(within, outside, b)?;
            }
            *value = self.and(enough, within, b)?;
        }
        Ok(out)
    }

    fn chain(&mut self, left: &P, right: &P, head: &P, b: &mut Budget) -> Result<()> {
        let n = self.table.n;
        for x in 0..n {
            for y in 0..n {
                for z in 0..n {
                    self.clause(
                        &[
                            -self.edge(left, x, y)?,
                            -self.edge(right, y, z)?,
                            self.edge(head, x, z)?,
                        ],
                        b,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn axiom(&mut self, row: &K, b: &mut Budget) -> Result<()> {
        let n = self.table.n;
        if !logical(row) || index::top_inclusion(row) {
            return Ok(());
        }
        match row {
            K::Declaration(_) => (),
            K::SubClassOf(a, z) => {
                let from = self.expr(a, b)?;
                let to = self.expr(z, b)?;
                self.subset(from, to, b)?;
            }
            K::EquivalentClasses(xs) => {
                let mut iter = xs.iter();
                if let Some(first) = iter.next() {
                    let representative = self.expr(first, b)?;
                    for c in iter {
                        let other = self.expr(c, b)?;
                        self.subset(representative, other, b)?;
                        self.subset(other, representative, b)?;
                    }
                }
            }
            K::ClassAssertion(c, i) => {
                let members = self.expr(c, b)?;
                self.subset(self.individual(i)?, members, b)?;
            }
            K::DisjointClasses(xs) => {
                let mut union = [NO; SLOTS];
                for c in xs {
                    let next = self.expr(c, b)?;
                    for x in 0..n {
                        self.clause(&[-self.table.active[x], -union[x], -next[x]], b)?;
                        union[x] = self.or(union[x], next[x], b)?;
                    }
                }
            }
            K::ObjectPropertyRange(r, c) | K::ObjectPropertyDomain(r, c) => {
                let members = self.expr(c, b)?;
                for x in 0..n {
                    for y in 0..n {
                        let endpoint = if matches!(row, K::ObjectPropertyDomain(..)) {
                            x
                        } else {
                            y
                        };
                        self.implies(self.edge(r, x, y)?, members[endpoint], b)?;
                    }
                }
            }
            K::SameIndividual(xs) => {
                if let Some(i) = xs.first() {
                    for j in xs {
                        self.subset(self.individual(i)?, self.individual(j)?, b)?;
                    }
                }
            }
            K::DifferentIndividuals(xs) => {
                let mut used = [NO; SLOTS];
                for i in xs {
                    let loc = self.individual(i)?;
                    for x in 0..n {
                        self.implies(used[x], -loc[x], b)?;
                        used[x] = self.or(used[x], loc[x], b)?;
                    }
                }
            }
            K::ObjectPropertyAssertion(r, i, j) | K::NegativeObjectPropertyAssertion(r, i, j) => {
                let (left, right) = (self.individual(i)?, self.individual(j)?);
                for (x, &a) in left.iter().take(n).enumerate() {
                    for (y, &z) in right.iter().take(n).enumerate() {
                        let edge = self.edge(r, x, y)?;
                        let required = if matches!(row, K::NegativeObjectPropertyAssertion(..)) {
                            -edge
                        } else {
                            edge
                        };
                        self.clause(&[-a, -z, required], b)?;
                    }
                }
            }
            K::TransitiveObjectProperty(r) => self.chain(r, r, r, b)?,
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), r) if ps.len() == 2 => {
                self.chain(&ps[0], &ps[1], r, b)?
            }
            K::IrreflexiveObjectProperty(r) => {
                for x in 0..n {
                    self.clause(&[-self.edge(r, x, x)?], b)?;
                }
            }
            K::FunctionalObjectProperty(r) | K::InverseFunctionalObjectProperty(r) => {
                for x in 0..n {
                    let mut used = NO;
                    for y in 0..n {
                        let incident = if matches!(row, K::InverseFunctionalObjectProperty(_)) {
                            self.edge(r, y, x)?
                        } else {
                            self.edge(r, x, y)?
                        };
                        self.implies(used, -incident, b)?;
                        used = self.or(used, incident, b)?;
                    }
                }
            }
            K::SymmetricObjectProperty(r) => {
                for x in 0..n {
                    for y in 0..n {
                        self.implies(self.edge(r, x, y)?, self.edge(r, y, x)?, b)?;
                    }
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), q)
            | K::InverseObjectProperties(p, q) => {
                let inverse = matches!(row, K::InverseObjectProperties(..));
                for x in 0..n {
                    for y in 0..n {
                        let a = self.edge(p, x, y)?;
                        let z = if inverse {
                            self.edge(q, y, x)?
                        } else {
                            self.edge(q, x, y)?
                        };
                        self.implies(a, z, b)?;
                        if inverse {
                            self.implies(z, a, b)?;
                        }
                    }
                }
            }
            K::EquivalentObjectProperties(ps) => {
                if let Some(p) = ps.first() {
                    for q in ps {
                        for x in 0..n {
                            for y in 0..n {
                                let (a, z) = (self.edge(p, x, y)?, self.edge(q, x, y)?);
                                self.implies(a, z, b)?;
                                self.implies(z, a, b)?;
                            }
                        }
                    }
                }
            }
            _ => return Err(Stop::Invalid),
        }
        Ok(())
    }

    fn bind(&mut self, vars: &Values, b: &mut Budget) -> Result<()> {
        for &var in &vars[..self.table.n] {
            b.read()?;
            if var != self.fresh()? {
                return Err(Stop::Invalid);
            }
        }
        Ok(())
    }

    fn header(&mut self, query: Query, b: &mut Budget) -> Result<()> {
        let t = self.table;
        if t.domain != Domain::Unrestricted
            || t.n != t.sig.names.len() + 1
            || t.n > SLOTS
            || self.fresh()? != YES
            || t.classes.len() != t.sig.classes.len()
            || t.edges.len() != t.n * t.sig.roles.len()
            || t.names.len() != t.sig.names.len()
        {
            return Err(Stop::Invalid);
        }
        self.clause(&[YES], b)?;
        self.bind(&t.active, b)?;
        self.clause(&[t.active[0]], b)?;
        for row in &t.classes {
            self.bind(row, b)?;
        }
        for row in &t.names {
            self.bind(row, b)?;
            let mut used = NO;
            for (x, &name) in row.iter().take(t.n).enumerate() {
                self.implies(name, -used, b)?;
                self.implies(name, t.active[x], b)?;
                used = self.or(used, name, b)?;
            }
            self.clause(&[used], b)?;
        }
        for (i, row) in t.edges.iter().enumerate() {
            self.bind(row, b)?;
            for (y, &edge) in row.iter().take(t.n).enumerate() {
                self.implies(edge, t.active[i % t.n], b)?;
                self.implies(edge, t.active[y], b)?;
            }
        }
        if let Query::Counter(subject, target) = query {
            let positive = match subject {
                Source::Class(c) => t.class(c)[0],
                Source::Name(i) => t.names[i][0],
            };
            self.clause(&[positive], b)?;
            self.clause(&[-t.class(target)[0]], b)?;
        }
        Ok(())
    }
}

pub(super) fn premises(
    t: &Table,
    rows: &[&K],
    query: Query,
    initial: usize,
    b: &mut Budget,
) -> Result<()> {
    let mut replay = Replay {
        table: t,
        rows,
        next_var: 0,
        next_clause: 0,
    };
    replay.header(query, b)?;
    if t.source_starts.len() != rows.len() {
        return Err(Stop::Invalid);
    }
    for (&row, &start) in rows.iter().zip(&t.source_starts) {
        b.read()?;
        if replay.next_clause != start {
            return Err(Stop::Invalid);
        }
        replay.axiom(row, b)?;
    }
    if replay.next_clause != initial {
        return Err(Stop::Invalid);
    }
    Ok(())
}
