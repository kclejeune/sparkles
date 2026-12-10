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
//! *Assigned picks.* A third kind of bound gives each profile picks of its own. It reads
//! a universal restriction over a restriction that makes an element as a clause of the
//! successor, and an existential restriction on the left whose filler holds a universal
//! restriction as a clause with the disjunct `∃S.¬C`, which a pick strengthens to `∃S.N`
//! for a fresh class `N` that the bound states disjoint from `C`. Each restriction that
//! makes an element has a class in the witness run, below its filler and with a
//! predecessor over its property, and the element that the restriction makes takes the
//! profile of that class, so a range exempts it as a class of the filler does. An
//! individual without a name takes the exemptions of the classes it is asserted in. A
//! profile also holds the disjuncts that a told disjointness rules out for its classes,
//! which only chooses among picks. Each profile is below the guard of one disjunct of
//! each right side that it is not exempt from, and each guarded clause is strengthened
//! to each disjunct that some profile chose under the guard of that disjunct. The
//! argument below asks only that every element is in a guard of each right side or
//! exempt from it, so it holds whatever the picks are.
//!
//! *Lemmas.* The clauses also give the lower bounds of [`super`] Horn axioms that the
//! ontology entails: the clauses that are Horn, and for a class that a lower bound
//! states disjoint from some disjuncts of a clause, the inclusion of the clause's left
//! side beside that class in what the other disjuncts leave.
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
/// The most members of a disjointness whose pairs rule a disjunct out.
const DISJOINT: usize = 64;
/// The most restrictions whose successors get a profile of their own.
const SITES: usize = 1 << 16;
/// The code of a profile that stands for no right side.
const NONE: u32 = u32::MAX;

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

/// The class of the elements that one restriction makes.
fn site(n: u32) -> Class {
    Class::new(format!("{OURS}s{n}"))
}

/// The class that stands for one complement in the filler of a restriction.
fn complement(n: u32) -> Class {
    Class::new(format!("{OURS}n{n}"))
}

/// Whether a class is one of [`complement`].
fn complements(iri: &str) -> bool {
    iri.strip_prefix(OURS)
        .is_some_and(|rest| rest.starts_with('n'))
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

/// Whether an expression in a positive position holds a disjunction under an
/// existential restriction, which a clause can state of the element that has the
/// restriction.
fn nests(c: &C) -> bool {
    match c {
        C::ObjectIntersectionOf(cs) => cs.iter().any(nests),
        C::ObjectSomeValuesFrom(_, f) => splits(f) || nests(f),
        C::ObjectMinCardinality(n, _, Some(f)) => *n >= 1 && (splits(f) || nests(f)),
        C::ObjectAllValuesFrom(_, f) => nests(f),
        _ => false,
    }
}

struct Split<'a> {
    left: usize,
    done: &'a mut Vec<(Vec<C>, Vec<C>)>,
    /// which universal restrictions on the right move to the left beside those whose
    /// filler holds a disjunction
    deep: Deep,
}

