//! Compile only rows for which the model pass checks the entire semantics.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Test {
    Min(usize, usize),
    ExactOne(usize),
    MaxOne(usize),
    All(usize),
    Value(usize),
    Loop,
}
#[derive(Clone, Copy)]
pub(super) struct Rule {
    pub class: usize,
    pub guard: usize,
    pub role: usize,
    pub test: Test,
}

#[derive(Default)]
pub(super) struct Role {
    pub sup: Vec<usize>,
    pub chains: Vec<(usize, usize)>,
    pub domain: Bits,
    pub functional: bool,
    pub irreflexive: bool,
    pub disjoint: Vec<usize>,
    observed: bool,
    transitive: bool,
}

#[derive(Default)]
struct Data {
    sup: Vec<usize>,
    domain: Bits,
    functional: bool,
    disjoint: Vec<usize>,
    key: bool,
}

#[derive(Default)]
pub(super) struct Schema<'a> {
    pub classes: Vec<&'a Class>,
    pub above: Vec<Bits>,
    pub apart: Vec<Bits>,
    pub covers: Vec<(usize, Bits)>,
    pub complements: Vec<(usize, usize)>,
    pub palette: Option<usize>,
    pub members: Vec<usize>,
    pub rules: Vec<Rule>,
    pub roles: Vec<Role>,
    pub reflexive: Vec<usize>,
    pub names: FxHashMap<&'a NamedIndividual, usize>,
    pub initial: Vec<Bits>,
    pub edges: Vec<(usize, usize, usize)>,
    pub negative: Vec<(usize, usize, usize)>,
    pub different: FxHashSet<(usize, usize)>,
    pub(super) properties: FxHashMap<&'a ObjectProperty, usize>,
    data: Vec<Data>,
    pub(super) data_properties: FxHashMap<&'a DataProperty, usize>,
    aliases: FxHashMap<&'a NamedIndividual, &'a NamedIndividual>,
}

fn named(i: &Individual) -> Check<&NamedIndividual> {
    if let Individual::Named(n) = i {
        Ok(n)
    } else {
        Err(Stop::Decline)
    }
}

impl<'a> Schema<'a> {
    fn individual(&mut self, n: &'a NamedIndividual, s: &Scratch<'_>) -> Check<usize> {
        if let Some(&id) = self.names.get(n) {
            return Ok(id);
        }
        let root = self.aliases.get(n).copied().unwrap_or(n);
        let id = if let Some(&id) = self.names.get(root) {
            id
        } else {
            let id = self.initial.len();
            s.push(&mut self.initial, Bits::default())?;
            s.hash_map_insert(&mut self.names, root, id)?;
            id
        };
        if n != root {
            s.hash_map_insert(&mut self.names, n, id)?;
        }
        Ok(id)
    }

    fn class(&mut self, c: &'a Class, s: &Scratch<'_>) -> Check<usize> {
        if c.as_str() == vocab::OWL_THING {
            return Ok(0);
        }
        require(c.as_str() != vocab::OWL_NOTHING && !c.as_str().starts_with(dl_reduce::PREFIX))?;
        for (i, &known) in self.classes.iter().enumerate() {
            step(s)?;
            if known == c {
                return Ok(i + 1);
            }
        }
        let id = self.classes.len() + 1;
        require(id < 256)?;
        s.push(&mut self.classes, c)?;
        s.push(&mut self.above, Bits::default())?;
        s.push(&mut self.apart, Bits::default())?;
        self.above[id].add(id);
        Ok(id)
    }

    fn atom(&mut self, c: &'a C, s: &Scratch<'_>) -> Check<usize> {
        self.class(c.as_class().ok_or(Stop::Decline)?, s)
    }

    fn role(&mut self, p: &'a ObjectPropertyExpression, s: &Scratch<'_>) -> Check<usize> {
        Ok(self.object_role(p.named(), s)?
            ^ usize::from(matches!(p, ObjectPropertyExpression::InverseOf(_))))
    }

    fn object_role(&mut self, name: &'a ObjectProperty, s: &Scratch<'_>) -> Check<usize> {
        require(!matches!(
            name.as_str(),
            vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
        ))?;
        let id = if let Some(&r) = self.properties.get(name) {
            r
        } else {
            let r = self.roles.len();
            s.push(&mut self.roles, Role::default())?;
            s.push(&mut self.roles, Role::default())?;
            s.hash_map_insert(&mut self.properties, name, r)?;
            r
        };
        Ok(id)
    }

