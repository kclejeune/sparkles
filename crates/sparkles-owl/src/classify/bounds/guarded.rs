//! A guarded upper bound, for an ontology whose named individuals take different
//! disjuncts of one axiom.
//!
//! An upper bound of [`super`] picks one disjunct of each axiom for every element. A
//! union `Person ⊑ Male ⊔ Female` beside one asserted `Male` and one asserted `Female`
//! under a disjointness then has no consistent pick. The bound of this module applies a
//! pick only to the elements that are not known to satisfy the axiom already.
//!
//! *Clauses.* Each axiom that is not Horn is read as clauses `⊓left ⊑ ⊔right`, whose
//! conjunction entails it. A conjunction on the right gives one clause for each
//! conjunct, a complement, a universal restriction or an at-most restriction on the left
//! moves to the right as its negation, and a universal restriction on the right whose
//! filler holds a disjunction moves to the left as the existential restriction over the
//! inverse property, so that the disjunction is stated of the element it is about. A
//! clause that is Horn is kept as it is.
//!
//! *Witnesses.* A right side that is not Horn gets a fresh class `W` and the axioms
//! `D' ⊑ W` for each of its disjuncts `D`, where `D'` is a Horn expression below `D`. `W`
//! occurs nowhere else, so an interpretation can take it as the union of those `D'`, and
//! an element of `W` then satisfies every clause with that right side. The lower bound
//! with these axioms and the Horn clauses, `L⁺`, is classified once. A named individual
//! with the type `W`, and a named class with `W` above it, is *exempt* from the clauses
//! of that right side.
//!
//! *The bound.* `U` holds every Horn axiom of the ontology, the last lower bound, the
//! witness axioms and the Horn clauses, which are the axioms of `L⁺`. For each clause that is not Horn it holds
//! `⊓left ⊓ G ⊑ D`, for one disjunct `D` picked as an upper bound picks, with a fresh
//! guard class `G` of the right side. A profile class `P_k` stands for a set of right
//! sides that an element is exempt from and is below the guard of every other right
//! side. Each named individual is asserted in the profile of its exemptions, and an
//! individual without a name in the profile of no exemption. Each named class `X` has a
//! probe `X° ⊑ X ⊓ P_k` for the profile of its exemptions. Every restriction that makes
//! an element, an existential or an at-least restriction in a positive position, has its
//! filler replaced by the filler's probe, or by the filler beside a profile. An axiom
//! with a universal or an at-most restriction in a negative position is read as its
//! clauses first, and the bound declines when one remains.
//!
//! *Hints.* A right side that is one enumeration of data values gets a class `H` above
//! `∃P.{v}` for each value `v`. An element with the hint takes the pick of that value in
//! place of the bound's pick, under a guard of its own. A hint chooses among
//! strengthenings and proves nothing.
//!
//! *Guarded restrictions.* A second kind of bound also guards each clause `⊓left ⊑ ∃R.F`
//! of a Horn axiom whose filler is a class or a conjunction of classes. Its witness is
//! `∃R.F`, and `L⁺` leaves these clauses out, so an individual with a known successor in
//! `F` is exempt and makes no other. Without the guard, the successor that the
//! restriction makes takes a pick, and a functional property merges it with a named
//! successor that took another.
//!
//! *Why it is an upper bound.* Let `M` be a model of `U`. Choose a witness for each
//! existential and at-least restriction in a positive position at each element, and let
//! `M*` be the part of `M` that the individuals, and a given element of a probe or of
//! the profile of no exemption, reach through chosen witnesses. `U` has no
//! universal or at-most restriction in a negative position, so an expression in a
//! positive position holds in `M*` wherever it holds in `M`, an expression in a negative
//! position holds in `M` wherever it holds in `M*`, and `M*` is a model of `U`. Take each
//! witness class in `M*` as the union of its `D'`, which keeps `M*` a model of `U`. Every
//! element of `M*` is an individual, a chosen witness or the given element, so for each
//! right side it is in the guard, where the guarded axiom gives the clause, or it is
//! exempt. `U` holds `L⁺`, so an exempt element is in the witness class and satisfies
//! the clause. `M*` is therefore a model of the ontology. So a consistent `U` in which
//! the profile of no exemption is satisfiable proves the ontology consistent, every
//! named type of an individual in the ontology is one in `U`, and every named class
//! above `X` in the ontology is above the probe `X°` in `U`.
use super::*;
use std::collections::BTreeMap;

/// The prefix of the classes that the bound makes up.
pub(super) const OURS: &str = "urn:sparkles:bounds:";
/// The most steps and copied operands of one axiom's reading as clauses.
const SPLIT_WORK: usize = 4096;
/// The most members of a disjointness that is read as its pairs.
const PAIRS: usize = 8;
/// The most values of an enumeration of data values that get a hint each.
const HINTS: usize = 64;
/// The most axioms that place the profiles below the guards.
const PROFILE_AXIOMS: usize = 1 << 20;

pub(super) fn ours(iri: &str) -> bool {
    iri.starts_with(OURS)
}

fn witness(c: usize) -> Class {
    Class::new(format!("{OURS}w{c}"))
}

fn guard(c: usize) -> Class {
    Class::new(format!("{OURS}g{c}"))
}

/// The guard of a right side for one pick that a hint names.
fn guard_of(c: usize, pick: u32) -> Class {
    Class::new(format!("{OURS}g{c}.{pick}"))
}

fn hint(h: usize) -> Class {
    Class::new(format!("{OURS}h{h}"))
}

fn profile(k: u32) -> Class {
    Class::new(format!("{OURS}p{k}"))
}

fn all() -> Class {
    Class::new(format!("{OURS}all"))
}

/// The probe of a named class, and of `owl:Thing` the profile of no exemption.
pub(super) fn probe(c: &str) -> String {
    if c == crate::vocab::OWL_THING {
        format!("{OURS}p0")
    } else {
        format!("{OURS}c:{c}")
    }
}

fn and(cs: Vec<C>) -> C {
    let mut set: BTreeSet<C> = cs.into_iter().collect();
    match set.len() {
        0 => thing(),
        1 => set.pop_first().unwrap_or_else(thing),
        _ => C::ObjectIntersectionOf(set),
    }
}

fn or(cs: Vec<C>) -> C {
    let mut set: BTreeSet<C> = cs.into_iter().collect();
    match set.len() {
        0 => nothing(),
        1 => set.pop_first().unwrap_or_else(nothing),
        _ => C::ObjectUnionOf(set),
    }
}