/// The universal restrictions on the right of a clause that move to the left as the
/// existential restriction over the inverse property.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Deep {
    /// one whose filler holds a disjunction
    Unions,
    /// also one whose filler holds a disjunction under an existential restriction
    Nested,
    /// also one whose filler holds a restriction that makes an element
    Made,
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
            // The one existential restriction on the left whose filler holds a construct
            // that moves is stated of the successor: `∃R.F ⊑ ⊔r` is `F ⊑ ∀R⁻.⊔r`, and
            // the construct then moves to the right.
            if self.deep != Deep::Unions
                && let [C::ObjectSomeValuesFrom(p, f)] = l.as_slice()
                && plain(p)
                && match f.as_ref() {
                    C::ObjectIntersectionOf(cs) => cs.iter().any(moves),
                    f => moves(f),
                }
            {
                let Some(C::ObjectSomeValuesFrom(p, f)) = l.pop() else {
                    return None;
                };
                let all = C::ObjectAllValuesFrom(p.inverse(), Box::new(or(std::mem::take(&mut r))));
                l.push(*f);
                r.push(all);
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
                    C::ObjectAllValuesFrom(p, f)
                        if plain(p)
                            && (splits(f)
                                || self.deep != Deep::Unions && nests(f)
                                || self.deep == Deep::Made
                                    && makes(f, true, &mut { EXPR_NODES })) =>
                    {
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
    /// the disjuncts that the classes of a told disjointness rule out, each a right side
    /// and a disjunct of it, sorted
    refutable: Vec<(u32, u32)>,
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

/// Reads `axioms` as clauses. `deep` names the universal restrictions on the right that
/// move to the left, so that what their fillers hold is stated of the successor that has
/// it. `None` past the call's bound on rows.
pub(super) fn clauses(
    axioms: &[&K],
    deep: Deep,
    s: &Scratch<'_>,
) -> Result<Option<Clauses>, Error> {
    let mut out = Clauses::default();
    let mut done = Vec::new();
    for (i, &ax) in axioms.iter().enumerate() {
        done.clear();
        let mut split = Split {
            left: SPLIT_WORK,
            done: &mut done,
            deep,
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
                unions: 0,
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
    /// the profile of each individual without a name, when the bound gives them one
    nameless: Vec<u32>,
    /// the clauses whose witness holds everywhere
    settled: Vec<bool>,
}

/// Reads the exemptions from the run of `L⁺`: its taxonomy, the rows of its nodes and
/// the types of its individuals as pairs of an individual and a node. `refute` gives the
/// nodes that rule a disjunct of [`Clauses::refutable`] out, and `asserted` the nodes
/// that the individuals without a name are asserted in, as sorted pairs of the number
/// of an individual and a node. `valued` gives, in the same form, the nodes of what a
/// named individual is as the value of a restriction, which add the disjuncts that they
/// rule out and no exemption. `None` past the call's bound on rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn profiles(
    tax: &Taxonomy,
    rows: &Closure,
    types: &[u64],
    individuals: usize,
    clauses: &Clauses,
    refute: &[(u32, u32)],
    asserted: &[(u32, u32)],
    valued: &[(u32, u32)],
    s: &Scratch<'_>,
) -> Result<Option<Profiles>, Error> {
    let hints = clauses.hints.len();
    let refutable = clauses.refutable.as_slice();
    let clauses = clauses.rights.len();
    // the codes of the disjuncts that a class rules out follow those of the hints
    let base = clauses.saturating_add(hints);
    if base.saturating_add(refutable.len()) >= u32::MAX as usize {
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
    for &(n, r) in refute {
        if !s.spend(1)? {
            return Ok(None);
        }
        if n != rows.top && n != rows.bottom {
            s.push(&mut at, (n, (base + r as usize) as u32))?;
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
            sort(set, s.limits)?;
            set.dedup();
            // a disjunct that is ruled out says nothing of a right side that the
            // profile is exempt from
            let from = set.partition_point(|&code| (code as usize) < base);
            if from < set.len() {
                let exempt = set.partition_point(|&code| (code as usize) < clauses);
                let mut to = from;
                for at in from..set.len() {
                    let code = set[at];
                    let (c, _) = refutable[code as usize - base];
                    if set[..exempt].binary_search(&c).is_err() {
                        set[to] = code;
                        to += 1;
                    }
                }
                set.truncate(to);
            }
            if set.is_empty() {
                return Ok(Some(0));
            }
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
    let mut value = 0;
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
        // What the individual is as the value of a restriction rules disjuncts out for
        // its picks. It gives no exemption, since the restriction may have no element.
        let from = set.len();
        while let Some(&(at, x)) = valued.get(value) {
            if at as u64 != i {
                break;
            }
            value += 1;
            if x == rows.bottom {
                continue;
            }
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
        let mut to = from;
        for at in from..set.len() {
            if set[at] as usize >= base {
                set[to] = set[at];
                to += 1;
            }
        }
        set.truncate(to);
        let Some(k) = intern(&mut set, &mut sets)? else {
            return Ok(None);
        };
        individual.push(k);
    }
    // an individual without a name has the exemptions of the classes it is asserted in
    let mut nameless = Vec::new();
    let mut next = 0;
    while next < asserted.len() {
        let i = asserted[next].0;
        set.clear();
        while let Some(&(at, x)) = asserted.get(next) {
            if at != i {
                break;
            }
            next += 1;
            if x == rows.bottom {
                continue;
            }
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
        while nameless.len() < i as usize {
            s.push(&mut nameless, 0)?;
        }
        s.push(&mut nameless, k)?;
    }
    Ok(Some(Profiles {
        sets,
        node,
        individual,
        nameless,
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
            .map_while(|&code| clauses.hints.get((code - n) as usize).copied())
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
    /// the restrictions whose successors have a profile of their own
    sites: Option<&'a Sites>,
}

impl Fill<'_> {
    /// The filler of a restriction that makes an element: the probe of a named class,
    /// and else the filler beside the profile of the most exemptions that one of its
    /// named conjuncts has. A filler that an enumeration bounds makes no element, since
    /// its members are individuals that have their profiles already, and stays as it is.
    ///
    /// With [`Fill::sites`], the filler of a restriction over `p` whose filler was `was`
    /// stands beside the profile that the witness run gave the restriction's own class,
    /// which is below the filler and has a predecessor over `p`. Every element that the
    /// restriction makes is in both, so it has every exemption of that class.
    fn made(&self, p: &ObjectPropertyExpression, was: &C, f: C) -> C {
        let of = |k: &Class| match self.tax.node_of(k) {
            Some(n) if n != self.bottom => Some(self.profiles.node[n]),
            _ => None,
        };
        let nominal = match &f {
            C::ObjectOneOf(_) => true,
            C::ObjectIntersectionOf(cs) => cs.iter().any(|c| matches!(c, C::ObjectOneOf(_))),
            _ => false,
        };
        if !nominal
            && !is(&f, crate::vocab::OWL_NOTHING)
            && let Some(sites) = self.sites
            && let Some(n) = sites.of(p, was)
            && let Some(node) = self.tax.node_of(&site(n))
        {
            // a restriction whose class the witness run proved empty makes no element
            if node == self.bottom {
                return f;
            }
            return and(vec![f, C::Class(profile(self.profiles.node[node]))]);
        }
        match &f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => C::Class(profile(0)),
            // the class of a complement has no exemption, and its elements take every pick
            C::Class(k) if complements(k.as_str()) => and(vec![f, C::Class(profile(0))]),
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING || ours(k.as_str()) => f,
            C::Class(k) => match self.tax.node_of(k) {
                // a class that the lower bound proved empty makes no element
                Some(n) if n == self.bottom => f,
                Some(_) => C::Class(Class::new(probe(k.as_str()))),
                None => and(vec![f, C::Class(profile(0))]),
            },
            C::ObjectOneOf(_) => f,
            C::ObjectIntersectionOf(cs) if cs.iter().any(|c| matches!(c, C::ObjectOneOf(_))) => f,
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
            C::ObjectSomeValuesFrom(p, was) => {
                let f = self.expr(was, pos)?;
                let f = if pos { self.made(p, was, f) } else { f };
                C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
            }
            C::ObjectAllValuesFrom(p, f) => {
                if !pos {
                    return None;
                }
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.expr(f, pos)?))
            }
            C::ObjectMinCardinality(n, p, was) => {
                let f = match was {
                    Some(f) => Some(self.expr(f, pos)?),
                    None => None,
                };
                let f = if pos && *n >= 1 {
                    let top = thing();
                    let was = was.as_deref().unwrap_or(&top);
                    Some(self.made(p, was, f.unwrap_or_else(thing)))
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
            deep: Deep::Unions,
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
/// classes, and with `any` over a filler of any form, joins the guarded clauses, so that
/// the bound applies it only to an element that no known successor exempts, and the
/// other clauses join the Horn clauses. The axioms that keep their form go to `kept`.
/// `None` past the call's bounds.
pub(super) fn elect<'a>(
    axioms: impl Iterator<Item = &'a K>,
    clauses: &mut Clauses,
    kept: &mut Vec<&'a K>,
    any: bool,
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
            deep: if any { Deep::Made } else { Deep::Unions },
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
                    C::ObjectIntersectionOf(cs) => {
                        any || cs.iter().all(|c| matches!(c, C::Class(_)))
                    }
                    _ => any,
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

/// The classes that stand for a complement in the filler of a restriction. A
/// restriction `∃R.¬E` is not Horn, and `∃R.N` is, for a fresh class `N` that the bound
/// states disjoint from `E`. `N` is then below `¬E`, so the restriction over `N` is below
/// the one it stands for.
#[derive(Default)]
struct Complements {
    index: BTreeMap<C, u32>,
    /// the axioms `N ⊓ E ⊑ owl:Nothing` of the classes made so far
    stated: Vec<K>,
}

impl Complements {
    /// The class of the complement of `e`, when its disjointness from `e` is Horn.
    fn class(&mut self, e: &C, s: &Scratch<'_>) -> Result<Option<C>, Error> {
        if let Some(&n) = self.index.get(e) {
            return Ok(Some(C::Class(complement(n))));
        }
        let n = self.index.len() as u32;
        let class = C::Class(complement(n));
        let apart = K::SubClassOf(and(vec![class.clone(), e.clone()]), nothing());
        if !horn(&apart, s)? {
            return Ok(None);
        }
        // the index holds the expression and a node of its map
        s.grow(size_of::<C>() + dl_reduce::ce_retained_bytes(e) + 4 * size_of::<[usize; 2]>())?;
        self.index.insert(e.clone(), n);
        keep(&mut self.stated, apart, s)?;
        Ok(Some(class))
    }

    /// `e`, an expression in a positive position, with each complement in the filler of
    /// a restriction that makes an element replaced by its class. `inside` says whether
    /// `e` is such a filler.
    fn below(&mut self, e: C, inside: bool, left: &mut usize, s: &Scratch<'_>) -> Result<C, Error> {
        let Some(rest) = left.checked_sub(1) else {
            return Ok(e);
        };
        *left = rest;
        Ok(match e {
            C::ObjectComplementOf(c) if inside => match self.class(&c, s)? {
                Some(class) => class,
                None => C::ObjectComplementOf(c),
            },
            C::ObjectIntersectionOf(cs) => {
                let mut out = BTreeSet::new();
                for c in cs {
                    out.insert(self.below(c, inside, left, s)?);
                }
                C::ObjectIntersectionOf(out)
            }
            C::ObjectSomeValuesFrom(p, f) => {
                C::ObjectSomeValuesFrom(p, Box::new(self.below(*f, true, left, s)?))
            }
            C::ObjectMinCardinality(n, p, Some(f)) if n >= 1 => {
                C::ObjectMinCardinality(n, p, Some(Box::new(self.below(*f, true, left, s)?)))
            }
            other => other,
        })
    }
}

/// One guarded clause strengthened to the disjunct of `pick` under `guard`, or as the
/// assertion it stands for. The second value is the most picks that the clause chose
/// from. With `complements`, a complement in the filler of a restriction of the disjunct
/// is replaced by its class. `None` when the strengthened axiom is not Horn and past
/// the call's bound.
fn strengthened(
    clause: &Clause,
    disjuncts: &[C],
    pick: usize,
    guard: Class,
    complements: Option<&mut Complements>,
    s: &Scratch<'_>,
) -> Result<Option<(K, usize)>, Error> {
    let k = disjuncts.len().max(1);
    let mut rw = Rewrite {
        up: true,
        pick: pick / k,
        common: None,
        left: EXPR_NODES,
        width: 0,
        unions: 0,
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
    let (Some(mut right), true) = (right, covered) else {
        return Ok(None);
    };
    if let Some(complements) = complements {
        let mut left = EXPR_NODES;
        right = complements.below(right, false, &mut left, s)?;
        if !s.spend(1 + EXPR_NODES - left)? {
            return Ok(None);
        }
    }
    let k = match of {
        Some(name) => K::ClassAssertion(right, Individual::Named(name.clone())),
        None => K::SubClassOf(and(left), right),
    };
    Ok(horn(&k, s)?.then_some((k, width)))
}

/// The axioms that every pick shares: the filled axioms of `base`, the witness axioms,
/// the Horn clauses, the guarded clauses under the picks that hints name, the profiles
/// below the guards, the probes and the profile of each individual. `None` when the
/// bound does not take an axiom and past the call's bounds. With `assign` the bound's
/// picks place the profiles below the guards, as [`assigned`] does, and `sites` gives
/// the successors of the restrictions it holds a profile of their own.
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
    sites: Option<&Sites>,
    assign: bool,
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
            sites,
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
    if assign {
        // the picks of a bound place each profile below its guards
        for k in 0..profiles.sets.len() {
            if !s.spend(1)? {
                return Ok(None);
            }
            keep(
                &mut owned,
                K::SubClassOf(C::Class(profile(k as u32)), C::Class(all())),
                s,
            )?;
        }
    } else {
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
        // the right sides whose guard each profile is placed below on its own
        let mut apart: Vec<u32> = Vec::new();
        for (c, &shared) in shared.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if !guarded(c) {
                continue;
            }
            if shared {
                count += 1;
                keep(
                    &mut owned,
                    K::SubClassOf(C::Class(all()), C::Class(guard(c))),
                    s,
                )?;
            } else {
                s.push(&mut apart, c as u32)?;
            }
        }
        for (k, set) in profiles.sets.iter().enumerate() {
            let k = k as u32;
            keep(
                &mut owned,
                K::SubClassOf(C::Class(profile(k)), C::Class(all())),
                s,
            )?;
            for &c in &apart {
                // every step is charged, the ones that an exemption skips too
                if !s.spend(1)? {
                    return Ok(None);
                }
                if set.binary_search(&c).is_ok() {
                    continue;
                }
                let c = c as usize;
                count += 1;
                if count > PROFILE_AXIOMS {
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
                    None,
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
    // that the classes it is asserted in do not exempt it from
    for (at, &i) in nameless.iter().enumerate() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let k = profiles.nameless.get(at).copied().unwrap_or(0);
        keep(
            &mut owned,
            K::ClassAssertion(C::Class(profile(k)), i.clone()),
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
    let sites: Option<&Sites> = None;
    let mut filler = Filler {
        fill: Fill {
            tax,
            profiles,
            bottom,
            left: 0,
            sites,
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
            unions: 0,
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
        let Some((k, picks)) = strengthened(clause, &clauses.rights[c], pick, guard(c), None, s)?
        else {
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

/// The restrictions that make an element, each a property and a filler, and the number
/// of the class that stands for the elements each makes in the witness run.
#[derive(Default)]
pub(super) struct Sites {
    index: BTreeMap<ObjectPropertyExpression, BTreeMap<C, u32>>,
    count: u32,
}

impl Sites {
    fn of(&self, p: &ObjectPropertyExpression, filler: &C) -> Option<u32> {
        self.index.get(p)?.get(filler).copied()
    }

    /// The classes of the restrictions whose filler is one named individual, as sorted
    /// pairs of the individual's place in `individuals` and the class's node of `tax`.
    /// Such a class holds what the individual is when the restriction has an element:
    /// its own types and those that the property gives its values.
    pub(super) fn valued(
        &self,
        individuals: &[&NamedIndividual],
        tax: &Taxonomy,
        s: &Scratch<'_>,
    ) -> Result<Option<Vec<(u32, u32)>>, Error> {
        let mut out = Vec::new();
        for fillers in self.index.values() {
            for (filler, &n) in fillers {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if let C::ObjectOneOf(is) = filler
                    && is.len() == 1
                    && let Some(Individual::Named(name)) = is.first()
                    && let Ok(i) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                    && let Some(node) = tax.node_of(&site(n))
                {
                    s.push(&mut out, (i as u32, node as u32))?;
                }
            }
        }
        sort(&mut out, s.limits)?;
        out.dedup();
        Ok(Some(out))
    }

    /// Gives the restriction over `p` with `filler` its class: below the filler, when
    /// that is Horn, and with a predecessor over `p`. `false` past the most sites.
    fn add(
        &mut self,
        p: &ObjectPropertyExpression,
        filler: &C,
        out: &mut Vec<K>,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        if !plain(p) || is(filler, crate::vocab::OWL_NOTHING) || self.of(p, filler).is_some() {
            return Ok(true);
        }
        if self.count as usize >= SITES {
            return Ok(false);
        }
        let n = self.count;
        self.count += 1;
        // the index holds the filler and a node of each of its two maps
        s.grow(size_of::<C>() + dl_reduce::ce_retained_bytes(filler) + 16 * size_of::<usize>())?;
        self.index
            .entry(p.clone())
            .or_default()
            .insert(filler.clone(), n);
        let class = C::Class(site(n));
        let reached = K::SubClassOf(
            class.clone(),
            C::ObjectSomeValuesFrom(p.inverse(), Box::new(thing())),
        );
        if horn(&reached, s)? {
            keep(out, reached, s)?;
        }
        if !is(filler, crate::vocab::OWL_THING) {
            // the class is below the filler as a lower bound states it, which holds
            // of every element of the filler
            let mut rw = Rewrite {
                up: false,
                pick: 0,
                common: None,
                left: EXPR_NODES,
                width: 0,
                unions: 0,
            };
            let mut made = Vec::new();
            let covered = rw.sub(&class, filler, &mut made).is_some();
            if !s.spend(1 + EXPR_NODES - rw.left)? {
                return Ok(false);
            }
            if covered {
                for below in made {
                    if horn(&below, s)? {
                        keep(out, below, s)?;
                    }
                }
            }
        }
        Ok(true)
    }

    /// Notes the restrictions of `e` that make an element, as [`Fill::expr`] meets them.
    /// `false` past the most sites. Past the bound on nodes the rest of the expression
    /// is not read, and its restrictions keep the profile of their fillers.
    fn note(
        &mut self,
        e: &C,
        pos: bool,
        left: &mut usize,
        out: &mut Vec<K>,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let Some(rest) = left.checked_sub(1) else {
            return Ok(true);
        };
        *left = rest;
        Ok(match e {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    if !self.note(c, pos, left, out, s)? {
                        return Ok(false);
                    }
                }
                true
            }
            C::ObjectComplementOf(c) => self.note(c, !pos, left, out, s)?,
            C::ObjectSomeValuesFrom(p, f) => {
                self.note(f, pos, left, out, s)? && (!pos || self.add(p, f, out, s)?)
            }
            C::ObjectAllValuesFrom(_, f) => self.note(f, pos, left, out, s)?,
            C::ObjectHasValue(p, i) => {
                !pos || self.add(
                    p,
                    &C::ObjectOneOf([i.clone()].into_iter().collect()),
                    out,
                    s,
                )?
            }
            C::ObjectMinCardinality(n, p, f) => {
                let top = thing();
                let filler = f.as_deref().unwrap_or(&top);
                (f.is_none() || self.note(filler, pos, left, out, s)?)
                    && (!pos || *n == 0 || self.add(p, filler, out, s)?)
            }
            C::ObjectMaxCardinality(_, _, Some(f)) => self.note(f, !pos, left, out, s)?,
            C::ObjectExactCardinality(n, p, f) => {
                let top = thing();
                let filler = f.as_deref().unwrap_or(&top);
                (f.is_none()
                    || self.note(filler, pos, left, out, s)?
                        && self.note(filler, !pos, left, out, s)?)
                    && (!pos || *n == 0 || self.add(p, filler, out, s)?)
            }
            _ => true,
        })
    }
}

/// The restrictions of `axioms` and of the guarded clauses' disjuncts that make an
/// element, and the axioms of their classes for the witness run. A class `S` of the restriction `∃R.F` is below `F` and below
/// `∃R⁻.⊤`, and occurs nowhere else, so the witness run proves `S ⊑ W` only when every
/// element of `F` with a predecessor over `R` is in `W`. Each element that the
/// restriction makes is one, and takes the exemptions of `S`. The classes stay out of
/// the bound, whose restrictions each have a profile on their filler. `None` past the
/// most sites and past the call's bound on rows.
pub(super) fn sites<'a>(
    axioms: impl Iterator<Item = &'a K>,
    clauses: &Clauses,
    s: &Scratch<'_>,
) -> Result<Option<(Sites, Vec<K>)>, Error> {
    let mut sites = Sites::default();
    let mut out = Vec::new();
    // the disjuncts of the guarded clauses, which a pick states of an element
    for right in &clauses.rights {
        for d in right {
            let mut left = EXPR_NODES;
            let ok = sites.note(d, true, &mut left, &mut out, s)?;
            if !s.spend(1 + EXPR_NODES - left)? || !ok {
                return Ok(None);
            }
        }
    }
    for ax in axioms {
        let mut left = EXPR_NODES;
        let mut both = |sites: &mut Sites, c: &C, left: &mut usize| -> Result<bool, Error> {
            Ok(sites.note(c, false, left, &mut out, s)?
                && sites.note(c, true, left, &mut out, s)?)
        };
        let mut ok = true;
        match ax {
            K::SubClassOf(l, r) => {
                ok = sites.note(l, false, &mut left, &mut out, s)?
                    && sites.note(r, true, &mut left, &mut out, s)?
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    ok = ok && both(&mut sites, c, &mut left)?;
                }
            }
            K::DisjointUnion(_, cs) => {
                for c in cs.iter() {
                    ok = ok && both(&mut sites, c, &mut left)?;
                }
            }
            K::DisjointClasses(cs) => {
                for c in cs.iter() {
                    ok = ok && sites.note(c, false, &mut left, &mut out, s)?;
                }
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::ClassAssertion(c, _) => ok = sites.note(c, true, &mut left, &mut out, s)?,
            K::HasKey(c, ..) => ok = sites.note(c, false, &mut left, &mut out, s)?,
            _ => {}
        }
        if !s.spend(1 + EXPR_NODES - left)? || !ok {
            return Ok(None);
        }
    }
    Ok(Some((sites, out)))
}

/// The pairs of nodes of `tax` that an axiom of `axioms` or of `horn` states to be
/// disjoint, each way and sorted: a disjointness of up to [`DISJOINT`] members, an
/// inclusion of two named classes in `owl:Nothing` and an inclusion of a named class in
/// the complement of another. `None` past the call's bound on rows.
fn told<'a>(
    axioms: impl Iterator<Item = &'a K>,
    horn: &[K],
    tax: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<Vec<(u32, u32)>>, Error> {
    let node = |c: &C| match c {
        C::Class(k) => tax
            .node_of(k)
            .map(|n| n as u32)
            .filter(|&n| n != rows.top && n != rows.bottom),
        _ => None,
    };
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let two = |a: &C, b: &C, pairs: &mut Vec<(u32, u32)>| -> Result<(), Error> {
        if let (Some(a), Some(b)) = (node(a), node(b))
            && a != b
        {
            s.push(pairs, (a, b))?;
            s.push(pairs, (b, a))?;
        }
        Ok(())
    };
    let read = |ax: &K, pairs: &mut Vec<(u32, u32)>| -> Result<bool, Error> {
        if !s.spend(1)? {
            return Ok(false);
        }
        match ax {
            K::DisjointClasses(cs) if cs.len() <= DISJOINT => {
                let cs = cs.as_slice();
                if !s.spend(cs.len() * cs.len())? {
                    return Ok(false);
                }
                for (i, a) in cs.iter().enumerate() {
                    for b in &cs[i + 1..] {
                        two(a, b, pairs)?;
                    }
                }
            }
            K::SubClassOf(C::ObjectIntersectionOf(cs), r)
                if cs.len() == 2 && is(r, crate::vocab::OWL_NOTHING) =>
            {
                let mut it = cs.iter();
                if let (Some(a), Some(b)) = (it.next(), it.next()) {
                    two(a, b, pairs)?;
                }
            }
            K::SubClassOf(a, C::ObjectComplementOf(b)) => two(a, b, pairs)?,
            _ => {}
        }
        Ok(true)
    };
    for ax in axioms {
        if !read(ax, &mut pairs)? {
            return Ok(None);
        }
    }
    for ax in horn {
        if !read(ax, &mut pairs)? {
            return Ok(None);
        }
    }
    sort(&mut pairs, s.limits)?;
    pairs.dedup();
    Ok(Some(pairs))
}

/// The nodes of `tax` whose elements are in no element of the named class `k`, pushed
/// onto `out` beside `tag`: the nodes that [`told`] pairs with the node of `k` or with a
/// node above it. `false` past the call's bound on rows.
fn ruled_out(
    k: &C,
    tag: u32,
    pairs: &[(u32, u32)],
    tax: &Taxonomy,
    rows: &Closure,
    out: &mut Vec<(u32, u32)>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let C::Class(k) = k else { return Ok(true) };
    let Some(n) = tax
        .node_of(k)
        .map(|n| n as u32)
        .filter(|&n| n != rows.top && n != rows.bottom)
    else {
        return Ok(true);
    };
    for &m in std::iter::once(&n).chain(rows.above[n as usize].iter()) {
        let lo = pairs.partition_point(|&(a, _)| a < m);
        for &(a, b) in &pairs[lo..] {
            if a != m {
                break;
            }
            if !s.spend(1)? {
                return Ok(false);
            }
            s.push(out, (b, tag))?;
        }
        if !s.spend(1)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The disjuncts that a told disjointness of named classes rules out. An axiom of
/// `axioms` or a Horn clause that states two named classes disjoint rules a disjunct out
/// of every element of one of them when the other is the disjunct, or a named conjunct
/// of it, or above one in the witness run. The pairs give a node of `tax` and the number
/// of a right side and a disjunct in [`Clauses::refutable`], which the call fills. The
/// reading chooses among picks and proves nothing. `None` past the call's bound on rows.
pub(super) fn refutations<'a>(
    axioms: impl Iterator<Item = &'a K>,
    tax: &Taxonomy,
    rows: &Closure,
    clauses: &mut Clauses,
    s: &Scratch<'_>,
) -> Result<Option<Vec<(u32, u32)>>, Error> {
    let Some(pairs) = told(axioms, &clauses.horn, tax, rows, s)? else {
        return Ok(None);
    };
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut refutable: Vec<(u32, u32)> = Vec::new();
    for (c, right) in clauses.rights.iter().enumerate() {
        if right.len() < 2 {
            continue;
        }
        for (i, d) in right.iter().enumerate() {
            let r = refutable.len() as u32;
            let from = out.len();
            let within = match d {
                C::ObjectIntersectionOf(cs) => {
                    let mut within = true;
                    for k in cs {
                        within = within && ruled_out(k, r, &pairs, tax, rows, &mut out, s)?;
                    }
                    within
                }
                d => ruled_out(d, r, &pairs, tax, rows, &mut out, s)?,
            };
            if !within {
                return Ok(None);
            }
            if out.len() > from {
                s.push(&mut refutable, (c as u32, i as u32))?;
            }
        }
    }
    clauses.refutable = refutable;
    Ok(Some(out))
}

/// The most disjuncts of a right side that lemmas are made for.
const LEMMA_WIDTH: usize = 16;
/// The most lemmas of one lower bound.
const LEMMAS: usize = 1 << 14;

/// Horn axioms that the ontology entails by one step of case analysis, for a lower
/// bound. A clause `⊓left ⊑ ⊔right` is the reading of an axiom of the ontology. When the
/// lower bound in `common` states a named class `B` disjoint from a class that is above
/// some disjuncts, no element of `B` is in those, so `⊓left ⊓ B` is below the union of
/// the others: below `owl:Nothing` when none is left, below the one that is left, and
/// else below the least named classes that the lower bound proved above all of them. The
/// clause of an assertion gives its individual the type when the lower bound gave it
/// `B`. Each lemma is weakened to a Horn axiom as a lower bound weakens an axiom, and
/// one that stays outside Horn is left out. `None` past [`LEMMAS`] and past the call's
/// bound on rows.
pub(super) fn lemmas<'a>(
    clauses: &Clauses,
    axioms: impl Iterator<Item = &'a K>,
    common: &Common<'_>,
    s: &Scratch<'_>,
) -> Result<Option<Vec<K>>, Error> {
    let (tax, rows) = (common.tax, common.rows);
    let Some(pairs) = told(axioms, &clauses.horn, tax, rows, s)? else {
        return Ok(None);
    };
    if pairs.is_empty() {
        return Ok(Some(Vec::new()));
    }
    // for each right side, the classes that rule disjuncts out and what the rest gives
    let mut found: Vec<Vec<(u32, C)>> = Vec::new();
    s.reserve(&mut found, clauses.rights.len())?;
    let mut ruled: Vec<(u32, u32)> = Vec::new();
    for right in &clauses.rights {
        let mut mine: Vec<(u32, C)> = Vec::new();
        if (2..=LEMMA_WIDTH).contains(&right.len()) {
            ruled.clear();
            for (i, d) in right.iter().enumerate() {
                let within = match d {
                    C::ObjectIntersectionOf(cs) => {
                        let mut within = true;
                        for k in cs {
                            within =
                                within && ruled_out(k, i as u32, &pairs, tax, rows, &mut ruled, s)?;
                        }
                        within
                    }
                    d => ruled_out(d, i as u32, &pairs, tax, rows, &mut ruled, s)?,
                };
                if !within {
                    return Ok(None);
                }
            }
            sort(&mut ruled, s.limits)?;
            ruled.dedup();
            let mut from = 0;
            while from < ruled.len() {
                let b = ruled[from].0;
                let to = from + ruled[from..].partition_point(|&(n, _)| n == b);
                let out = &ruled[from..to];
                from = to;
                if !s.spend(right.len())? {
                    return Ok(None);
                }
                let rest: BTreeSet<C> = right
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| out.binary_search(&(b, *i as u32)).is_err())
                    .map(|(_, d)| d.clone())
                    .collect();
                let gives = match rest.len() {
                    0 => Some(nothing()),
                    1 => rest.into_iter().next(),
                    _ => common.of(&rest),
                };
                if let Some(e) = common.stopped.borrow_mut().take() {
                    return Err(e);
                }
                if let Some(gives) = gives {
                    s.grow(size_of::<C>() + dl_reduce::ce_retained_bytes(&gives))?;
                    s.push(&mut mine, (b, gives))?;
                }
            }
        }
        found.push(mine);
    }
    let mut out = Vec::new();
    let mut made = Vec::new();
    for clause in &clauses.open {
        for (b, gives) in &found[clause.right as usize] {
            if !s.spend(1)? || out.len() >= LEMMAS {
                return Ok(None);
            }
            let lemma = match clause.of() {
                Some(name) => {
                    // the individual has the class when the lower bound gave it the type
                    let Ok(i) = common
                        .names
                        .binary_search_by(|n| n.as_str().cmp(name.as_str()))
                    else {
                        continue;
                    };
                    let pair = (i as u64) << 32 | *b as u64;
                    if common.types.binary_search(&pair).is_err() {
                        continue;
                    }
                    K::ClassAssertion(gives.clone(), Individual::Named(name.clone()))
                }
                None => {
                    let Some(class) = tax.node(*b as usize).classes.first() else {
                        continue;
                    };
                    let mut left = clause.left.clone();
                    left.push(C::Class(class.clone()));
                    K::SubClassOf(and(left), gives.clone())
                }
            };
            let mut rw = Rewrite {
                up: false,
                pick: 0,
                common: None,
                left: EXPR_NODES,
                width: 0,
                unions: 0,
            };
            made.clear();
            let covered = rw.axiom(&lemma, &mut made).is_some();
            if !s.spend(1 + EXPR_NODES - rw.left)? {
                return Ok(None);
            }
            if !covered {
                continue;
            }
            for k in made.drain(..) {
                if horn(&k, s)? {
                    keep(&mut out, k, s)?;
                }
            }
        }
    }
    Ok(Some(out))
}

/// The picks of the profiles of one bound.
struct Picks<'a> {
    clauses: &'a Clauses,
    profiles: &'a Profiles,
    rows: &'a Closure,
    /// the right sides that have a guard, sorted
    live: &'a [u32],
    /// where the disjuncts of each right side start in `named`
    at: &'a [u32],
    /// the node of each disjunct that is a named class, and else [`NONE`]
    named: &'a [u32],
    /// the disjuncts of each right side, up to 64, that a pick can strengthen a clause to
    usable: &'a [u64],
    /// the disjuncts of each right side, up to 64, that are below a class to avoid
    shunned: &'a [u64],
    /// the first code of a disjunct that is ruled out
    base: usize,
    pick: usize,
    /// whether a class above an earlier pick of a profile rules disjuncts out for its
    /// later picks
    follow: bool,
}

impl Picks<'_> {
    fn width(&self, c: u32) -> usize {
        self.clauses.rights[c as usize].len()
    }

    fn usable(&self, c: u32, j: usize) -> bool {
        j >= 64 || self.usable[c as usize] >> j & 1 == 1
    }

    /// Whether the codes of `set` rule disjunct `j` of right side `c` out.
    fn refuted(&self, set: &[u32], c: u32, j: usize) -> bool {
        match self.clauses.refutable.binary_search(&(c, j as u32)) {
            Ok(r) => set.binary_search(&((self.base + r) as u32)).is_ok(),
            Err(_) => false,
        }
    }

    fn shunned(&self, c: u32, j: usize) -> bool {
        j < 64 && self.shunned[c as usize] >> j & 1 == 1
    }

    /// Whether the bits of `ruled` rule disjunct `j` of right side `c` out.
    fn ruled(&self, ruled: &[u64], c: u32, j: usize) -> bool {
        match self.clauses.refutable.binary_search(&(c, j as u32)) {
            Ok(r) => ruled.get(r / 64).is_some_and(|w| w >> (r % 64) & 1 == 1),
            Err(_) => false,
        }
    }

    /// The disjunct of right side `c` that the bound's pick names among those that a
    /// pick can strengthen to, that neither `set` nor `also` rules out and that are
    /// below no class to avoid, else among those without the test of `also`, else
    /// among those that `set` does not rule out, and else among those that a pick can
    /// strengthen to. The bounds of a round then take each such disjunct in turn.
    fn first(&self, set: &[u32], also: &[u64], c: u32) -> u32 {
        let k = self.width(c);
        if k < 2 {
            return 0;
        }
        for stage in 0..4 {
            let fits = |j: &usize| {
                self.usable(c, *j)
                    && (stage == 3 || !self.refuted(set, c, *j))
                    && (stage >= 2 || !self.shunned(c, *j))
                    && (stage >= 1 || !self.ruled(also, c, *j))
            };
            let count = (0..k).filter(fits).count();
            if count > 0
                && let Some(j) = (0..k).filter(fits).nth(self.pick % count)
            {
                return j as u32;
            }
        }
        (self.pick % k) as u32
    }

    /// The pick of `profile` for each right side of [`Picks::live`], into `cur`, and
    /// [`NONE`] for one that the profile is exempt from. A profile takes the pick that
    /// its hint names. A right side of one disjunct has no disjunct to choose, and its
    /// pick is the one within the disjunct: the hint's, and else the bound's, as
    /// [`turn`] reads it. An element that takes a pick is in the disjunct, so the picks
    /// follow one another in the order of the right sides: a right side takes a
    /// disjunct that the pick of an earlier one is below, which the element then has
    /// already, and else the disjunct of [`Picks::first`]. In a bound that follows its
    /// picks, a disjunct that a class above an earlier pick rules out comes last, so
    /// that two right sides that apply to one element take disjuncts that fit. Such a
    /// class also rules disjuncts out for an element that the earlier right side does
    /// not apply to, so every other bound of a round leaves the test out. `marks` is
    /// clear between calls. `false` past the call's bound.
    fn of(
        &self,
        profile: u32,
        cur: &mut Vec<u32>,
        marks: &mut Marks,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let set = &self.profiles.sets[profile as usize];
        cur.clear();
        let Marks {
            above,
            nodes,
            ruled,
            codes: marked,
        } = marks;
        let mut within = true;
        for &c in self.live {
            let k = self.width(c);
            // [`Picks::first`] reads every disjunct
            if !s.spend(1 + k)? {
                within = false;
                break;
            }
            let from = self.at[c as usize] as usize;
            let j = if self.profiles.exempt(profile, c as usize) {
                NONE
            } else if let Some(hint) = self.profiles.hinted(profile, c as usize, self.clauses) {
                hint
            } else if k < 2 {
                // one disjunct leaves the pick within it, which is the bound's
                self.pick as u32
            } else {
                let met = (0..k.min(64)).find(|&i| {
                    let d = self.named[from + i];
                    d != NONE
                        && above[d as usize / 64] >> (d % 64) & 1 == 1
                        && self.usable(c, i)
                        && !self.refuted(set, c, i)
                        && !self.shunned(c, i)
                });
                match met {
                    Some(i) => i as u32,
                    None => self.first(set, ruled, c),
                }
            };
            s.push(cur, j)?;
            if j == NONE || k == 0 {
                continue;
            }
            // the pick of a right side of one disjunct names no other disjunct
            let chosen = if k < 2 { 0 } else { j as usize };
            let Some(&d) = self.named[from..from + k].get(chosen) else {
                continue;
            };
            if d == NONE {
                continue;
            }
            let row = &self.rows.above[d as usize];
            if !s.spend(1 + row.len())? {
                within = false;
                break;
            }
            for &m in std::iter::once(&d).chain(row.iter()) {
                let word = &mut above[m as usize / 64];
                if *word >> (m % 64) & 1 == 0 {
                    *word |= 1 << (m % 64);
                    s.push(nodes, m)?;
                }
            }
            if !self.follow {
                continue;
            }
            let codes = &self.profiles.sets[self.profiles.node[d as usize] as usize];
            let start = codes.partition_point(|&code| (code as usize) < self.base);
            if !s.spend(codes.len() - start)? {
                within = false;
                break;
            }
            for &code in &codes[start..] {
                let r = code as usize - self.base;
                let word = &mut ruled[r / 64];
                if *word >> (r % 64) & 1 == 0 {
                    *word |= 1 << (r % 64);
                    s.push(marked, r as u32)?;
                }
            }
        }
        // clear what the profile marked
        for m in nodes.drain(..) {
            above[m as usize / 64] &= !(1 << (m % 64));
        }
        for r in marked.drain(..) {
            ruled[r as usize / 64] &= !(1 << (r % 64));
        }
        Ok(within)
    }
}

/// The pick that [`strengthened`] takes for the choice `j` of a right side of `k`
/// disjuncts in the bound of `pick`: disjunct `j`, and the bound's pick within it. A
/// right side of one disjunct has no disjunct to choose, so `j` is its pick within the
/// disjunct, which a hint or the bound names, and a hint's pick stays the hint's in
/// every bound.
fn turn(j: u32, k: usize, pick: usize) -> usize {
    if k < 2 {
        j as usize
    } else {
        j as usize + k * pick
    }
}

/// What the picks of one profile mark: the nodes at and above its picks and the
/// disjuncts that those rule out, one bit each, and the bits that are set.
struct Marks {
    above: Vec<u64>,
    nodes: Vec<u32>,
    ruled: Vec<u64>,
    codes: Vec<u32>,
}

/// The axioms of one pick of a bound whose profiles take picks of their own: each
/// profile below the guard of the disjunct that [`Picks::of`] chose for it, each guarded
/// clause strengthened to each disjunct that a profile chose under the guard of that
/// disjunct, each assertion's clause strengthened to the disjunct of its individual's
/// profile, and each axiom that is not read as clauses strengthened as an upper bound of
/// [`super`] strengthens it. Every profile is below a guard of each right side that it
/// is not exempt from, and each guard has its strengthened clauses, so the bound is an
/// upper bound whatever the picks are. The second value is the most picks that a clause
/// or an axiom chose from. `None` when a strengthened axiom is not Horn and past the
/// call's bounds.
#[allow(clippy::too_many_arguments)]
pub(super) fn assigned(
    triggers: &[&K],
    clauses: &Clauses,
    profiles: &Profiles,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    sites: Option<&Sites>,
    pick: usize,
    shun: Option<&[u64]>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let bottom = rows.bottom as usize;
    let mut owned = Vec::new();
    let mut width = 1;
    let mut filler = Filler {
        fill: Fill {
            tax,
            profiles,
            bottom,
            left: 0,
            sites,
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
            unions: 0,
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
    let n = clauses.rights.len();
    let mut complements = Complements::default();
    // the right sides that a clause other than an assertion's has, which have a guard
    s.grow(n * (1 + size_of::<u32>() + 2 * size_of::<u64>()))?;
    let mut used = vec![false; n];
    for clause in &clauses.open {
        if clause.of().is_none() {
            used[clause.right as usize] = true;
        }
    }
    let mut live: Vec<u32> = Vec::new();
    let mut at: Vec<u32> = Vec::new();
    let mut named: Vec<u32> = Vec::new();
    let mut usable = vec![0u64; n];
    // the disjuncts that are below a class to avoid
    let mut shunned = vec![0u64; n];
    let marked = |x: u32| {
        shun.is_some_and(|bits| {
            bits.get(x as usize / 64)
                .is_some_and(|w| w >> (x % 64) & 1 == 1)
        })
    };
    s.reserve(&mut at, n)?;
    for (c, right) in clauses.rights.iter().enumerate() {
        if named.len().saturating_add(right.len()) >= NONE as usize {
            return Ok(None);
        }
        at.push(named.len() as u32);
        if used[c] && !profiles.settled[c] {
            s.push(&mut live, c as u32)?;
        }
        for (j, d) in right.iter().enumerate() {
            let node = match d {
                C::Class(k) => tax
                    .node_of(k)
                    .map(|x| x as u32)
                    .filter(|&x| x != rows.top && x != rows.bottom),
                _ => None,
            };
            s.push(&mut named, node.unwrap_or(NONE))?;
            // every disjunct is charged, the ones past the bits of a right side too
            if !s.spend(1)? {
                return Ok(None);
            }
            if j >= 64 {
                continue;
            }
            if let Some(x) = node
                && shun.is_some()
            {
                let above = &rows.above[x as usize];
                if !s.spend(1 + above.len())? {
                    return Ok(None);
                }
                if marked(x) || above.iter().any(|&m| marked(m)) {
                    shunned[c] |= 1 << j;
                }
            }
            // whether a pick strengthens a clause to the disjunct
            let mut rw = Rewrite {
                up: true,
                pick: 0,
                common: None,
                left: EXPR_NODES,
                width: 0,
                unions: 0,
            };
            let below = rw.expr(d, true);
            if !s.spend(1 + EXPR_NODES - rw.left)? {
                return Ok(None);
            }
            if let Some(below) = below {
                let mut left = EXPR_NODES;
                let below = complements.below(below, false, &mut left, s)?;
                if !s.spend(1 + EXPR_NODES - left)? {
                    return Ok(None);
                }
                if horn(&K::SubClassOf(C::Class(all()), below), s)? {
                    usable[c] |= 1 << j;
                }
            }
        }
    }
    let picks = Picks {
        clauses,
        profiles,
        rows,
        live: &live,
        at: &at,
        named: &named,
        usable: &usable,
        shunned: &shunned,
        base: n + clauses.hints.len(),
        pick,
        follow: pick % 2 == 1,
    };
    let count = profiles.sets.len();
    let each = live.len();
    if count.saturating_mul(each) > PROFILE_AXIOMS {
        return Ok(None);
    }
    let mut choice: Vec<u32> = Vec::new();
    s.reserve(&mut choice, count * each)?;
    let words = |n: usize| n.div_ceil(64);
    s.grow((words(tax.nodes().len()) + words(clauses.refutable.len())) * size_of::<u64>())?;
    let mut marks = Marks {
        above: vec![0u64; words(tax.nodes().len())],
        nodes: Vec::new(),
        ruled: vec![0u64; words(clauses.refutable.len())],
        codes: Vec::new(),
    };
    let mut cur = Vec::new();
    for k in 0..count as u32 {
        if !picks.of(k, &mut cur, &mut marks, s)? {
            return Ok(None);
        }
        choice.extend_from_slice(&cur);
    }
    // the guard of each disjunct that a profile chose
    let mut chosen: Vec<(u32, u32)> = Vec::new();
    let mut axioms = 0usize;
    for (x, &c) in live.iter().enumerate() {
        if !s.spend(count)? {
            return Ok(None);
        }
        width = width.max(clauses.rights[c as usize].len());
        let first = choice.get(x).copied().unwrap_or(NONE);
        if first != NONE && (0..count).all(|k| choice[k * each + x] == first) {
            // one class that every profile is below
            keep(
                &mut owned,
                K::SubClassOf(C::Class(all()), C::Class(guard_of(c as usize, first))),
                s,
            )?;
            s.push(&mut chosen, (c, first))?;
            continue;
        }
        for k in 0..count {
            let j = choice[k * each + x];
            if j == NONE {
                continue;
            }
            axioms += 1;
            if axioms > PROFILE_AXIOMS {
                return Ok(None);
            }
            keep(
                &mut owned,
                K::SubClassOf(
                    C::Class(profile(k as u32)),
                    C::Class(guard_of(c as usize, j)),
                ),
                s,
            )?;
            s.push(&mut chosen, (c, j))?;
        }
    }
    sort(&mut chosen, s.limits)?;
    chosen.dedup();
    for clause in &clauses.open {
        let c = clause.right;
        if profiles.settled[c as usize] {
            continue;
        }
        let disjuncts = &clauses.rights[c as usize];
        let k = disjuncts.len().max(1);
        if let Some(name) = clause.of() {
            let Ok(i) = individuals.binary_search_by(|n| n.as_str().cmp(name.as_str())) else {
                return Ok(None);
            };
            let profile = profiles.individual[i];
            if profiles.exempt(profile, c as usize) {
                continue;
            }
            let j = match live.binary_search(&c) {
                Ok(x) => choice[profile as usize * each + x],
                Err(_) => match profiles.hinted(profile, c as usize, clauses) {
                    Some(hint) => hint,
                    None if k < 2 => pick as u32,
                    None => {
                        if !s.spend(1 + k)? {
                            return Ok(None);
                        }
                        picks.first(&profiles.sets[profile as usize], &[], c)
                    }
                },
            };
            let Some((ax, picks)) = strengthened(
                clause,
                disjuncts,
                turn(j, k, pick),
                guard_of(c as usize, j),
                Some(&mut complements),
                s,
            )?
            else {
                return Ok(None);
            };
            width = width.max(picks);
            match filler.axiom(&ax, &mut owned)? {
                Some(false) => keep(&mut owned, ax, s)?,
                Some(true) => {}
                None => return Ok(None),
            }
            continue;
        }
        let from = chosen.partition_point(|&(right, _)| right < c);
        for &(right, j) in &chosen[from..] {
            if right != c {
                break;
            }
            let Some((ax, picks)) = strengthened(
                clause,
                disjuncts,
                turn(j, k, pick),
                guard_of(c as usize, j),
                Some(&mut complements),
                s,
            )?
            else {
                return Ok(None);
            };
            width = width.max(picks);
            match filler.axiom(&ax, &mut owned)? {
                Some(false) => keep(&mut owned, ax, s)?,
                Some(true) => {}
                None => return Ok(None),
            }
        }
    }
    // each class of a complement is disjoint from what it complements
    for ax in complements.stated {
        s.push(&mut owned, ax)?;
    }
    Ok(Some((owned, width)))
}

/// The named classes that the individuals without a name are asserted in, as sorted
/// pairs of the place of an individual in `nameless` and a node of `tax`. `None` past
/// the call's bound on rows.
pub(super) fn asserted<'a>(
    axioms: impl Iterator<Item = &'a K>,
    nameless: &[&Individual],
    tax: &Taxonomy,
    s: &Scratch<'_>,
) -> Result<Option<Vec<(u32, u32)>>, Error> {
    let mut out = Vec::new();
    if nameless.is_empty() {
        return Ok(Some(out));
    }
    for ax in axioms {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::ClassAssertion(C::Class(k), i @ Individual::Anonymous(_)) = ax
            && let Ok(at) = nameless.binary_search(&i)
            && let Some(n) = tax.node_of(k)
        {
            s.push(&mut out, (at as u32, n as u32))?;
        }
    }
    sort(&mut out, s.limits)?;
    out.dedup();
    Ok(Some(out))
}
