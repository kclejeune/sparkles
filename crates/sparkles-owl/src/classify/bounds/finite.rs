//! Finite countermodels for a ground ABox with flat, guarded class definitions.
//!
//! The lower pass uses only consequences. It runs once on the assertions and
//! separately for each class with a fresh element of that class. Witnesses in
//! this pass need not denote different elements. The upper passes instead give
//! every vertex its own interpretation, make choices and check *all* axioms.
//! The choices are heuristics. An unsupported row, a failed check or any extra
//! bit common to the models abandons this certificate.
//!
//! In particular, a probe of a subclass of an enumeration must use one of the
//! actual members in a model. Doing this in the lower pass could spuriously
//! type that individual, even if the probe class were empty.
use super::*;
use crate::vocab;
mod schema;
use schema::*;

#[derive(Debug)]
enum Stop {
    Decline,
    Caller(Error),
}
impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Self::Caller(e)
    }
}
type Check<T> = Result<T, Stop>;

fn require(ok: bool) -> Check<()> {
    if ok { Ok(()) } else { Err(Stop::Decline) }
}

fn step(s: &Scratch<'_>) -> Check<()> {
    require(s.spend_with_poll_interval(1, 32)?)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Bits([u64; 4]);

impl Bits {
    fn has(self, c: usize) -> bool {
        self.0[c / 64] & (1 << (c % 64)) != 0
    }
    fn add(&mut self, c: usize) {
        self.0[c / 64] |= 1 << (c % 64);
    }
    fn include(&mut self, other: Self) {
        for (v, w) in self.0.iter_mut().zip(other.0) {
            *v |= w;
        }
    }
    fn common(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] & other.0[i]))
    }
    fn intersects(self, other: Self) -> bool {
        self.common(other) != Self::default()
    }
    fn iter(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().enumerate().flat_map(|(i, mut word)| {
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let c = word.trailing_zeros() as usize;
                word &= word - 1;
                Some(i * 64 + c)
            })
        })
    }
}

type Edge = (usize, usize, usize);
#[derive(Default)]
struct Graph {
    labels: Vec<Bits>,
    edges: Vec<Edge>,
    seen: FxHashSet<Edge>,
    out: FxHashMap<(usize, usize), Vec<usize>>,
    cursor: usize,
    fixed: usize,
}

impl Graph {
    fn edge(&mut self, x: usize, r: usize, y: usize, s: &Scratch<'_>) -> Check<()> {
        // Register both directions before joining either. A single edge
        // already witnesses the two-step path r followed by inverse(r).
        for e in [(x, r, y), (y, r ^ 1, x)] {
            step(s)?;
            if s.hash_set_insert(&mut self.seen, e)? {
                s.push(&mut self.edges, e)?;
                s.push(s.hash_map_entry(&mut self.out, (e.0, e.1))?, e.2)?;
            }
        }
        Ok(())
    }

    fn node(&mut self, kb: &Schema<'_>, mut label: Bits, s: &Scratch<'_>) -> Check<usize> {
        let x = self.labels.len();
        require(x < 100_000)?;
        label.add(0);
        s.push(&mut self.labels, label)?;
        for &p in &kb.reflexive {
            step(s)?;
            self.edge(x, p, x, s)?;
        }
        Ok(x)
    }

    fn new(kb: &Schema<'_>, ground: bool, s: &Scratch<'_>) -> Check<Self> {
        let mut g = Self::default();
        let mut prefix = 0;
        for &m in &kb.members {
            step(s)?;
            prefix = prefix.max(m + 1);
        }
        g.fixed = if ground { kb.initial.len() } else { prefix };
        for &l in &kb.initial[..g.fixed] {
            step(s)?;
            g.node(kb, l, s)?;
        }
        if ground {
            for &(x, r, y) in &kb.edges {
                step(s)?;
                g.edge(x, r, y, s)?;
            }
        }
        Ok(g)
    }

    fn targets(&self, x: usize, r: usize) -> &[usize] {
        self.out.get(&(x, r)).map_or(&[], Vec::as_slice)
    }