fn members(mut cs: Vec<C>) -> Multiset<C> {
    cs.sort();
    Multiset::from_sorted_vec(cs)
}

fn literal() -> DataRange {
    DataRange::Datatype(Datatype::literal())
}

fn plain(p: &ObjectPropertyExpression) -> bool {
    !matches!(
        p.named().as_str(),
        crate::vocab::OWL_TOP_OBJECT_PROPERTY | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
    )
}

/// Visits the individuals without a name that an assertion is about.
pub(super) fn nameless<'a>(ax: &'a K, f: &mut impl FnMut(&'a Individual)) {
    let mut one = |i: &'a Individual| {
        if matches!(i, Individual::Anonymous(_)) {
            f(i)
        }
    };
    match ax {
        K::ClassAssertion(_, i)
        | K::DataPropertyAssertion(_, i, _)
        | K::NegativeDataPropertyAssertion(_, i, _) => one(i),
        K::ObjectPropertyAssertion(_, a, b) | K::NegativeObjectPropertyAssertion(_, a, b) => {
            one(a);
            one(b);
        }
        K::SameIndividual(is) => is.iter().for_each(one),
        K::DifferentIndividuals(is) => is.iter().for_each(one),
        _ => {}
    }
}

/// A clause `⊓left ⊑ ⊔right` that the bound guards: one that is not Horn, or an
/// existential restriction that the bound applies only where no successor is known.
pub(super) struct Clause {
    left: Vec<C>,
    /// the right side, among [`Clauses::rights`]
    right: u32,
}