    fn data_role(&mut self, p: &'a DataProperty, s: &Scratch<'_>) -> Check<usize> {
        require(!matches!(
            p.as_str(),
            vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
        ))?;
        if let Some(&id) = self.data_properties.get(p) {
            return Ok(id);
        }
        let id = self.data.len();
        s.hash_map_insert(&mut self.data_properties, p, id)?;
        s.push(&mut self.data, Data::default())?;
        Ok(id)
    }

    fn disjoint(&mut self, cs: &'a Multiset<C>, s: &Scratch<'_>) -> Check<Bits> {
        let mut set = Bits::default();
        for c in cs.iter() {
            step(s)?;
            let id = self.atom(c, s)?;
            require(!set.has(id))?;
            set.add(id);
        }
        for i in set.iter() {
            step(s)?;
            let mut others = set;
            others.0[i / 64] &= !(1 << (i % 64));
            self.apart[i].include(others);
        }
        Ok(set)
    }

    fn union(&mut self, cs: &'a BTreeSet<C>, s: &Scratch<'_>) -> Check<Bits> {
        let mut set = Bits::default();
        for c in cs {
            step(s)?;
            set.add(self.atom(c, s)?);
        }
        Ok(set)
    }

    fn define(&mut self, class: usize, e: &'a C, s: &Scratch<'_>) -> Check<()> {
        match e {
            C::Class(c) => {
                let other = self.class(c, s)?;
                self.above[other].add(class);
                self.above[class].add(other);
            }
            C::ObjectUnionOf(cs) => {
                let set = self.union(cs, s)?;
                s.push(&mut self.covers, (class, set))?;
            }
            C::ObjectComplementOf(c) => {
                let other = self.atom(c, s)?;
                self.apart[class].add(other);
                self.apart[other].add(class);
                s.push(&mut self.complements, (class, other))?;
            }
            C::ObjectOneOf(ns) => {
                require(self.palette.replace(class).is_none() && !ns.is_empty())?;
                for n in ns {
                    step(s)?;
                    let id = self.individual(named(n)?, s)?;
                    self.initial[id].add(class);
                    s.push(&mut self.members, id)?;
                }
            }
            _ => {
                let (guard, restriction) = if let C::ObjectIntersectionOf(cs) = e {
                    require(cs.len() == 2)?;
                    let a = cs.first().ok_or(Stop::Decline)?;
                    let b = cs.last().ok_or(Stop::Decline)?;
                    if a.as_class().is_some() {
                        (self.atom(a, s)?, b)
                    } else {
                        (self.atom(b, s)?, a)
                    }
                } else {
                    (0, e)
                };
                let (p, test) = match restriction {
                    C::ObjectSomeValuesFrom(p, c) => (p, Test::Min(1, self.atom(c, s)?)),
                    C::ObjectMinCardinality(n, p, Some(c)) if (1..=16).contains(n) => {
                        (p, Test::Min(*n as usize, self.atom(c, s)?))
                    }
                    C::ObjectExactCardinality(1, p, Some(c)) => {
                        (p, Test::ExactOne(self.atom(c, s)?))
                    }
                    C::ObjectMaxCardinality(1, p, Some(c)) => (p, Test::MaxOne(self.atom(c, s)?)),
                    C::ObjectAllValuesFrom(p, c) => (p, Test::All(self.atom(c, s)?)),
                    C::ObjectHasSelf(p) => (p, Test::Loop),
                    C::ObjectHasValue(p, i) => (p, Test::Value(self.individual(named(i)?, s)?)),
                    _ => return Err(Stop::Decline),
                };
                let role = self.role(p, s)?;
                self.roles[role].observed = true;
                self.above[class].add(guard);
                s.push(
                    &mut self.rules,
                    Rule {
                        class,
                        guard,
                        role,
                        test,
                    },
                )?;
            }
        }
        Ok(())
    }
    fn chain(&mut self, p: usize, q: usize, r: usize, s: &Scratch<'_>) -> Check<()> {
        s.push(&mut self.roles[p].chains, (q, r))?;
        s.push(&mut self.roles[q ^ 1].chains, (p ^ 1, r ^ 1))?;
        Ok(())
    }