    // Each chain is indexed by its first role and the inverse of its last
    // role, so whichever half arrives last completes the join.
    fn close_roles(&mut self, kb: &Schema<'_>, s: &Scratch<'_>) -> Check<()> {
        while self.cursor < self.edges.len() {
            step(s)?;
            let (x, r, y) = self.edges[self.cursor];
            self.cursor += 1;
            let p = &kb.roles[r];
            self.labels[x].include(p.domain);
            for &q in &p.sup {
                step(s)?;
                self.edge(x, q, y, s)?;
            }
            for &(q, t) in &p.chains {
                step(s)?;
                for i in 0..self.targets(y, q).len() {
                    step(s)?;
                    self.edge(x, t, self.targets(y, q)[i], s)?;
                }
            }
        }
        Ok(())
    }

    fn degree(
        &self,
        kb: &Schema<'_>,
        x: usize,
        r: usize,
        c: usize,
        proof: bool,
        s: &Scratch<'_>,
    ) -> Check<usize> {
        let mut count = 0;
        let mut chosen = [0; 16];
        'candidate: for &y in self.targets(x, r) {
            step(s)?;
            if !self.labels[y].has(c) {
                continue;
            }
            if proof {
                for &z in &chosen[..count] {
                    step(s)?;
                    if y >= self.fixed
                        || z >= self.fixed
                        || !kb.different.contains(&(y.min(z), y.max(z)))
                    {
                        continue 'candidate;
                    }
                }
                chosen[count] = y;
            }
            count += 1;
            if count == 16 {
                break;
            }
        }
        Ok(count)
    }

    fn holds(
        &self,
        kb: &Schema<'_>,
        x: usize,
        rule: Rule,
        proof: bool,
        s: &Scratch<'_>,
    ) -> Check<bool> {
        let r = rule.role;
        let degree = |c| self.degree(kb, x, r, c, proof, s);
        Ok(match rule.test {
            Test::Min(n, c) => degree(c)? >= n,
            Test::ExactOne(c) => (!proof || kb.roles[r].functional) && degree(c)? == 1,
            Test::MaxOne(c) => !proof && degree(c)? <= 1,
            Test::All(c) => {
                if proof {
                    return Ok(false);
                }
                for &y in self.targets(x, r) {
                    step(s)?;
                    if !self.labels[y].has(c) {
                        return Ok(false);
                    }
                }
                true
            }
            Test::Value(y) => {
                require(y < self.fixed)?;
                self.seen.contains(&(x, r, y))
            }
            Test::Loop => self.seen.contains(&(x, r, x)),
        })
    }

    fn generate(
        &mut self,
        kb: &Schema<'_>,
        x: usize,
        rule: Rule,
        pick: Option<bool>,
        s: &Scratch<'_>,
    ) -> Check<()> {
        let r = rule.role;
        let active = self.labels[x].has(rule.class);
        // In a model, keep a guarded universal or maximum false by
        // supplying a counterexample unless its name is already required.
        let (n, c) = match rule.test {
            Test::Min(n, c) if active => (if pick.is_some() { n } else { 1 }, c),
            Test::ExactOne(c) if active => (1, c),
            Test::Value(y) if active => {
                require(y < self.fixed)?;
                return self.edge(x, r, y, s);
            }
            Test::Loop if active => return self.edge(x, r, x, s),
            Test::All(c) if active => {
                for i in 0..self.targets(x, r).len() {
                    step(s)?;
                    let y = self.targets(x, r)[i];
                    self.labels[y].add(c);
                }
                return Ok(());
            }
            Test::MaxOne(c) if !active && pick.is_some() => (2, c),
            Test::All(c) if pick.is_some() => {
                if !self.holds(kb, x, rule, false, s)? {
                    return Ok(());
                }
                (1, kb.apart[c].iter().next().ok_or(Stop::Decline)?)
            }
            _ => return Ok(()),
        };
        let have = self.degree(kb, x, r, c, false, s)?;
        for _ in have..n {
            step(s)?;
            let y = if let Some(reverse) = pick
                && kb.palette == Some(c)
            {
                let mut found = None;
                for i in 0..kb.members.len() {
                    step(s)?;
                    let y = kb.members[if reverse { kb.members.len() - 1 - i } else { i }];
                    if !self.seen.contains(&(x, r, y)) {
                        found = Some(y);
                        break;
                    }
                }
                found.ok_or(Stop::Decline)?
            } else {
                let mut l = Bits::default();
                l.add(c);
                self.node(kb, l, s)?
            };
            self.edge(x, r, y, s)?;
        }
        Ok(())
    }

    fn complete(&mut self, kb: &Schema<'_>, pick: Option<bool>, s: &Scratch<'_>) -> Check<()> {
        for _ in 0..64 {
            step(s)?;
            self.close_roles(kb, s)?;
            let mut changed = false;
            for x in 0..self.labels.len() {
                step(s)?;
                let before = self.labels[x];
                let mut row = before;
                for a in before.iter() {
                    step(s)?;
                    row.include(kb.above[a]);
                }
                let mut forbid = Bits::default();
                for a in row.iter() {
                    step(s)?;
                    forbid.include(kb.apart[a]);
                }
                for &(a, b) in &kb.complements {
                    step(s)?;
                    if forbid.has(a) {
                        row.add(b);
                    }
                    if forbid.has(b) {
                        row.add(a);
                    }
                }
                self.labels[x] = row;
                for &rule in &kb.rules {
                    step(s)?;
                    if self.labels[x].has(rule.guard)
                        && !self.labels[x].has(rule.class)
                        && !matches!(rule.test, Test::All(_) | Test::MaxOne(_))
                        && self.holds(kb, x, rule, pick.is_none(), s)?
                    {
                        self.labels[x].add(rule.class);
                    }
                }
                changed |= before != self.labels[x];
            }
            if changed {
                continue;
            }
            for x in 0..self.labels.len() {
                step(s)?;
                for &rule in &kb.rules {
                    step(s)?;
                    if self.labels[x].has(rule.guard) {
                        if let Test::All(c) = rule.test
                            && self.labels[x].has(rule.class)
                        {
                            for i in 0..self.targets(x, rule.role).len() {
                                step(s)?;
                                let y = self.targets(x, rule.role)[i];
                                changed |= !self.labels[y].has(c);
                            }
                        }
                        self.generate(kb, x, rule, pick, s)?;
                    }
                }
            }
            if changed || self.cursor != self.edges.len() {
                continue;
            }
            if let Some(reverse) = pick {
                for row in &mut self.labels {
                    step(s)?;
                    let before = *row;
                    for &(a, b) in &kb.complements {
                        step(s)?;
                        if !row.has(a) && !row.has(b) {
                            row.add(if reverse { a } else { b });
                        }
                    }
                    for &(a, set) in &kb.covers {
                        step(s)?;
                        if !row.has(a) || row.intersects(set) {
                            continue;
                        }
                        let mut choice = None;
                        for c in set.iter() {
                            step(s)?;
                            if !kb.apart[c].intersects(*row) {
                                choice = Some(c);
                                if !reverse {
                                    break;
                                }
                            }
                        }
                        row.add(choice.ok_or(Stop::Decline)?);
                    }
                    changed |= *row != before;
                }
                if changed {
                    continue;
                }
                self.verify(kb, s)?;
            }
            return Ok(());
        }
        Err(Stop::Decline)
    }

    // Verify the finite interpretation independently of the choice policy.
    // The initial labels and asserted edges only grow. Recheck the role
    // and class rules, including the reverse direction of every definition.
    fn verify(&self, kb: &Schema<'_>, s: &Scratch<'_>) -> Check<()> {
        for &e in &kb.negative {
            step(s)?;
            require(!self.seen.contains(&e))?;
        }
        for &(x, r, y) in &self.edges {
            step(s)?;
            let p = &kb.roles[r];
            require(self.labels[x].common(p.domain) == p.domain)?;
            for &q in &p.sup {
                step(s)?;
                require(self.seen.contains(&(x, q, y)))?;
            }
            for &(q, t) in &p.chains {
                step(s)?;
                for &z in self.targets(y, q) {
                    step(s)?;
                    require(self.seen.contains(&(x, t, z)))?;
                }
            }
            require(!p.irreflexive || x != y)?;
            require(!p.functional || self.targets(x, r).len() <= 1)?;
            for &q in &p.disjoint {
                step(s)?;
                require(!self.seen.contains(&(x, q, y)))?;
            }
        }
        for (x, &row) in self.labels.iter().enumerate() {
            step(s)?;
            for &r in &kb.reflexive {
                step(s)?;
                require(self.seen.contains(&(x, r, x)))?;
            }
            for a in row.iter() {
                step(s)?;
                require(!kb.apart[a].intersects(row) && row.common(kb.above[a]) == kb.above[a])?;
            }
            for &(a, b) in &kb.complements {
                step(s)?;
                require(row.has(a) != row.has(b))?;
            }
            for &(a, set) in &kb.covers {
                step(s)?;
                require(row.has(a) == row.intersects(set))?;
            }
            if let Some(c) = kb.palette
                && row.has(c)
            {
                let mut found = false;
                for &m in &kb.members {
                    step(s)?;
                    found |= x == m;
                }
                require(found)?;
            }
            for &rule in &kb.rules {
                step(s)?;
                require(
                    row.has(rule.class)
                        == (row.has(rule.guard) && self.holds(kb, x, rule, false, s)?),
                )?;
            }
        }
        Ok(())
    }
}