impl Clause {
    /// The one named individual that the clause is about, when it stands for an
    /// assertion.
    fn of(&self) -> Option<&NamedIndividual> {
        match self.left.as_slice() {
            [C::ObjectOneOf(is)] if is.len() == 1 => match is.first() {
                Some(Individual::Named(n)) => Some(n),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Whether an expression in a negative position holds a construct that
/// [`Split::clause`] moves to the right.
fn moves(c: &C) -> bool {
    match c {
        C::ObjectComplementOf(_)
        | C::ObjectAllValuesFrom(..)
        | C::ObjectMaxCardinality(..)
        | C::ObjectExactCardinality(..)
        | C::DataAllValuesFrom(..)
        | C::DataMaxCardinality(..)
        | C::DataExactCardinality(..) => true,
        C::ObjectMinCardinality(n, ..) | C::DataMinCardinality(n, ..) => *n != 1,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().any(moves),
        _ => false,
    }
}

/// Whether an expression in a positive position holds a disjunction that a clause can
/// state of the element it is about.
fn splits(c: &C) -> bool {
    match c {
        C::ObjectUnionOf(cs) => cs.len() >= 2 || cs.iter().any(splits),
        C::ObjectOneOf(is) => is.len() >= 2,
        C::ObjectIntersectionOf(cs) => cs.iter().any(splits),
        C::ObjectAllValuesFrom(_, f) => splits(f),
        C::ObjectComplementOf(f) => moves(f),
        _ => false,
    }
}

struct Split<'a> {
    left: usize,
    done: &'a mut Vec<(Vec<C>, Vec<C>)>,
}

impl Split<'_> {
    fn charge(&mut self, n: usize) -> Option<()> {
        self.left = self.left.checked_sub(n)?;
        Some(())
    }

    /// Reads `⊓l ⊑ ⊔r` as clauses, or `None` past the bound.
    fn clause(&mut self, mut l: Vec<C>, mut r: Vec<C>) -> Option<()> {
        loop {
            self.charge(1 + l.len() + r.len())?;
            if l.iter().any(|c| is(c, crate::vocab::OWL_NOTHING))
                || r.iter().any(|c| is(c, crate::vocab::OWL_THING))
            {
                return Some(());
            }
            let at = l.iter().position(|c| {
                is(c, crate::vocab::OWL_THING)
                    || match c {
                        C::ObjectIntersectionOf(_) => true,
                        C::ObjectUnionOf(_) => false,
                        c => moves(c),
                    }
            });
            if let Some(at) = at {
                match l.swap_remove(at) {
                    C::ObjectIntersectionOf(cs) => l.extend(cs),
                    C::ObjectComplementOf(e) => r.push(*e),
                    C::ObjectAllValuesFrom(p, e) => r.push(C::ObjectSomeValuesFrom(
                        p,
                        Box::new(C::ObjectComplementOf(e)),
                    )),
                    C::ObjectMaxCardinality(n, p, f) => {
                        r.push(C::ObjectMinCardinality(n.checked_add(1)?, p, f))
                    }
                    C::ObjectMinCardinality(n, p, f) if n >= 2 => {
                        r.push(C::ObjectMaxCardinality(n - 1, p, f))
                    }
                    C::ObjectExactCardinality(n, p, f) => {
                        l.push(C::ObjectMinCardinality(n, p.clone(), f.clone()));
                        l.push(C::ObjectMaxCardinality(n, p, f));
                    }
                    C::DataAllValuesFrom(ps, range) => r.push(C::DataSomeValuesFrom(
                        ps,
                        DataRange::ComplementOf(Box::new(range)),
                    )),
                    C::DataMaxCardinality(n, p, range) => {
                        r.push(C::DataMinCardinality(n.checked_add(1)?, p, range))
                    }
                    C::DataMinCardinality(n, p, range) if n >= 2 => {
                        r.push(C::DataMaxCardinality(n - 1, p, range))
                    }
                    C::DataExactCardinality(n, p, range) => {
                        l.push(C::DataMinCardinality(n, p.clone(), range.clone()));
                        l.push(C::DataMaxCardinality(n, p, range));
                    }
                    // `owl:Thing` and an at-least restriction of none hold everywhere
                    _ => {}
                }
                continue;
            }
            let at = r.iter().position(|c| {
                is(c, crate::vocab::OWL_NOTHING)
                    || matches!(
                        c,
                        C::ObjectUnionOf(_)
                            | C::ObjectComplementOf(_)
                            | C::ObjectExactCardinality(..)
                            | C::DataExactCardinality(..)
                    )
            });
            if let Some(at) = at {
                match r.swap_remove(at) {
                    C::ObjectUnionOf(cs) => r.extend(cs),
                    C::ObjectComplementOf(e) => l.push(*e),
                    C::ObjectExactCardinality(n, p, f) => r.push(and(vec![
                        C::ObjectMinCardinality(n, p.clone(), f.clone()),
                        C::ObjectMaxCardinality(n, p, f),
                    ])),
                    C::DataExactCardinality(n, p, range) => r.push(and(vec![
                        C::DataMinCardinality(n, p.clone(), range.clone()),
                        C::DataMaxCardinality(n, p, range),
                    ])),
                    // `owl:Nothing` adds nothing to a disjunction
                    _ => {}
                }
                continue;
            }
            // a union on the left with an operand that moves gives a clause for each
            let at = l
                .iter()
                .position(|c| matches!(c, C::ObjectUnionOf(cs) if cs.iter().any(moves)));
            if let Some(at) = at {
                let C::ObjectUnionOf(cs) = l.swap_remove(at) else {
                    return None;
                };
                for c in cs {
                    self.charge(l.len() + r.len())?;
                    let mut with = l.clone();
                    with.push(c);
                    self.clause(with, r.clone())?;
                }
                return Some(());
            }
            if r.len() == 1 {
                match &r[0] {
                    C::ObjectIntersectionOf(_) => {
                        let Some(C::ObjectIntersectionOf(cs)) = r.pop() else {
                            return None;
                        };
                        for c in cs {
                            self.charge(l.len())?;
                            self.clause(l.clone(), vec![c])?;
                        }
                        return Some(());
                    }
                    C::ObjectAllValuesFrom(p, f) if plain(p) && splits(f) => {
                        let Some(C::ObjectAllValuesFrom(p, f)) = r.pop() else {
                            return None;
                        };
                        let from = and(std::mem::take(&mut l));
                        l.push(C::ObjectSomeValuesFrom(p.inverse(), Box::new(from)));
                        r.push(*f);
                        continue;
                    }
                    _ => {}
                }
            }
            break;
        }
        self.done.push((l, r));
        Some(())
    }

    /// The clauses of an axiom, or `None` for an axiom of another form and past the
    /// bound.
    fn axiom(&mut self, ax: &K) -> Option<()> {
        match ax {
            K::SubClassOf(l, r) => self.clause(vec![l.clone()], vec![r.clone()])?,
            K::EquivalentClasses(cs) => {
                let mut prev = cs.iter().next_back()?;
                for c in cs {
                    self.clause(vec![prev.clone()], vec![c.clone()])?;
                    if cs.len() == 2 {
                        self.clause(vec![c.clone()], vec![prev.clone()])?;
                        break;
                    }
                    prev = c;
                }
            }
            K::DisjointClasses(cs) => self.disjoint(cs.as_slice())?,
            K::DisjointUnion(a, cs) => {
                let a = C::Class(a.clone());
                self.clause(vec![a.clone()], cs.iter().cloned().collect())?;
                for c in cs.iter() {
                    self.clause(vec![c.clone()], vec![a.clone()])?;
                }
                self.disjoint(cs.as_slice())?;
            }
            K::ObjectPropertyDomain(p, c) => self.clause(
                vec![C::ObjectSomeValuesFrom(p.clone(), Box::new(thing()))],
                vec![c.clone()],
            )?,
            K::ObjectPropertyRange(p, c) if plain(p) => self.clause(
                vec![C::ObjectSomeValuesFrom(p.inverse(), Box::new(thing()))],
                vec![c.clone()],
            )?,
            K::DataPropertyDomain(p, c) => self.clause(
                vec![C::DataSomeValuesFrom(vec![p.clone()], literal())],
                vec![c.clone()],
            )?,
            K::DataPropertyRange(p, r) => self.clause(
                Vec::new(),
                vec![C::DataAllValuesFrom(vec![p.clone()], r.clone())],
            )?,
            K::ClassAssertion(c, i @ Individual::Named(_)) => self.clause(
                vec![C::ObjectOneOf([i.clone()].into_iter().collect())],
                vec![c.clone()],
            )?,
            _ => return None,
        }
        Some(())
    }

    fn disjoint(&mut self, cs: &[C]) -> Option<()> {
        if cs.len() > PAIRS {
            return None;
        }
        for (i, a) in cs.iter().enumerate() {
            for b in &cs[i + 1..] {
                self.clause(vec![a.clone(), b.clone()], Vec::new())?;
            }
        }
        Some(())
    }
}

/// The axiom of a Horn clause.
fn stated(l: Vec<C>, r: Vec<C>) -> K {
    match l.as_slice() {
        [C::ObjectOneOf(is)] if is.len() == 1 => {
            if let Some(i) = is.first() {
                return K::ClassAssertion(or(r), i.clone());
            }
        }
        [C::ObjectSomeValuesFrom(p, f)] if is(f, crate::vocab::OWL_THING) => {
            return match p {
                ObjectPropertyExpression::Property(_) => K::ObjectPropertyDomain(p.clone(), or(r)),
                ObjectPropertyExpression::InverseOf(_) => {
                    K::ObjectPropertyRange(p.inverse(), or(r))
                }
            };
        }
        _ => {}
    }
    K::SubClassOf(and(l), or(r))
}

/// The axioms that are not Horn, read as clauses, and the existential restrictions that
/// the bound guards.
#[derive(Default)]
pub(super) struct Clauses {
    /// the clauses that are Horn and not guarded
    pub(super) horn: Vec<K>,
    /// the guarded clauses
    open: Vec<Clause>,
    /// the right sides of the guarded clauses, each a sorted list of disjuncts. The
    /// clauses of one right side share its witness and its guard.
    pub(super) rights: Vec<Vec<C>>,
    index: BTreeMap<Vec<C>, u32>,
    /// the hints, each a right side and the pick that an element with the hint takes
    hints: Vec<(u32, u32)>,
    /// the axioms that are not read as clauses, which each bound strengthens as an
    /// upper bound of [`super`] does
    whole: Vec<usize>,
}

impl Clauses {
    fn open(&mut self, left: Vec<C>, mut right: Vec<C>, s: &Scratch<'_>) -> Result<bool, Error> {
        right.sort();
        right.dedup();
        let at = match self.index.get(&right) {
            Some(&at) => at,
            None => {
                if self.rights.len() >= u32::MAX as usize {
                    return Ok(false);
                }
                let bytes: usize = right
                    .iter()
                    .map(|e| size_of::<C>() + dl_reduce::ce_retained_bytes(e))
                    .sum();
                // the right side is held twice, by the list and by the index
                s.grow(2 * (bytes + 4 * size_of::<usize>()))?;
                let at = self.rights.len() as u32;
                s.push(&mut self.rights, right.clone())?;
                self.index.insert(right, at);
                at
            }
        };
        let clause = Clause { left, right: at };
        s.grow(clause_bytes(&clause))?;
        s.push(&mut self.open, clause)?;
        Ok(true)
    }
}

fn horn(k: &K, s: &Scratch<'_>) -> Result<bool, Error> {
    dl::is_horn_polled(k, &mut || poll(s.limits))
}

fn keep(out: &mut Vec<K>, k: K, s: &Scratch<'_>) -> Result<(), Error> {
    s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
    s.push(out, k)
}

fn clause_bytes(c: &Clause) -> usize {
    c.left
        .iter()
        .map(|e| size_of::<C>() + dl_reduce::ce_retained_bytes(e))
        .sum()
}

/// Reads `axioms` as clauses. `None` past the call's bound on rows.
pub(super) fn clauses(axioms: &[&K], s: &Scratch<'_>) -> Result<Option<Clauses>, Error> {
    let mut out = Clauses::default();
    let mut done = Vec::new();
    for (i, &ax) in axioms.iter().enumerate() {
        done.clear();
        let mut split = Split {
            left: SPLIT_WORK,
            done: &mut done,
        };
        let read = split.axiom(ax).is_some();
        if !s.spend(1 + SPLIT_WORK - split.left)? {
            return Ok(None);
        }
        if !read {
            s.push(&mut out.whole, i)?;
            continue;
        }
        for (left, right) in done.drain(..) {
            let k = stated(left.clone(), right.clone());
            if horn(&k, s)? {
                keep(&mut out.horn, k, s)?;
                continue;
            }
            if !out.open(left, right, s)? {
                return Ok(None);
            }
        }
    }
    Ok(Some(out))
}

/// The axioms `D' ⊑ W_c` of each right side, for the Horn expressions `D'` below its
/// disjuncts, and the hints of the right sides that are one enumeration of data
/// values: `∃p.{v} ⊑ H` for each value, so that an element with a value takes the pick
/// of that value.
pub(super) fn witnesses(clauses: &mut Clauses, s: &Scratch<'_>) -> Result<Option<Vec<K>>, Error> {
    let mut out = Vec::new();
    for (c, right) in clauses.rights.iter().enumerate() {
        for d in right {
            let mut rw = Rewrite {
                up: false,
                pick: 0,
                common: None,
                left: EXPR_NODES,
                width: 0,
            };
            let below = rw.expr(d, false);
            if !s.spend(1 + EXPR_NODES - rw.left)? {
                return Ok(None);
            }
            let Some(below) = below else { continue };
            if is(&below, crate::vocab::OWL_NOTHING) {
                continue;
            }
            let k = K::SubClassOf(below, C::Class(witness(c)));
            if horn(&k, s)? {
                keep(&mut out, k, s)?;
            }
        }
        if let [C::DataAllValuesFrom(ps, DataRange::OneOf(values))] = right.as_slice()
            && let [p] = ps.as_slice()
            && (2..=HINTS).contains(&values.len())
        {
            for (j, v) in values.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let h = clauses.hints.len();
                s.push(&mut clauses.hints, (c as u32, j as u32))?;
                keep(
                    &mut out,
                    K::SubClassOf(C::DataHasValue(p.clone(), v.clone()), C::Class(hint(h))),
                    s,
                )?;
            }
        }
    }
    Ok(Some(out))
}

/// The right sides that each named class and individual is exempt from, and the hints
/// it has, as profiles.
pub(super) struct Profiles {
    /// the codes of each profile, sorted: a right side it is exempt from, or the number
    /// of right sides and a hint. The first profile has none.
    sets: Vec<Box<[u32]>>,
    /// the profile of each node of the taxonomy of `L⁺`
    node: Vec<u32>,
    /// the profile of each named individual
    individual: Vec<u32>,
    /// the clauses whose witness holds everywhere
    settled: Vec<bool>,
}

/// Reads the exemptions from the run of `L⁺`: its taxonomy, the rows of its nodes and
/// the types of its individuals as pairs of an individual and a node. `None` past the
/// call's bound on rows.
pub(super) fn profiles(
    tax: &Taxonomy,
    rows: &Closure,
    types: &[u64],
    individuals: usize,
    clauses: &Clauses,
    s: &Scratch<'_>,
) -> Result<Option<Profiles>, Error> {
    let hints = clauses.hints.len();
    let clauses = clauses.rights.len();
    if clauses.saturating_add(hints) >= u32::MAX as usize {
        return Ok(None);
    }
    let nodes = tax.nodes().len();
    // the witnesses at each node, as pairs of a node and a clause
    let mut at: Vec<(u32, u32)> = Vec::new();
    let mut settled = Vec::new();
    s.reserve(&mut settled, clauses)?;
    s.grow(nodes)?;
    let mut holds = vec![false; nodes];
    for c in 0..clauses {
        if !s.spend(1)? {
            return Ok(None);
        }
        let node = tax.node_of(&witness(c)).map(|n| n as u32);
        settled.push(node == Some(rows.top));
        if let Some(n) = node
            && n != rows.top
            && n != rows.bottom
        {
            s.push(&mut at, (n, c as u32))?;
            holds[n as usize] = true;
        }
    }
    for h in 0..hints {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let Some(n) = tax.node_of(&hint(h)).map(|n| n as u32)
            && n != rows.top
            && n != rows.bottom
        {
            s.push(&mut at, (n, (clauses + h) as u32))?;
            holds[n as usize] = true;
        }
    }
    sort(&mut at, s.limits)?;
    let of = |n: u32, out: &mut Vec<u32>| -> Result<(), Error> {
        let from = at.partition_point(|&(m, _)| m < n);
        for &(m, c) in &at[from..] {
            if m != n {
                break;
            }
            s.push(out, c)?;
        }
        Ok(())
    };
    let mut index: BTreeMap<Box<[u32]>, u32> = BTreeMap::new();
    let mut sets: Vec<Box<[u32]>> = Vec::new();
    s.push(&mut sets, Box::default())?;
    index.insert(Box::default(), 0);
    let mut intern =
        |set: &mut Vec<u32>, sets: &mut Vec<Box<[u32]>>| -> Result<Option<u32>, Error> {
            if set.is_empty() {
                return Ok(Some(0));
            }
            sort(set, s.limits)?;
            set.dedup();
            if let Some(&k) = index.get(set.as_slice()) {
                return Ok(Some(k));
            }
            if sets.len() >= u32::MAX as usize {
                return Ok(None);
            }
            // the set is held twice, by the list and by the index
            s.grow(2 * (set.len() * size_of::<u32>() + 4 * size_of::<usize>()))?;
            let k = sets.len() as u32;
            s.push(sets, set.as_slice().into())?;
            index.insert(set.as_slice().into(), k);
            Ok(Some(k))
        };
    let mut set: Vec<u32> = Vec::new();
    let mut node = Vec::new();
    s.reserve(&mut node, nodes)?;
    for x in 0..nodes as u32 {
        set.clear();
        if x != rows.bottom {
            let above = &rows.above[x as usize];
            if !s.spend(1 + above.len())? {
                return Ok(None);
            }
            for &m in std::iter::once(&x).chain(above.iter()) {
                if holds[m as usize] {
                    of(m, &mut set)?;
                }
            }
        }
        let Some(k) = intern(&mut set, &mut sets)? else {
            return Ok(None);
        };
        node.push(k);
    }
    let mut individual = Vec::new();
    s.reserve(&mut individual, individuals)?;
    let mut next = 0;
    for i in 0..individuals as u64 {
        set.clear();
        while let Some(&pair) = types.get(next) {
            if pair >> 32 != i {
                break;
            }
            next += 1;
            if !s.spend(1)? {
                return Ok(None);
            }
            let n = (pair & u32::MAX as u64) as u32;
            if holds[n as usize] {
                of(n, &mut set)?;
            }
        }
        let Some(k) = intern(&mut set, &mut sets)? else {
            return Ok(None);
        };
        individual.push(k);
    }
    Ok(Some(Profiles {
        sets,
        node,
        individual,
        settled,
    }))
}

impl Profiles {
    fn exempt(&self, k: u32, c: usize) -> bool {
        self.settled[c] || self.sets[k as usize].binary_search(&(c as u32)).is_ok()
    }

