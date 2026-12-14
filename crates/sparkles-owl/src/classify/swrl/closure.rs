//! ABox closure on equality classes. Edges use physical property orientation.
//! The two endpoint indexes provide both orientations without cloning rows.

use super::*;
use ObjectPropertyExpression as Role;

fn root(parent: &mut [usize], mut x: usize, s: &Scratch<'_>) -> Result<usize, WorkStop> {
    while parent[x] != x {
        s.tick(1)?;
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    Ok(x)
}

pub(super) fn union(
    parent: &mut [usize],
    a: usize,
    b: usize,
    s: &Scratch<'_>,
) -> Result<bool, WorkStop> {
    let a = root(parent, a, s)?;
    let b = root(parent, b, s)?;
    // Named individuals occupy the first slots. A class with any name must
    // always have a named representative for DL-safe variable bindings.
    parent[a.max(b)] = a.min(b);
    Ok(a != b)
}

fn flatten(parent: &mut [usize], s: &Scratch<'_>) -> Result<(), WorkStop> {
    for i in 0..parent.len() {
        s.tick(1)?;
        parent[i] = root(parent, i, s)?;
    }
    Ok(())
}

type Index = FxHashMap<usize, Vec<usize>>;
type Pair = (usize, usize);

fn orient(p: &Role, a: usize, b: usize) -> Pair {
    match p {
        Role::Property(_) => (a, b),
        Role::InverseOf(_) => (b, a),
    }
}

#[derive(Default)]
pub(super) struct Relation {
    pub(super) edges: Vec<Pair>,
    pub(super) forward: Index,
    pub(super) reverse: Index,
    pairs: FxHashSet<Pair>,
    transitive_len: usize,
}

impl Relation {
    fn index(&self, p: &Role, inverse: bool) -> &Index {
        if matches!(p, Role::InverseOf(_)) ^ inverse {
            &self.reverse
        } else {
            &self.forward
        }
    }

    fn insert(&mut self, edge: Pair, held: &mut Held<'_>, limits: &Limits) -> Result<bool, Error> {
        if self.pairs.contains(&edge) {
            return Ok(false);
        }
        held.insert_set_with(&mut self.pairs, 0, limits, || edge)?;
        held.push(&mut self.edges, edge, limits)?;
        let (a, b) = edge;
        for (index, u, v) in [(&mut self.forward, a, b), (&mut self.reverse, b, a)] {
            if !index.contains_key(&u) {
                held.insert_map_with(index, 0, limits, || (u, Vec::new()))?;
            }
            held.push(index.get_mut(&u).unwrap(), v, limits)?;
        }
        Ok(true)
    }
}

pub(super) struct Objects<'m> {
    roles: FxHashMap<String, Relation>,
    held: Held<'m>,
}

impl<'m> Objects<'m> {
    pub(super) fn new(meter: &'m Meter<'m>) -> Self {
        Self {
            roles: FxHashMap::default(),
            held: Held::new(meter),
        }
    }

    pub(super) fn get(&self, p: &Role) -> Option<&Relation> {
        self.roles.get(p.named().as_str())
    }

    pub(super) fn contains(&self, p: &Role, a: usize, b: usize) -> bool {
        self.get(p)
            .is_some_and(|r| r.pairs.contains(&orient(p, a, b)))
    }

    pub(super) fn targets(&self, p: &Role, a: usize) -> &[usize] {
        self.get(p)
            .and_then(|r| r.index(p, false).get(&a))
            .map_or(&[], Vec::as_slice)
    }

    fn insert(&mut self, name: &str, edge: Pair, limits: &Limits) -> Result<bool, Error> {
        if !self.roles.contains_key(name) {
            self.held
                .insert_map_with(&mut self.roles, name.len(), limits, || {
                    (name.to_owned(), Relation::default())
                })?;
        }
        self.roles
            .get_mut(name)
            .unwrap()
            .insert(edge, &mut self.held, limits)
    }