fn prove(kb: &Schema<'_>, s: &Scratch<'_>) -> Check<Vec<Bits>> {
    let mut lower = Vec::new();
    let n = kb.initial.len();
    let count = kb.above.len();
    s.reserve(&mut lower, n + count)?;
    let mark = s.meter.mark();
    {
        let mut g = Graph::new(kb, true, s)?;
        g.complete(kb, None, s)?;
        for &row in &g.labels[..n] {
            step(s)?;
            lower.push(row);
        }
    }
    s.meter.settle(mark, 0, 0);
    for c in 0..count {
        step(s)?;
        let mut g = Graph::new(kb, false, s)?;
        let mut label = Bits::default();
        label.add(c);
        let x = g.node(kb, label, s)?;
        g.complete(kb, None, s)?;
        lower.push(g.labels[x]);
        drop(g);
        s.meter.settle(mark, 0, 0);
    }
    let mut common: Vec<Bits> = Vec::new();
    s.reserve(&mut common, lower.len())?;
    let mark = s.meter.mark();
    for reverse in [false, true] {
        let mut g = Graph::new(kb, true, s)?;
        let mut probes = Vec::new();
        let mut next = 0;
        for c in 0..count {
            step(s)?;
            let mut seed = Bits::default();
            seed.add(c);
            let x = if kb.palette.is_some_and(|p| lower[n + c].has(p)) {
                require(next < kb.members.len())?;
                let x = kb.members[if reverse {
                    kb.members.len() - 1 - next
                } else {
                    next
                }];
                next += 1;
                g.labels[x].add(c);
                x
            } else {
                g.node(kb, seed, s)?
            };
            s.push(&mut probes, x)?;
        }
        g.complete(kb, Some(reverse), s)?;
        for (i, &row) in lower.iter().enumerate() {
            step(s)?;
            let observed = g.labels[if i < n { i } else { probes[i - n] }];
            require(observed.common(row) == row)?;
            if reverse {
                require(common[i].common(observed) == row)?;
            } else {
                common.push(observed);
            }
        }
        drop((g, probes));
        s.meter.settle(mark, 0, 0);
    }
    let bytes = vec_bytes(&common);
    drop(common);
    s.meter.free(bytes);
    Ok(lower)
}