    /// The pick that the first hint of profile `k` names for right side `c`.
    fn hinted(&self, k: u32, c: usize, clauses: &Clauses) -> Option<u32> {
        let set = &self.sets[k as usize];
        let n = clauses.rights.len() as u32;
        let from = set.partition_point(|&code| code < n);
        set[from..]
            .iter()
            .map(|&code| clauses.hints[(code - n) as usize])
            .find(|&(of, _)| of as usize == c)
            .map(|(_, pick)| pick)
    }
}

/// Whether filling an expression changes it, or `None` for an expression that the bound
/// does not take: one with a universal or an at-most restriction in a negative position.
fn changes(e: &C, pos: bool, left: &mut usize) -> Option<bool> {
    *left = left.checked_sub(1)?;
    Some(match e {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            let mut any = false;
            for c in cs {
                any |= changes(c, pos, left)?;
            }
            any
        }
        C::ObjectComplementOf(c) => changes(c, !pos, left)?,
        C::ObjectSomeValuesFrom(_, f) => changes(f, pos, left)? || pos,
        C::ObjectAllValuesFrom(_, f) => {
            if !pos {
                return None;
            }
            changes(f, pos, left)?
        }
        C::ObjectMinCardinality(n, _, f) => {
            let inner = match f {
                Some(f) => changes(f, pos, left)?,
                None => false,
            };
            inner || (pos && *n >= 1)
        }
        C::ObjectMaxCardinality(_, _, f) => {
            if !pos {
                return None;
            }
            match f {
                Some(f) => changes(f, false, left)?,
                None => false,
            }
        }
        C::ObjectExactCardinality(n, _, f) => {
            if !pos {
                return None;
            }
            let inner = match f {
                Some(f) => changes(f, true, left)? | changes(f, false, left)?,
                None => false,
            };
            inner || *n >= 1
        }
        _ => false,
    })
}