    pub(super) fn read(rows: &[&'a K], s: &Scratch<'_>) -> Check<Self> {
        let mut kb = Self::default();
        s.push(&mut kb.above, Bits::default())?;
        s.push(&mut kb.apart, Bits::default())?;
        kb.above[0].add(0);
        // Handle disjoint groups of synonyms before numbering any individual.
        for &ax in rows {
            step(s)?;
            if let K::SameIndividual(ns) = ax {
                let root = named(ns.first().ok_or(Stop::Decline)?)?;
                for n in ns {
                    step(s)?;
                    let n = named(n)?;
                    require(!kb.aliases.contains_key(n))?;
                    s.hash_map_insert(&mut kb.aliases, n, root)?;
                }
            }
        }
        // Give the finite nominal core a prefix for independent class probes.
        for &ax in rows {
            step(s)?;
            if let K::EquivalentClasses(cs) = ax
                && cs.len() == 2
            {
                for c in cs {
                    if let C::ObjectOneOf(ns) = c {
                        for i in ns {
                            step(s)?;
                            kb.individual(named(i)?, s)?;
                        }
                    }
                }
            }
        }
        let mut ranges = Vec::new();
        let mut values = Vec::new();
        for &ax in rows {
            step(s)?;
            match ax {
                K::Declaration(Entity::NamedIndividual(n)) => {
                    kb.individual(n, s)?;
                }
                K::Declaration(Entity::Class(c)) => {
                    kb.class(c, s)?;
                }
                K::Declaration(Entity::ObjectProperty(p))
                    if !matches!(
                        p.as_str(),
                        vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
                    ) =>
                {
                    kb.object_role(p, s)?;
                }
                K::Declaration(Entity::DataProperty(p))
                    if !matches!(
                        p.as_str(),
                        vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
                    ) =>
                {
                    kb.data_role(p, s)?;
                }
                K::Declaration(_) => (),
                // An alias may occur nowhere else. Give every spelling a
                // realization row, including groups without other facts.
                K::SameIndividual(ns) => {
                    for n in ns {
                        step(s)?;
                        kb.individual(named(n)?, s)?;
                    }
                }
                K::ClassAssertion(c, i) => {
                    let x = kb.individual(named(i)?, s)?;
                    let a = kb.atom(c, s)?;
                    kb.initial[x].add(a);
                }
                K::SubClassOf(a, b) => {
                    let (a, b) = (kb.atom(a, s)?, kb.atom(b, s)?);
                    kb.above[a].add(b);
                }
                K::EquivalentClasses(cs) if cs.len() == 2 => {
                    let a = cs.first().ok_or(Stop::Decline)?;
                    let b = cs.last().ok_or(Stop::Decline)?;
                    let (name, expr) = if a.as_class().is_some() {
                        (a, b)
                    } else {
                        (b, a)
                    };
                    let id = kb.atom(name, s)?;
                    kb.define(id, expr, s)?;
                }
                K::DisjointClasses(cs) => {
                    kb.disjoint(cs, s)?;
                }
                K::DisjointUnion(c, cs) => {
                    let class = kb.class(c, s)?;
                    let set = kb.disjoint(cs, s)?;
                    s.push(&mut kb.covers, (class, set))?;
                }
                K::DifferentIndividuals(ns) => {
                    for (j, i) in ns.iter().enumerate() {
                        step(s)?;
                        let x = kb.individual(named(i)?, s)?;
                        for n in ns.iter().take(j) {
                            step(s)?;
                            let y = kb.individual(named(n)?, s)?;
                            require(x != y)?;
                            s.hash_set_insert(&mut kb.different, (x.min(y), x.max(y)))?;
                        }
                    }
                }
                K::ObjectPropertyAssertion(p, a, b)
                | K::NegativeObjectPropertyAssertion(p, a, b) => {
                    let r = kb.role(p, s)?;
                    let x = kb.individual(named(a)?, s)?;
                    let y = kb.individual(named(b)?, s)?;
                    if matches!(ax, K::NegativeObjectPropertyAssertion(..)) {
                        kb.roles[r].observed = true;
                        s.push(&mut kb.negative, (x, r, y))?;
                    } else {
                        s.push(&mut kb.edges, (x, r, y))?;
                    }
                }
                K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                    let r = kb.role(p, s)? ^ usize::from(matches!(ax, K::ObjectPropertyRange(..)));
                    if let C::ObjectUnionOf(cs) = c {
                        let set = kb.union(cs, s)?;
                        s.push(&mut ranges, (r, set))?;
                    } else {
                        let id = kb.atom(c, s)?;
                        kb.roles[r].domain.add(id);
                    }
                }
                K::SubObjectPropertyOf(_, p)
                    if p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY => {}
                K::SubObjectPropertyOf(sub, p) => {
                    let r = kb.role(p, s)?;
                    match sub {
                        SubObjectPropertyExpression::Expression(q) => {
                            let q = kb.role(q, s)?;
                            s.push(&mut kb.roles[q].sup, r)?;
                        }
                        SubObjectPropertyExpression::Chain(ps) if ps.len() == 2 => {
                            let (a, b) = (kb.role(&ps[0], s)?, kb.role(&ps[1], s)?);
                            kb.chain(a, b, r, s)?;
                        }
                        _ => return Err(Stop::Decline),
                    }
                }
                K::EquivalentObjectProperties(ps) if ps.len() == 2 => {
                    let a = kb.role(ps.first().ok_or(Stop::Decline)?, s)?;
                    let b = kb.role(ps.last().ok_or(Stop::Decline)?, s)?;
                    s.push(&mut kb.roles[a].sup, b)?;
                    s.push(&mut kb.roles[b].sup, a)?;
                }
                K::InverseObjectProperties(p, q) => {
                    let (a, b) = (kb.role(p, s)?, kb.role(q, s)? ^ 1);
                    s.push(&mut kb.roles[a].sup, b)?;
                    s.push(&mut kb.roles[b].sup, a)?;
                }
                K::SymmetricObjectProperty(p) => {
                    let a = kb.role(p, s)?;
                    s.push(&mut kb.roles[a].sup, a ^ 1)?;
                }
                K::TransitiveObjectProperty(p) => {
                    let a = kb.role(p, s)?;
                    kb.roles[a].transitive = true;
                }
                K::FunctionalObjectProperty(p) | K::InverseFunctionalObjectProperty(p) => {
                    let a = kb.role(p, s)?
                        ^ usize::from(matches!(ax, K::InverseFunctionalObjectProperty(_)));
                    kb.roles[a].functional = true;
                }
                K::ReflexiveObjectProperty(p) => {
                    let a = kb.role(p, s)?;
                    s.push(&mut kb.reflexive, a)?;
                }
                K::IrreflexiveObjectProperty(p) => {
                    let a = kb.role(p, s)?;
                    kb.roles[a].irreflexive = true;
                }
                K::AsymmetricObjectProperty(p) => {
                    let a = kb.role(p, s)?;
                    s.push(&mut kb.roles[a].disjoint, a ^ 1)?;
                }
                K::DisjointObjectProperties(ps) => {
                    for (j, p) in ps.iter().enumerate() {
                        step(s)?;
                        let a = kb.role(p, s)?;
                        for q in ps.iter().take(j) {
                            step(s)?;
                            let b = kb.role(q, s)?;
                            s.push(&mut kb.roles[a].disjoint, b)?;
                        }
                    }
                }
                K::DataPropertyAssertion(p, i, l) if l.datatype() == vocab::XSD_STRING => {
                    let a = kb.data_role(p, s)?;
                    let x = kb.individual(named(i)?, s)?;
                    s.push(&mut values, (x, a, l.value()))?;
                }
                K::DataPropertyDomain(p, c) => {
                    let a = kb.data_role(p, s)?;
                    let id = kb.atom(c, s)?;
                    kb.data[a].domain.add(id);
                }
                K::DataPropertyRange(p, DataRange::Datatype(d))
                    if d.as_str() == vocab::RDFS_LITERAL =>
                {
                    kb.data_role(p, s)?;
                }
                K::SubDataPropertyOf(_, p) if p.as_str() == vocab::OWL_TOP_DATA_PROPERTY => (),
                K::SubDataPropertyOf(p, q) => {
                    let (a, b) = (kb.data_role(p, s)?, kb.data_role(q, s)?);
                    s.push(&mut kb.data[a].sup, b)?;
                }
                K::EquivalentDataProperties(ps) if ps.len() == 2 => {
                    let a = kb.data_role(ps.first().ok_or(Stop::Decline)?, s)?;
                    let b = kb.data_role(ps.last().ok_or(Stop::Decline)?, s)?;
                    s.push(&mut kb.data[a].sup, b)?;
                    s.push(&mut kb.data[b].sup, a)?;
                }
                K::FunctionalDataProperty(p) => {
                    let a = kb.data_role(p, s)?;
                    kb.data[a].functional = true;
                }
                K::DisjointDataProperties(ps) => {
                    for (j, p) in ps.iter().enumerate() {
                        step(s)?;
                        let a = kb.data_role(p, s)?;
                        for q in ps.iter().take(j) {
                            step(s)?;
                            let b = kb.data_role(q, s)?;
                            s.push(&mut kb.data[a].disjoint, b)?;
                            s.push(&mut kb.data[b].disjoint, a)?;
                        }
                    }
                }
                K::HasKey(c, op, dp) if op.is_empty() && dp.len() == 1 => {
                    kb.atom(c, s)?;
                    let a = kb.data_role(dp.first().ok_or(Stop::Decline)?, s)?;
                    kb.data[a].key = true;
                }
                _ => return Err(Stop::Decline),
            }
        }
        require(kb.palette.is_some())?;
        for &(c, set) in &kb.covers {
            step(s)?;
            for a in set.iter() {
                step(s)?;
                kb.above[a].add(c);
            }
        }
        let range_bytes = vec_bytes(&ranges);
        for (r, set) in ranges {
            step(s)?;
            let mut found = false;
            for &(c, cover) in &kb.covers {
                step(s)?;
                if set == cover {
                    kb.roles[r].domain.add(c);
                    found = true;
                    break;
                }
            }
            require(found)?;
        }
        s.meter.free(range_bytes);
        // A symmetric transitive role used only for assertions and domain/range
        // can be closed implicitly. Completing the connected components changes
        // neither endpoint set. All other transitive roles use explicit joins.
        for r in 0..kb.roles.len() {
            step(s)?;
            if !kb.roles[r].transitive {
                continue;
            }
            let mut implicit = true;
            for a in [r, r ^ 1] {
                let p = &kb.roles[a];
                implicit &= !p.observed
                    && !p.functional
                    && !p.irreflexive
                    && p.disjoint.is_empty()
                    && p.chains.is_empty();
                for &b in &p.sup {
                    step(s)?;
                    implicit &= b == a || b == a ^ 1;
                }
            }
            // No disjointness may observe the unmaterialized side.
            for p in &kb.roles {
                step(s)?;
                for &b in &p.disjoint {
                    step(s)?;
                    implicit &= b / 2 != r / 2;
                }
            }
            if !implicit {
                kb.chain(r, r, r, s)?;
            }
        }
        // Data closure only updates inline domain bits in the existing labels.
        let mark = s.meter.mark();
        let bytes = vec_bytes(&values);
        let result = kb.close_data(values, s);
        s.meter.settle(mark, bytes, 0);
        result?;
        kb.close_classes(s)?;
        Ok(kb)
    }