fn project(kb: &Schema<'_>, lower: &[Bits], s: &Scratch<'_>) -> Check<Vec<K>> {
    let mut rows = Vec::new();
    let mut scratch = Held::new(s.meter);
    scratch.grow(vocab::OWL_THING.len(), s)?;
    let top = Class::thing();
    let name = |i: usize| if i == 0 { &top } else { kb.classes[i - 1] };
    // Property declarations alone do not intern roles. Tautological inclusions
    // keep even names used only by eliminated assertions and class expressions.
    for &p in kb.properties.keys() {
        step(s)?;
        s.grow(2 * p.as_str().len())?;
        s.push(
            &mut rows,
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p.into()), p.into()),
        )?;
    }
    for &p in kb.data_properties.keys() {
        step(s)?;
        s.grow(2 * p.as_str().len())?;
        s.push(&mut rows, K::SubDataPropertyOf(p.clone(), p.clone()))?;
    }
    let classes = &lower[kb.initial.len()..];
    for (i, &row) in classes.iter().enumerate() {
        step(s)?;
        for j in row.iter() {
            step(s)?;
            if j == 0 {
                continue;
            }
            let a = if i == j {
                s.grow(name(i).as_str().len())?;
                K::Declaration(Entity::Class(name(i).clone()))
            } else {
                s.grow(name(i).as_str().len() + name(j).as_str().len())?;
                K::SubClassOf(name(i).clone().into(), name(j).clone().into())
            };
            s.push(&mut rows, a)?;
        }
    }
    for (&individual, &x) in &kb.names {
        step(s)?;
        let mut covered = Bits::default();
        // One assertion per maximal equivalent group suffices. A class
        // covered by a strictly narrower type needs no separate assertion.
        for c in lower[x].iter() {
            step(s)?;
            for d in classes[c].iter() {
                step(s)?;
                if !classes[d].has(c) || d > c {
                    covered.add(d);
                }
            }
        }
        for c in lower[x].iter() {
            step(s)?;
            if !covered.has(c) {
                s.grow(name(c).as_str().len() + individual.as_str().len())?;
                s.push(
                    &mut rows,
                    K::ClassAssertion(
                        name(c).clone().into(),
                        Individual::Named(individual.clone()),
                    ),
                )?;
            }
        }
    }
    Ok(rows)
}