struct Fill<'a> {
    tax: &'a Taxonomy,
    profiles: &'a Profiles,
    bottom: usize,
    left: usize,
}

impl Fill<'_> {
    /// The filler of a restriction that makes an element: the probe of a named class,
    /// and else the filler beside the profile of the most exemptions that one of its
    /// named conjuncts has.
    fn made(&self, f: C) -> C {
        let of = |k: &Class| match self.tax.node_of(k) {
            Some(n) if n != self.bottom => Some(self.profiles.node[n]),
            _ => None,
        };
        match &f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => C::Class(profile(0)),
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING || ours(k.as_str()) => f,
            C::Class(k) => match self.tax.node_of(k) {
                // a class that the lower bound proved empty makes no element
                Some(n) if n == self.bottom => f,
                Some(_) => C::Class(Class::new(probe(k.as_str()))),
                None => and(vec![f, C::Class(profile(0))]),
            },
            C::ObjectIntersectionOf(cs) => {
                let mut best = 0;
                for c in cs {
                    if let C::Class(k) = c
                        && let Some(p) = of(k)
                        && self.profiles.sets[p as usize].len()
                            > self.profiles.sets[best as usize].len()
                    {
                        best = p;
                    }
                }
                and(vec![f, C::Class(profile(best))])
            }
            _ => and(vec![f, C::Class(profile(0))]),
        }
    }

    fn expr(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        Some(match e {
            C::ObjectIntersectionOf(cs) => C::ObjectIntersectionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectComplementOf(c) => C::ObjectComplementOf(Box::new(self.expr(c, !pos)?)),
            C::ObjectSomeValuesFrom(p, f) => {
                let f = self.expr(f, pos)?;
                let f = if pos { self.made(f) } else { f };
                C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
            }
            C::ObjectAllValuesFrom(p, f) => {
                if !pos {
                    return None;
                }
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.expr(f, pos)?))
            }
            C::ObjectMinCardinality(n, p, f) => {
                let f = match f {
                    Some(f) => Some(self.expr(f, pos)?),
                    None => None,
                };
                let f = if pos && *n >= 1 {
                    Some(self.made(f.unwrap_or_else(thing)))
                } else {
                    f
                };
                C::ObjectMinCardinality(*n, p.clone(), f.map(Box::new))
            }
            C::ObjectMaxCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                let f = match f {
                    Some(f) => Some(Box::new(self.expr(f, false)?)),
                    None => None,
                };
                C::ObjectMaxCardinality(*n, p.clone(), f)
            }
            C::ObjectExactCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                let least = self.expr(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), true)?;
                let most = self.expr(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), true)?;
                C::ObjectIntersectionOf([least, most].into_iter().collect())
            }
            other => other.clone(),
        })
    }

    fn sub(&mut self, l: &C, r: &C) -> Option<K> {
        Some(K::SubClassOf(self.expr(l, false)?, self.expr(r, true)?))
    }

    /// The axioms that stand for `ax` in the bound, pushed onto `out`. `Some(false)` for
    /// an axiom that the bound keeps as it is, and `None` for one it does not take.
    fn axiom(&mut self, ax: &K, out: &mut Vec<K>) -> Option<bool> {
        let mut probe = EXPR_NODES;
        let changed = match ax {
            K::SubClassOf(l, r) => changes(l, false, &mut probe)? | changes(r, true, &mut probe)?,
            K::EquivalentClasses(cs) => {
                let mut any = false;
                for c in cs {
                    any |= changes(c, false, &mut probe)? | changes(c, true, &mut probe)?;
                }
                any
            }
            K::DisjointClasses(cs) => {
                let mut any = false;
                for c in cs.iter() {
                    any |= changes(c, false, &mut probe)?;
                }
                any
            }
            K::DisjointUnion(_, cs) => {
                let mut any = false;
                for c in cs.iter() {
                    any |= changes(c, false, &mut probe)? | changes(c, true, &mut probe)?;
                }
                any
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::ClassAssertion(c, _) => changes(c, true, &mut probe)?,
            K::HasKey(c, ..) => changes(c, false, &mut probe)?,
            _ => false,
        };
        if !changed {
            return Some(false);
        }
        match ax {
            K::SubClassOf(l, r) => out.push(self.sub(l, r)?),
            K::EquivalentClasses(cs) => {
                let mut prev = cs.iter().next_back()?;
                for c in cs {
                    out.push(self.sub(prev, c)?);
                    if cs.len() == 2 {
                        out.push(self.sub(c, prev)?);
                        break;
                    }
                    prev = c;
                }
            }
            K::DisjointClasses(cs) => out.push(K::DisjointClasses(members(
                cs.iter()
                    .map(|c| self.expr(c, false))
                    .collect::<Option<Vec<_>>>()?,
            ))),
            K::DisjointUnion(a, cs) => {
                let a = C::Class(a.clone());
                out.push(self.sub(&a, &C::ObjectUnionOf(cs.iter().cloned().collect()))?);
                for c in cs.iter() {
                    out.push(self.sub(c, &a)?);
                }
                out.push(K::DisjointClasses(members(
                    cs.iter()
                        .map(|c| self.expr(c, false))
                        .collect::<Option<Vec<_>>>()?,
                )));
            }
            K::ObjectPropertyDomain(p, c) => {
                out.push(K::ObjectPropertyDomain(p.clone(), self.expr(c, true)?))
            }
            K::ObjectPropertyRange(p, c) => {
                out.push(K::ObjectPropertyRange(p.clone(), self.expr(c, true)?))
            }
            K::DataPropertyDomain(p, c) => {
                out.push(K::DataPropertyDomain(p.clone(), self.expr(c, true)?))
            }
            K::ClassAssertion(c, i) => out.push(K::ClassAssertion(self.expr(c, true)?, i.clone())),
            K::HasKey(c, ps, ds) => {
                out.push(K::HasKey(self.expr(c, false)?, ps.clone(), ds.clone()))
            }
            _ => return None,
        }
        Some(true)
    }
}