    // Data roles have no generating occurrences. Interpret them by exactly
    // these string pairs. Global injectivity suffices for every admitted key.
    fn close_data(&mut self, mut values: Vec<(usize, usize, &str)>, s: &Scratch<'_>) -> Check<()> {
        let mut seen = FxHashSet::default();
        let mut keys = FxHashMap::default();
        let mut functional = FxHashMap::default();
        let mut i = 0;
        while i < values.len() {
            step(s)?;
            let (x, r, l) = values[i];
            i += 1;
            if !s.hash_set_insert(&mut seen, (x, r, l))? {
                continue;
            }
            let d = &self.data[r];
            if d.functional {
                require(!functional.contains_key(&(x, r)))?;
                s.hash_map_insert(&mut functional, (x, r), l)?;
            }
            if d.key {
                require(!keys.contains_key(&(r, l)))?;
                s.hash_map_insert(&mut keys, (r, l), x)?;
            }
            for &q in &d.disjoint {
                step(s)?;
                require(!seen.contains(&(x, q, l)))?;
            }
            for &q in &d.sup {
                step(s)?;
                s.push(&mut values, (x, q, l))?;
            }
            self.initial[x].include(d.domain);
        }
        Ok(())
    }

    fn close_classes(&mut self, s: &Scratch<'_>) -> Check<()> {
        for row in &mut self.above {
            step(s)?;
            row.add(0);
        }
        for k in 0..self.above.len() {
            let sup = self.above[k];
            for row in &mut self.above {
                step(s)?;
                if row.has(k) {
                    row.include(sup);
                }
            }
        }
        for &(a, b) in &self.complements {
            step(s)?;
            let common = self.above[a].common(self.above[b]);
            for row in &mut self.above {
                step(s)?;
                row.include(common);
            }
        }
        Ok(())
    }
}