    // Finish the pass on a stable quotient. A newly merged pair can enable
    // another functional match, a path, or a chain at either endpoint.
    fn rekey(&mut self, parent: &mut [usize], s: &Scratch<'m>) -> Result<(), WorkStop> {
        flatten(parent, s)?;
        let mut next = Self::new(s.meter);
        for (name, relation) in &self.roles {
            s.tick(1)?;
            for &(a, b) in &relation.edges {
                s.tick(1)?;
                next.insert(name, (parent[a], parent[b]), s.limits)?;
            }
        }
        *self = next;
        Ok(())
    }

    fn merge(
        &self,
        p: &Role,
        inverse: bool,
        parent: &mut [usize],
        s: &Scratch<'_>,
    ) -> Result<bool, WorkStop> {
        let mut merged = false;
        if let Some(relation) = self.get(p) {
            for values in relation.index(p, inverse).values() {
                s.tick(1)?;
                for &other in &values[1..] {
                    s.tick(1)?;
                    merged |= union(parent, values[0], other, s)?;
                }
            }
        }
        Ok(merged)
    }

    // Walk only matching endpoints. A generation marks visited vertices for
    // one source (transitivity) or one source and depth (fixed-length chain).
    // The source is initially unmarked so only positive paths derive loops.
    fn paths(
        &mut self,
        first: &Role,
        rest: &[Role],
        head: &Role,
        transitive: bool,
        s: &Scratch<'_>,
    ) -> Result<bool, WorkStop> {
        let Some(relation) = self.get(first) else {
            return Ok(false);
        };
        if transitive && relation.transitive_len == relation.edges.len() {
            return Ok(false);
        }
        let mut held = Held::new(s.meter);
        let mut pending = Vec::new();
        let mut frontier = Vec::new();
        let mut next = Vec::new();
        let mut seen = FxHashMap::default();
        let mut generation = 0usize;
        let starts = relation.index(first, false);
        for (&source, initial) in starts {
            s.tick(1)?;
            frontier.clear();
            for &v in initial {
                s.tick(1)?;
                held.push(&mut frontier, v, s.limits)?;
            }
            if transitive {
                generation += 1;
                for &v in &frontier {
                    s.tick(1)?;
                    mark(&mut seen, v, generation, &mut held, s.limits)?;
                }
                let mut pos = 0;
                while pos < frontier.len() {
                    s.tick(1)?;
                    if let Some(neighbours) = starts.get(&frontier[pos]) {
                        for &v in neighbours {
                            s.tick(1)?;
                            if mark(&mut seen, v, generation, &mut held, s.limits)? {
                                held.push(&mut frontier, v, s.limits)?;
                            }
                        }
                    }
                    pos += 1;
                }
            } else {
                for step in rest {
                    s.tick(1)?;
                    if frontier.is_empty() {
                        break;
                    }
                    generation += 1;
                    next.clear();
                    for &u in &frontier {
                        s.tick(1)?;
                        for &v in self.targets(step, u) {
                            s.tick(1)?;
                            if mark(&mut seen, v, generation, &mut held, s.limits)? {
                                held.push(&mut next, v, s.limits)?;
                            }
                        }
                    }
                    std::mem::swap(&mut frontier, &mut next);
                }
            }
            // Delay writes until all sources have read the same adjacency,
            // including when the head also occurs in the body.
            for &v in &frontier {
                s.tick(1)?;
                if !self.contains(head, source, v) {
                    held.push(&mut pending, orient(head, source, v), s.limits)?;
                }
            }
        }
        let changed = !pending.is_empty();
        let name = head.named().as_str();
        for edge in pending {
            s.tick(1)?;
            self.insert(name, edge, s.limits)?;
        }
        if transitive {
            let r = self.roles.get_mut(name).unwrap();
            r.transitive_len = r.edges.len();
        }
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn close(
        &mut self,
        parent: &mut [usize],
        raw: &[(Role, usize, usize)],
        sub: &[(Role, Role)],
        transitive: &[Role],
        chains: &[(Vec<Role>, Role)],
        functional: &[Role],
        inverse_functional: &[Role],
        s: &Scratch<'m>,
    ) -> Result<(), WorkStop> {
        flatten(parent, s)?;
        for (p, a, b) in raw {
            s.tick(1)?;
            self.insert(
                p.named().as_str(),
                orient(p, parent[*a], parent[*b]),
                s.limits,
            )?;
        }
        loop {
            s.tick(1)?;
            let mut changed = false;
            for (from, to) in sub {
                s.tick(1)?;
                let len = self.get(from).map_or(0, |r| r.edges.len());
                for i in 0..len {
                    s.tick(1)?;
                    let (a, b) = self.get(from).unwrap().edges[i];
                    let (a, b) = orient(from, a, b);
                    changed |= self.insert(to.named().as_str(), orient(to, a, b), s.limits)?;
                }
            }
            let mut merged = false;
            for (roles, inverse) in [(functional, false), (inverse_functional, true)] {
                for p in roles {
                    s.tick(1)?;
                    merged |= self.merge(p, inverse, parent, s)?;
                }
            }
            if merged {
                self.rekey(parent, s)?;
                continue;
            }
            for p in transitive {
                s.tick(1)?;
                changed |= self.paths(p, &[], p, true, s)?;
            }
            for (body, head) in chains {
                s.tick(1)?;
                if let Some((first, rest)) = body.split_first() {
                    changed |= self.paths(first, rest, head, false, s)?;
                }
            }
            if !changed {
                return Ok(());
            }
        }
    }
}

fn mark(
    seen: &mut FxHashMap<usize, usize>,
    v: usize,
    generation: usize,
    held: &mut Held<'_>,
    limits: &Limits,
) -> Result<bool, Error> {
    if let Some(last) = seen.get_mut(&v) {
        Ok(std::mem::replace(last, generation) != generation)
    } else {
        held.insert_map_with(seen, 0, limits, || (v, generation))?;
        Ok(true)
    }
}

// Keep lexical variants for built-ins. Matching a bound literal uses OWL
// value equality, which differs from numeric promotion in comparisons.
pub(super) type Data = FxHashMap<String, Vec<(usize, Literal)>>;

pub(super) fn data(
    raw: &[(String, usize, Literal)],
    sub: &[(String, String)],
    parent: &[usize],
    named: usize,
    kept: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Data, WorkStop> {
    let mut held = Held::new(s.meter);
    let mut supers = FxHashMap::default();
    for (a, b) in sub {
        s.tick(1)?;
        if !supers.contains_key(a) {
            held.insert_map_with(&mut supers, 0, s.limits, || (a, Vec::new()))?;
        }
        held.push(supers.get_mut(a).unwrap(), b, s.limits)?;
    }
    let mut result = Data::default();
    let mut seen = FxHashSet::default();
    let mut pending = Vec::new();
    for (p, a, lit) in raw {
        s.tick(1)?;
        let rep = parent[*a];
        if rep >= named {
            continue;
        }
        held.push(&mut pending, p, s.limits)?;
        while let Some(dp) = pending.pop() {
            s.tick(1)?;
            let key = (dp, rep, lit);
            if seen.contains(&key) {
                continue;
            }
            held.insert_set_with(&mut seen, 0, s.limits, || key)?;
            if !result.contains_key(dp) {
                kept.insert_map_with(&mut result, dp.len(), s.limits, || (dp.clone(), Vec::new()))?;
            }
            kept.push_with(
                result.get_mut(dp).unwrap(),
                literal_payload(lit),
                s.limits,
                || (rep, lit.clone()),
            )?;
            if let Some(roles) = supers.get(dp) {
                for &sup in roles {
                    s.tick(1)?;
                    held.push(&mut pending, sup, s.limits)?;
                }
            }
        }
    }
    for edges in result.values_mut() {
        s.tick(1)?;
        dl_rules::sort_polled(edges, &mut |n| s.tick(n))?;
    }
    Ok(result)
}