/// The axioms of a guarded bound that every pick shares.
pub(super) struct Fixed<'a> {
    /// the caller's axioms that the bound keeps as they are
    pub(super) kept: Vec<&'a K>,
    pub(super) owned: Vec<K>,
}

struct Filler<'f, 's> {
    fill: Fill<'f>,
    s: &'f Scratch<'s>,
    made: Vec<K>,
    split: Vec<(Vec<C>, Vec<C>)>,
}

impl Filler<'_, '_> {
    /// Fills `ax` into `out`. `Ok(Some(false))` for an axiom that the bound keeps as it
    /// is, and `Ok(None)` for one it does not take or past the call's bound on rows.
    fn axiom(&mut self, ax: &K, out: &mut Vec<K>) -> Result<Option<bool>, Error> {
        self.made.clear();
        self.fill.left = EXPR_NODES;
        let taken = self.fill.axiom(ax, &mut self.made);
        if !self.s.spend(1 + EXPR_NODES - self.fill.left)? {
            return Ok(None);
        }
        match taken {
            Some(false) => return Ok(Some(false)),
            Some(true) => {
                for k in self.made.drain(..) {
                    if !horn(&k, self.s)? {
                        return Ok(None);
                    }
                    keep(out, k, self.s)?;
                }
                return Ok(Some(true));
            }
            None => {}
        }
        // a Horn axiom with a restriction that the bound does not take in a negative
        // position is read as its clauses, which state the restriction in a positive one
        self.split.clear();
        let mut split = Split {
            left: SPLIT_WORK,
            done: &mut self.split,
        };
        let read = split.axiom(ax).is_some();
        if !self.s.spend(1 + SPLIT_WORK - split.left)? || !read {
            return Ok(None);
        }
        for (l, r) in std::mem::take(&mut self.split) {
            let k = stated(l, r);
            if !horn(&k, self.s)? {
                return Ok(None);
            }
            self.made.clear();
            self.fill.left = EXPR_NODES;
            let taken = self.fill.axiom(&k, &mut self.made);
            if !self.s.spend(1 + EXPR_NODES - self.fill.left)? {
                return Ok(None);
            }
            match taken {
                Some(false) => keep(out, k, self.s)?,
                Some(true) => {
                    for k in self.made.drain(..) {
                        if !horn(&k, self.s)? {
                            return Ok(None);
                        }
                        keep(out, k, self.s)?;
                    }
                }
                None => return Ok(None),
            }
        }
        Ok(Some(true))
    }
}

/// Whether an expression holds an existential restriction in a position that makes an
/// element.
fn makes(e: &C, pos: bool, left: &mut usize) -> bool {
    let Some(rest) = left.checked_sub(1) else {
        return false;
    };
    *left = rest;
    match e {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            cs.iter().any(|c| makes(c, pos, left))
        }
        C::ObjectComplementOf(c) => makes(c, !pos, left),
        C::ObjectSomeValuesFrom(_, f) => pos || makes(f, pos, left),
        C::ObjectAllValuesFrom(_, f) => makes(f, pos, left),
        C::ObjectMinCardinality(n, _, f) => {
            (pos && *n == 1) || f.as_ref().is_some_and(|f| makes(f, pos, left))
        }
        C::ObjectExactCardinality(n, _, f) => {
            (pos && *n == 1)
                || f.as_ref()
                    .is_some_and(|f| makes(f, pos, left) || makes(f, !pos, left))
        }
        C::ObjectMaxCardinality(_, _, Some(f)) => makes(f, !pos, left),
        _ => false,
    }
}