fn checked_projection(rows: &[&K], s: &Scratch<'_>) -> Check<Vec<K>> {
    let mark = s.meter.mark();
    let mut kept = 0;
    let result = (|| {
        let kb = Schema::read(rows, s)?;
        let lower = prove(&kb, s)?;
        let before = s.meter.mark();
        let owned = project(&kb, &lower, s)?;
        kept = s.meter.mark() - before;
        Ok(owned)
    })();
    s.meter.settle(mark, 0, kept);
    result
}

fn attempt(sat: &mut Saturation, rows: &[&K], session: &Session<'_>) -> Check<(Taxonomy, Stats)> {
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held, session.limits)?;
    // Bound this optional attempt even when the caller has no memory limit.
    let accept = |bytes| {
        bytes <= HORN_MEMORY_FLOOR
            && retained
                .checked_add(bytes)
                .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = &Scratch {
        meter: &meter,
        limits: session.limits,
        work: Cell::new(0),
    };
    let owned = checked_projection(rows, s)?;
    let mut refs = Vec::new();
    for ax in &owned {
        step(s)?;
        s.push(&mut refs, ax)?;
    }
    for &ax in rows {
        step(s)?;
        if matches!(
            ax,
            K::Declaration(_)
                | K::SubObjectPropertyOf(..)
                | K::SubDataPropertyOf(..)
                | K::EquivalentObjectProperties(_)
                | K::EquivalentDataProperties(_)
                | K::InverseObjectProperties(..)
                | K::SymmetricObjectProperty(_)
                | K::TransitiveObjectProperty(_)
                | K::ReflexiveObjectProperty(_)
                | K::IrreflexiveObjectProperty(_)
                | K::AsymmetricObjectProperty(_)
                | K::FunctionalObjectProperty(_)
                | K::InverseFunctionalObjectProperty(_)
                | K::DisjointObjectProperties(_)
                | K::FunctionalDataProperty(_)
                | K::DisjointDataProperties(_)
        ) {
            s.push(&mut refs, ax)?;
        }
    }
    s.grow(size_of::<Saturation>() + Interner::EMPTY_INIT_BYTES)?;
    let mut answer = Saturation::new();
    let with = retained
        .saturating_sub(session.held)
        .saturating_add(meter.mark());
    let mut outside = session.outside(rows, with)?;
    let (ok, tax, mut stats) = session
        .exact(&mut answer, &refs, None, with, true)?
        .ok_or(Stop::Decline)?;
    require(ok)?;
    outside.taken = outside.horn + outside.disjunctive;
    stats.outside_el = outside;
    stats.tier = outside.tier();
    stats.memory = stats.memory.saturating_sub(with);
    stats.peak_memory = session.peak.get();
    stats.bounds_certified = true;
    stats.bounds_runs = 1;
    stats.index += start
        .elapsed()
        .saturating_sub(stats.index + stats.saturation + stats.marking + stats.taxonomy);
    answer.query_cache_parent = sat.query_cache_parent.clone();
    answer.distinct_axioms = sat.distinct_axioms;
    answer.incremental_intent = sat.incremental_intent;
    answer.no_counting = sat.no_counting;
    answer.projected = true;
    *sat = answer;
    Ok((tax, stats))
}

pub(in crate::classify) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
) -> Result<Option<(Taxonomy, Stats)>, Error> {
    match attempt(sat, rows, session) {
        Ok(answer) => Ok(Some(answer)),
        Err(Stop::Decline) => Ok(None),
        Err(Stop::Caller(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests;