/// Takes the Horn axioms with an existential restriction that makes an element, and
/// reads each as its clauses. A clause `⊓left ⊑ ∃R.F` over a class or a conjunction of
/// classes joins the guarded clauses, so that the bound applies it only to an element
/// that no known successor exempts, and the other clauses join the Horn clauses. The
/// axioms that keep their form go to `kept`. `None` past the call's bounds.
pub(super) fn elect<'a>(
    axioms: impl Iterator<Item = &'a K>,
    clauses: &mut Clauses,
    kept: &mut Vec<&'a K>,
    s: &Scratch<'_>,
) -> Result<Option<()>, Error> {
    let mut done: Vec<(Vec<C>, Vec<C>)> = Vec::new();
    for ax in axioms {
        let mut work = EXPR_NODES;
        let reached = match ax {
            K::SubClassOf(l, r) => makes(l, false, &mut work) || makes(r, true, &mut work),
            K::EquivalentClasses(cs) => cs
                .iter()
                .any(|c| makes(c, false, &mut work) || makes(c, true, &mut work)),
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::ClassAssertion(c, Individual::Named(_)) => makes(c, true, &mut work),
            _ => false,
        };
        if !s.spend(1 + EXPR_NODES - work)? {
            return Ok(None);
        }
        if !reached {
            s.push(kept, ax)?;
            continue;
        }
        done.clear();
        let mut split = Split {
            left: SPLIT_WORK,
            done: &mut done,
        };
        let read = split.axiom(ax).is_some();
        if !s.spend(1 + SPLIT_WORK - split.left)? {
            return Ok(None);
        }
        // every clause of a Horn axiom is Horn, and the axiom keeps its form otherwise
        let mut all = read;
        if read {
            for (l, r) in &done {
                if !horn(&stated(l.clone(), r.clone()), s)? {
                    all = false;
                    break;
                }
            }
        }
        if !all {
            s.push(kept, ax)?;
            continue;
        }
        for (l, mut r) in done.drain(..) {
            if let [C::ObjectMinCardinality(1, p, f)] = r.as_slice() {
                let f = f.clone().unwrap_or_else(|| Box::new(thing()));
                r = vec![C::ObjectSomeValuesFrom(p.clone(), f)];
            }
            let guarded = match r.as_slice() {
                [C::ObjectSomeValuesFrom(_, f)] => match f.as_ref() {
                    C::Class(k) => k.as_str() != crate::vocab::OWL_NOTHING,
                    C::ObjectIntersectionOf(cs) => cs.iter().all(|c| matches!(c, C::Class(_))),
                    _ => false,
                },
                _ => false,
            };
            if guarded {
                if !clauses.open(l, r, s)? {
                    return Ok(None);
                }
            } else {
                keep(&mut clauses.horn, stated(l, r), s)?;
            }
        }
    }
    Ok(Some(()))
}

/// One guarded clause strengthened to the disjunct of `pick` under `guard`, or as the
/// assertion it stands for. The second value is the most picks that the clause chose
/// from. `None` when the strengthened axiom is not Horn and past the call's bound.
fn strengthened(
    clause: &Clause,
    disjuncts: &[C],
    pick: usize,
    guard: Class,
    s: &Scratch<'_>,
) -> Result<Option<(K, usize)>, Error> {
    let k = disjuncts.len().max(1);
    let mut rw = Rewrite {
        up: true,
        pick: pick / k,
        common: None,
        left: EXPR_NODES,
        width: 0,
    };
    let of = clause.of();
    let mut left = Vec::new();
    let mut covered = true;
    if of.is_none() {
        for l in &clause.left {
            match rw.expr(l, false) {
                Some(l) if is(&l, crate::vocab::OWL_THING) => {}
                Some(l) => left.push(l),
                None => covered = false,
            }
        }
        left.push(C::Class(guard));
    }
    let right = match disjuncts.get(pick % k) {
        Some(d) => rw.expr(d, true),
        None => Some(nothing()),
    };
    let width = k * rw.width.max(1);
    if !s.spend(1 + EXPR_NODES - rw.left)? {
        return Ok(None);
    }
    let (Some(right), true) = (right, covered) else {
        return Ok(None);
    };
    let k = match of {
        Some(name) => K::ClassAssertion(right, Individual::Named(name.clone())),
        None => K::SubClassOf(and(left), right),
    };
    Ok(horn(&k, s)?.then_some((k, width)))
}

/// The axioms that every pick shares: the filled axioms of `base`, the witness axioms,
/// the Horn clauses, the guarded clauses under the picks that hints name, the profiles
/// below the guards, the probes and the profile of each individual. `None` when the
/// bound does not take an axiom and past the call's bounds.
#[allow(clippy::too_many_arguments)]
pub(super) fn fixed<'a>(
    base: &[&'a K],
    witness: &'a [K],
    clauses: &Clauses,
    profiles: &Profiles,
    tax: &Taxonomy,
    bottom: usize,
    individuals: &[&NamedIndividual],
    nameless: &[&Individual],
    s: &Scratch<'_>,
) -> Result<Option<Fixed<'a>>, Error> {
    let mut kept: Vec<&'a K> = Vec::new();
    let mut owned: Vec<K> = Vec::new();
    let mut filler = Filler {
        fill: Fill {
            tax,
            profiles,
            bottom,
            left: 0,
        },
        s,
        made: Vec::new(),
        split: Vec::new(),
    };
    for &ax in base {
        match filler.axiom(ax, &mut owned)? {
            Some(false) => s.push(&mut kept, ax)?,
            Some(true) => {}
            None => return Ok(None),
        }
    }
    for ax in witness {
        s.push(&mut kept, ax)?;
    }
    for ax in &clauses.horn {
        match filler.axiom(ax, &mut owned)? {
            Some(false) => keep(&mut owned, ax.clone(), s)?,
            Some(true) => {}
            None => return Ok(None),
        }
    }
    // Each profile is below the guard of every right side that it is not exempt from:
    // the guard of the pick that its hint names, and else the guard of the bound's
    // pick. A right side that no profile is exempt from or has a hint for has its guard
    // above one class that every profile is below.
    let n = clauses.rights.len();
    s.grow(2 * n + clauses.hints.len())?;
    let mut shared = vec![true; n];
    let mut hinted = vec![false; clauses.hints.len()];
    for set in &profiles.sets {
        for &code in set.iter() {
            match clauses.hints.get((code as usize).wrapping_sub(n)) {
                Some(&(c, _)) if code as usize >= n => {
                    shared[c as usize] = false;
                    hinted[code as usize - n] = true;
                }
                _ => shared[code as usize] = false,
            }
        }
    }
    // the right sides that a clause other than an assertion's has
    let mut used = vec![false; n];
    for clause in &clauses.open {
        if clause.of().is_none() {
            used[clause.right as usize] = true;
        }
    }
    let guarded = |c: usize| used[c] && !profiles.settled[c];
    let mut count = 0usize;
    for (c, &shared) in shared.iter().enumerate() {
        if shared && guarded(c) {
            count += 1;
            keep(
                &mut owned,
                K::SubClassOf(C::Class(all()), C::Class(guard(c))),
                s,
            )?;
        }
    }
    for (k, set) in profiles.sets.iter().enumerate() {
        let k = k as u32;
        keep(
            &mut owned,
            K::SubClassOf(C::Class(profile(k)), C::Class(all())),
            s,
        )?;
        for (c, &shared) in shared.iter().enumerate() {
            if shared || !guarded(c) || set.binary_search(&(c as u32)).is_ok() {
                continue;
            }
            count += 1;
            if count > PROFILE_AXIOMS || !s.spend(1)? {
                return Ok(None);
            }
            let guard = match profiles.hinted(k, c, clauses) {
                Some(pick) => guard_of(c, pick),
                None => guard(c),
            };
            keep(
                &mut owned,
                K::SubClassOf(C::Class(profile(k)), C::Class(guard)),
                s,
            )?;
        }
    }
    // the guarded clauses under each pick that a hint of some profile names
    for (h, &(c, pick)) in clauses.hints.iter().enumerate() {
        if !hinted[h] {
            continue;
        }
        for clause in &clauses.open {
            if clause.right != c || clause.of().is_some() {
                continue;
            }
            let Some((k, _)) = strengthened(
                clause,
                &clauses.rights[c as usize],
                pick as usize,
                guard_of(c as usize, pick),
                s,
            )?
            else {
                return Ok(None);
            };
            match filler.axiom(&k, &mut owned)? {
                Some(false) => keep(&mut owned, k, s)?,
                Some(true) => {}
                None => return Ok(None),
            }
        }
    }
    // the probe of each named class that the lower bound leaves satisfiable
    for (x, node) in tax.nodes().iter().enumerate() {
        if x == bottom {
            continue;
        }
        for class in &node.classes {
            if !s.spend(1)? {
                return Ok(None);
            }
            if ours(class.as_str()) || class.as_str() == crate::vocab::OWL_THING {
                continue;
            }
            let probe = C::Class(Class::new(probe(class.as_str())));
            keep(
                &mut owned,
                K::SubClassOf(probe.clone(), C::Class(class.clone())),
                s,
            )?;
            keep(
                &mut owned,
                K::SubClassOf(probe, C::Class(profile(profiles.node[x]))),
                s,
            )?;
        }
    }
    for (i, &name) in individuals.iter().enumerate() {
        if !s.spend(1)? {
            return Ok(None);
        }
        keep(
            &mut owned,
            K::ClassAssertion(
                C::Class(profile(profiles.individual[i])),
                Individual::Named(name.clone()),
            ),
            s,
        )?;
    }
    // an individual without a name stands for some element, which takes every pick
    for &i in nameless {
        if !s.spend(1)? {
            return Ok(None);
        }
        keep(
            &mut owned,
            K::ClassAssertion(C::Class(profile(0)), i.clone()),
            s,
        )?;
    }
    Ok(Some(Fixed { kept, owned }))
}

/// The axioms of one pick: each guarded clause strengthened to one disjunct under its
/// guard, and each axiom that is not read as clauses strengthened as an upper bound of
/// [`super`] strengthens it. The second value is the most picks that a clause or an
/// axiom chose from. `None` when a strengthened axiom is not Horn and past the call's
/// bounds.
#[allow(clippy::too_many_arguments)]
pub(super) fn picked(
    triggers: &[&K],
    clauses: &Clauses,
    profiles: &Profiles,
    tax: &Taxonomy,
    bottom: usize,
    individuals: &[&NamedIndividual],
    pick: usize,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mut owned = Vec::new();
    let mut width = 1;
    let mut filler = Filler {
        fill: Fill {
            tax,
            profiles,
            bottom,
            left: 0,
        },
        s,
        made: Vec::new(),
        split: Vec::new(),
    };
    let mut made = Vec::new();
    for &i in &clauses.whole {
        let mut rw = Rewrite {
            up: true,
            pick,
            common: None,
            left: EXPR_NODES,
            width: 0,
        };
        made.clear();
        let covered = rw.axiom(triggers[i], &mut made).is_some();
        width = width.max(rw.width);
        if !s.spend(1 + EXPR_NODES - rw.left)? || !covered {
            return Ok(None);
        }
        for k in made.drain(..) {
            if !horn(&k, s)? {
                return Ok(None);
            }
            match filler.axiom(&k, &mut owned)? {
                Some(false) => keep(&mut owned, k, s)?,
                Some(true) => {}
                None => return Ok(None),
            }
        }
    }
    for clause in &clauses.open {
        let c = clause.right as usize;
        if profiles.settled[c] {
            continue;
        }
        let mut pick = pick;
        if let Some(name) = clause.of() {
            let Ok(i) = individuals.binary_search_by(|n| n.as_str().cmp(name.as_str())) else {
                return Ok(None);
            };
            let k = profiles.individual[i];
            if profiles.exempt(k, c) {
                continue;
            }
            if let Some(hinted) = profiles.hinted(k, c, clauses) {
                pick = hinted as usize;
            }
        }
        let Some((k, picks)) = strengthened(clause, &clauses.rights[c], pick, guard(c), s)? else {
            return Ok(None);
        };
        width = width.max(picks);
        match filler.axiom(&k, &mut owned)? {
            Some(false) => keep(&mut owned, k, s)?,
            Some(true) => {}
            None => return Ok(None),
        }
    }
    Ok(Some((owned, width)))
}
