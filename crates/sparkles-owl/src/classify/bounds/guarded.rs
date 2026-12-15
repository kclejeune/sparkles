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

/// The class that coalesces multiple complement fillers over one object property.
fn coalesced(n: u32) -> Class {
    Class::new(format!("{OURS}u{n}"))
}

/// The profile class for a coalesced successor whose parent already witnesses one inverse role.
fn skip_profile(n: u32) -> Class {
    Class::new(format!("{OURS}q{n}"))
}

/// The index `n` of a complement class made by [`complement`].
fn complement_id(iri: &str) -> Option<usize> {
    iri.strip_prefix(OURS)
        .and_then(|rest| rest.strip_prefix('n'))
        .and_then(|id| id.parse().ok())
}

/// The probe of a named class, and of `owl:Thing` the profile of no exemption.
pub(super) fn probe(c: &str) -> String {
    if c == crate::vocab::OWL_THING {
        format!("{OURS}p0")
    } else {
        format!("{OURS}c:{c}")
    }
}

pub(super) fn probe_len(c: &str) -> usize {
    OURS.len()
        + 2
        + if c == crate::vocab::OWL_THING {
            0
        } else {
            c.len()
        }
}

/// Writes [`probe`] into a reusable caller buffer to avoid per-class heap allocations.
pub(super) fn probe_into<'a>(c: &str, buf: &'a mut String) -> &'a str {
    buf.clear();
    buf.push_str(OURS);
    if c == crate::vocab::OWL_THING {
        buf.push_str("p0");
    } else {
        buf.push_str("c:");
        buf.push_str(c);
    }
    buf.as_str()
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
pub(super) fn nameless<'a>(
    ax: &'a K,
    scan: &mut TerminologyScan<'_>,
    f: &mut impl FnMut(&'a Individual) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut one = |i: &'a Individual| {
        scan.step()?;
        #[cfg(test)]
        tests::SECONDARY_VISITS.set(tests::SECONDARY_VISITS.get() + 1);
        if matches!(i, Individual::Anonymous(_)) {
            f(i)?;
        }
        Ok(())
    };
    match ax {
        K::ClassAssertion(_, i)
        | K::DataPropertyAssertion(_, i, _)
        | K::NegativeDataPropertyAssertion(_, i, _) => one(i),
        K::ObjectPropertyAssertion(_, a, b) | K::NegativeObjectPropertyAssertion(_, a, b) => {
            one(a)?;
            one(b)
        }
        K::SameIndividual(is) => is.iter().try_for_each(one),
        K::DifferentIndividuals(is) => is.iter().try_for_each(one),
        _ => Ok(()),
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
                    || matches!(c, C::ObjectOneOf(is) if (2..=64).contains(&is.len()))
            });
            if let Some(at) = at {
                match r.swap_remove(at) {
                    C::ObjectUnionOf(cs) => r.extend(cs),
                    C::ObjectOneOf(is) => {
                        for i in is {
                            r.push(C::ObjectOneOf([i].into_iter().collect()));
                        }
                    }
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
                shun: None,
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
    /// nodes of `L⁺` whose classes take `X ⊑ P_k` directly in `U` instead of allocating a
    /// probe class `X°`, because no individual or descendant with a different profile sits
    /// below them in `L⁺`
    pub(super) direct: Vec<bool>,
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
    plain: &[&K],
    triggers: &[&K],
    tax: &Taxonomy,
    rows: &Closure,
    types: &[u64],
    individuals: usize,
    allow_direct: bool,
    clauses: &Clauses,
    refute: &[(u32, u32)],
    refute_ind: &[(u32, u32)],
    asserted: &[(u32, u32)],
    valued: &[(u32, u32)],
    s: &Scratch<'_>,
) -> Result<Option<Profiles>, Error> {
    let horn_axioms = clauses.horn.as_slice();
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
    let mut global_refute: Vec<u32> = Vec::new();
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
        if n == rows.top {
            s.push(&mut global_refute, (base + r as usize) as u32)?;
        } else if n != rows.bottom {
            s.push(&mut at, (n, (base + r as usize) as u32))?;
            holds[n as usize] = true;
        }
    }
    sort(&mut global_refute, s.limits)?;
    global_refute.dedup();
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
    let base_profile: Box<[u32]> = global_refute.as_slice().into();
    s.grow(2 * (base_profile.len() * size_of::<u32>() + 4 * size_of::<usize>()))?;
    s.push(&mut sets, base_profile.clone())?;
    index.insert(base_profile, 0);
    let mut intern =
        |set: &mut Vec<u32>, sets: &mut Vec<Box<[u32]>>| -> Result<Option<u32>, Error> {
            for &code in &global_refute {
                s.push(set, code)?;
            }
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
            if set.as_slice() == sets[0].as_ref() {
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
    let mut ri = 0;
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
        while let Some(&(at, r)) = refute_ind.get(ri) {
            if at as u64 != i {
                break;
            }
            ri += 1;
            if !s.spend(1)? {
                return Ok(None);
            }
            s.push(&mut set, (base + r as usize) as u32)?;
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
    s.grow(nodes)?;
    let mut direct = vec![allow_direct; nodes];
    if allow_direct {
        direct[rows.bottom as usize] = false;
        direct[rows.top as usize] = false;
        for (x, n) in tax.nodes().iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if n.classes.is_empty()
                || n.classes
                    .iter()
                    .any(|c| ours(c.as_str()) || c.as_str() == crate::vocab::OWL_THING)
            {
                direct[x] = false;
            }
        }
        // Any node (or ancestor) that is a type of an individual keeps probes so it never
        // pulls extra guards onto an individual.
        for &p in types {
            let x = (p & u32::MAX as u64) as usize;
            if x >= nodes || x == rows.bottom as usize {
                continue;
            }
            direct[x] = false;
            let above = &rows.above[x];
            if !s.spend(1 + above.len())? {
                return Ok(None);
            }
            for &a in above.iter() {
                direct[a as usize] = false;
            }
        }
        for &(_, x) in asserted {
            let x = x as usize;
            if x >= nodes || x == rows.bottom as usize {
                continue;
            }
            direct[x] = false;
            let above = &rows.above[x];
            if !s.spend(1 + above.len())? {
                return Ok(None);
            }
            for &a in above.iter() {
                direct[a as usize] = false;
            }
        }
        // Any node with a subclass (including `site(s)`) that has a different profile
        // keeps probes so it never forces extra guards onto that subclass.
        for (y, &py) in node.iter().enumerate() {
            if y == rows.bottom as usize {
                continue;
            }
            let above = &rows.above[y];
            if !s.spend(1 + above.len())? {
                return Ok(None);
            }
            for &a in above.iter() {
                if node[a as usize] != py {
                    direct[a as usize] = false;
                }
            }
        }
        // When inverse/symmetric object properties are present, keep probes on named fillers
        // of `∀p.F` (and their ancestors) so `skip_profile` successors that receive `F` via
        // `∀p.F` do not inherit the full un-skipped `profile(F)` directly from `F ⊑ P_F`.
        let has_inv = plain
            .iter()
            .copied()
            .chain(triggers.iter().copied())
            .chain(horn_axioms.iter())
            .any(|ax| {
                matches!(
                    ax,
                    K::InverseObjectProperties(_, _) | K::SymmetricObjectProperty(_)
                )
            });
        if has_inv {
            let clear_node = |fk: &Class, direct: &mut [bool]| -> Result<bool, Error> {
                if let Some(nf) = tax.node_of(fk)
                    && nf < nodes
                    && nf != rows.bottom as usize
                    && nf != rows.top as usize
                    && direct[nf]
                {
                    direct[nf] = false;
                    let above = &rows.above[nf];
                    if !s.spend(1 + above.len())? {
                        return Ok(false);
                    }
                    for &a in above.iter() {
                        direct[a as usize] = false;
                    }
                }
                Ok(true)
            };
            let visit = |rhs: &C, direct: &mut [bool]| -> Result<bool, Error> {
                let mut stack = vec![rhs];
                let mut steps = 0usize;
                while let Some(cur) = stack.pop() {
                    steps += 1;
                    if steps > 32 {
                        break;
                    }
                    match cur {
                        C::ObjectIntersectionOf(cs) => stack.extend(cs.iter()),
                        C::ObjectAllValuesFrom(_, f) => {
                            if let C::Class(fk) = f.as_ref()
                                && !clear_node(fk, direct)?
                            {
                                return Ok(false);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(true)
            };
            for ax in plain
                .iter()
                .copied()
                .chain(triggers.iter().copied())
                .chain(horn_axioms.iter())
            {
                if !s.spend(1)? {
                    return Ok(None);
                }
                match ax {
                    K::SubClassOf(_, r) => {
                        if !visit(r, &mut direct)? {
                            return Ok(None);
                        }
                    }
                    K::EquivalentClasses(cs) => {
                        for c in cs {
                            if !visit(c, &mut direct)? {
                                return Ok(None);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(Some(Profiles {
        sets,
        node,
        individual,
        nameless,
        settled,
        direct,
    }))
}

impl Profiles {
    pub(super) fn count(&self) -> usize {
        self.sets.len()
    }

    pub(super) fn of_node(&self, n: usize) -> u32 {
        self.node[n]
    }

    pub(super) fn of_individual(&self, i: usize) -> u32 {
        self.individual[i]
    }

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
    /// the `ObjectComplementOf(E)` expression that each complement class stands for
    comp_origins: &'a [C],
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
        {
            let site_id = sites.of(p, was).or_else(|| {
                if let C::Class(k) = was
                    && let Some(id) = complement_id(k.as_str())
                    && let Some(orig) = self.comp_origins.get(id)
                {
                    sites.of(p, orig)
                } else {
                    None
                }
            });
            if let Some(n) = site_id
                && let Some(node) = self.tax.node_of(&site(n))
            {
                // a restriction whose class the witness run proved empty makes no element
                if node == self.bottom {
                    return f;
                }
                return and(vec![f, C::Class(profile(self.profiles.node[node]))]);
            }
        }
        match &f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => C::Class(profile(0)),
            // the class of a complement has no exemption, and its elements take every pick
            C::Class(k) if complement_id(k.as_str()).is_some() => {
                and(vec![f, C::Class(profile(0))])
            }
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING || ours(k.as_str()) => f,
            C::Class(k) => match self.tax.node_of(k) {
                // a class that the lower bound proved empty makes no element
                Some(n) if n == self.bottom => f,
                // a probe-free class carries its profile directly via `X ⊑ P_k`
                Some(n) if self.profiles.direct[n] => f,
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

/// Collects the object property expressions whose Horn existentials can interact with
/// functionality or upper-bound cardinality constraints (functional / inverse-functional
/// properties, properties appearing in positive at-most/exact restrictions, and all their
/// sub-properties).
pub(super) fn functional_existential_props<'a, 'm>(
    axioms: impl Iterator<Item = &'a K>,
    s: &Scratch<'m>,
) -> Result<Option<(BTreeSet<ObjectPropertyExpression>, Held<'m>)>, Error> {
    type PropRef<'a> = (&'a ObjectProperty, bool);
    fn prop_ref(p: &ObjectPropertyExpression) -> PropRef<'_> {
        match p {
            ObjectPropertyExpression::Property(prop) => (prop, false),
            ObjectPropertyExpression::InverseOf(prop) => (prop, true),
        }
    }
    fn prop_inv(p: PropRef<'_>) -> PropRef<'_> {
        (p.0, !p.1)
    }
    fn prop_owned(p: PropRef<'_>) -> ObjectPropertyExpression {
        if p.1 {
            ObjectPropertyExpression::InverseOf(p.0.clone())
        } else {
            ObjectPropertyExpression::Property(p.0.clone())
        }
    }
    fn collect_max<'a>(
        e: &'a C,
        pos: bool,
        left: &mut usize,
        seeds: &mut Vec<PropRef<'a>>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        let Some(next) = left.checked_sub(1) else {
            return Ok(());
        };
        *left = next;
        match e {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    collect_max(c, pos, left, seeds, s)?;
                }
            }
            C::ObjectComplementOf(c) => collect_max(c, !pos, left, seeds, s)?,
            C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                collect_max(f, pos, left, seeds, s)?;
            }
            C::ObjectMinCardinality(_, _, Some(f)) => collect_max(f, pos, left, seeds, s)?,
            C::ObjectMaxCardinality(_, p, f) => {
                if pos {
                    s.push(seeds, prop_ref(p))?;
                }
                if let Some(f) = f {
                    collect_max(f, !pos, left, seeds, s)?;
                }
            }
            C::ObjectExactCardinality(_, p, f) => {
                if pos {
                    s.push(seeds, prop_ref(p))?;
                }
                if let Some(f) = f {
                    collect_max(f, true, left, seeds, s)?;
                    collect_max(f, false, left, seeds, s)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    let mark = s.meter.mark();
    let res = (|| -> Result<Option<(BTreeSet<ObjectPropertyExpression>, usize)>, Error> {
        let mut sub_edges: FxHashMap<PropRef<'a>, Vec<PropRef<'a>>> = FxHashMap::default();
        let mut seeds: Vec<PropRef<'a>> = Vec::new();
        let mut eq_buf: Vec<PropRef<'a>> = Vec::new();
        let add_sub = |sub_edges: &mut FxHashMap<PropRef<'a>, Vec<PropRef<'a>>>,
                       sub: PropRef<'a>,
                       sup: PropRef<'a>|
         -> Result<(), Error> {
            let sub_inv = prop_inv(sub);
            let sup_inv = prop_inv(sup);
            let entry = s.hash_map_entry(sub_edges, sup)?;
            s.push(entry, sub)?;
            let inv_entry = s.hash_map_entry(sub_edges, sup_inv)?;
            s.push(inv_entry, sub_inv)?;
            Ok(())
        };
        for ax in axioms {
            if !s.spend(1)? {
                return Ok(None);
            }
            match ax {
                K::FunctionalObjectProperty(p) => s.push(&mut seeds, prop_ref(p))?,
                K::InverseFunctionalObjectProperty(p) => {
                    s.push(&mut seeds, prop_inv(prop_ref(p)))?
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                    add_sub(&mut sub_edges, prop_ref(a), prop_ref(b))?;
                }
                K::EquivalentObjectProperties(ps) => {
                    eq_buf.clear();
                    for p in ps.iter() {
                        s.push(&mut eq_buf, prop_ref(p))?;
                    }
                    for w in eq_buf.windows(2) {
                        add_sub(&mut sub_edges, w[0], w[1])?;
                        add_sub(&mut sub_edges, w[1], w[0])?;
                    }
                    if eq_buf.len() > 2 {
                        let last = eq_buf[eq_buf.len() - 1];
                        let first = eq_buf[0];
                        add_sub(&mut sub_edges, last, first)?;
                        add_sub(&mut sub_edges, first, last)?;
                    }
                }
                K::InverseObjectProperties(a, b) => {
                    let ar = prop_ref(a);
                    let bi = prop_inv(prop_ref(b));
                    add_sub(&mut sub_edges, ar, bi)?;
                    add_sub(&mut sub_edges, bi, ar)?;
                }
                K::SymmetricObjectProperty(p) => {
                    let pr = prop_ref(p);
                    add_sub(&mut sub_edges, pr, prop_inv(pr))?;
                }
                K::SubClassOf(l, r) => {
                    let mut left = EXPR_NODES;
                    collect_max(l, false, &mut left, &mut seeds, s)?;
                    collect_max(r, true, &mut left, &mut seeds, s)?;
                }
                K::EquivalentClasses(cs) => {
                    let mut left = EXPR_NODES;
                    for c in cs {
                        collect_max(c, false, &mut left, &mut seeds, s)?;
                        collect_max(c, true, &mut left, &mut seeds, s)?;
                    }
                }
                K::ClassAssertion(c, _)
                | K::ObjectPropertyDomain(_, c)
                | K::ObjectPropertyRange(_, c)
                | K::DataPropertyDomain(_, c) => {
                    let mut left = EXPR_NODES;
                    collect_max(c, true, &mut left, &mut seeds, s)?;
                }
                _ => {}
            }
        }
        let mut seen: FxHashSet<PropRef<'a>> = FxHashSet::default();
        let mut out: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
        let mut out_bytes = 0usize;
        let mut stack = seeds;
        while let Some(p) = stack.pop() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if s.hash_set_insert(&mut seen, p)? {
                let prev_tree = dl_reduce::btree_set_bytes::<ObjectPropertyExpression>(out.len());
                let next_tree =
                    dl_reduce::btree_set_bytes::<ObjectPropertyExpression>(out.len() + 1);
                let add = next_tree
                    .saturating_sub(prev_tree)
                    .saturating_add(p.0.as_str().len());
                s.grow(add)?;
                out_bytes = out_bytes.saturating_add(add);
                out.insert(prop_owned(p));
                if let Some(subs) = sub_edges.get(&p) {
                    for &q in subs {
                        if !seen.contains(&q) {
                            s.push(&mut stack, q)?;
                        }
                    }
                }
            }
        }
        Ok(Some((out, out_bytes)))
    })();
    let kept = match &res {
        Ok(Some((_, bytes))) => *bytes,
        _ => 0,
    };
    s.meter.settle(mark, 0, kept);
    res.map(|opt| opt.map(|(out, bytes)| (out, Held::from_bytes(s.meter, bytes))))
}

/// Takes the Horn axioms with an existential restriction that makes an element, and
/// reads each as its clauses. A clause `⊓left ⊑ ∃R.F` over a class or a conjunction of
/// classes, and with `any` over a filler of any form, joins the guarded clauses, so that
/// the bound applies it only to an element that no known successor exempts, and the
/// other clauses join the Horn clauses. When `only_props` is `Some(set)`, only clauses
/// whose existential property `R` is in `set` are guarded. The axioms that keep their
/// form go to `kept`. `None` past the call's bounds.
pub(super) fn elect<'a>(
    axioms: impl Iterator<Item = &'a K>,
    clauses: &mut Clauses,
    kept: &mut Vec<&'a K>,
    any: bool,
    only_props: Option<&BTreeSet<ObjectPropertyExpression>>,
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
                [C::ObjectSomeValuesFrom(p, f)] => {
                    only_props.is_none_or(|set| set.contains(p))
                        && match f.as_ref() {
                            C::Class(k) => k.as_str() != crate::vocab::OWL_NOTHING,
                            C::ObjectIntersectionOf(cs) => {
                                any || cs.iter().all(|c| matches!(c, C::Class(_)))
                            }
                            _ => any,
                        }
                }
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
    /// `ObjectComplementOf(E)` for each complement class id, so [`Fill::made`] can look
    /// up the witness site registered for `∃p.¬E`
    origins: Vec<C>,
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
        // the index and origins hold the expression and a node of its map
        let orig = C::ObjectComplementOf(Box::new(e.clone()));
        s.grow(
            2 * (size_of::<C>() + dl_reduce::ce_retained_bytes(e)) + 4 * size_of::<[usize; 2]>(),
        )?;
        self.index.insert(e.clone(), n);
        s.push(&mut self.origins, orig)?;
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
            C::ObjectComplementOf(c) if inside => {
                if let C::ObjectComplementOf(inner) = c.as_ref() {
                    return self.below((**inner).clone(), inside, left, s);
                }
                match self.class(&c, s)? {
                    Some(class) => class,
                    None => C::ObjectComplementOf(c),
                }
            }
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
        shun: None,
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

/// Specializes guarded existential clauses `L ⊑ ∃p.F` for subclasses `A ⊑ L` that also
/// carry universal restrictions `A ⊑ ∀p.G`:
/// - When `G` is Horn, `O ⊨ A ⊑ ∃p.(F ⊓ G)` is emitted as a Horn axiom for `L⁺` and `U`,
///   giving `A`'s successor its own witness site under `F ⊓ G` and exempting `A` from
///   `L ⊑ ∃p.F`.
/// - When `G` is an enumeration `ObjectOneOf({a_1, …, a_k})` or union `D_1 ⊔ … ⊔ D_k`
///   (`2 <= k <= 16`) with Horn members, `O ⊨ A ⊑ ∃p.(F ⊓ D_1) ⊔ … ⊔ ∃p.(F ⊓ D_k)` is
///   added as a guarded clause, together with `A ⊑ W_{orig}` in `extra_witness` so `A` is
///   exempt from the parent `L ⊑ ∃p.F` clause (since any element of `A` satisfies the
///   stronger specialized clause and hence `∃p.F`).
pub(super) type SpecializeOut = (Vec<K>, Vec<K>);
pub(super) type RefutationTables = (Vec<(u32, u32)>, Vec<(u32, u32)>);
type DiffInds = (Vec<(u32, u32)>, Vec<u32>);
type CardEntry = (AllSubj, u32, Option<C>);
type CardMap = BTreeMap<ObjectPropertyExpression, Vec<CardEntry>>;

#[allow(clippy::too_many_arguments)]
pub(super) fn specialize_existentials(
    plain: &[&K],
    triggers: &[&K],
    clauses: &mut Clauses,
    low_tax: &Taxonomy,
    low_rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    s: &Scratch<'_>,
) -> Result<Option<SpecializeOut>, Error> {
    const MAX_SPECS: usize = 2048;
    // Properties with `>= 2` unconditional `⊤ ⊑ … ⊔ ∃p.¬B` clauses are coalesced in
    // `assigned` with target-profile refinement and inverse back-witnesses; skipping un-guarded
    // `extra_horn` specialization of `L ⊑ ∃p.owl:Thing` on those properties prevents duplicate
    // existentials from bypassing `skip_profile`.
    let mut uncond_comp_counts: BTreeMap<ObjectPropertyExpression, usize> = BTreeMap::new();
    for clause in &clauses.open {
        if clause.left.is_empty() && clause.of().is_none() {
            for d in &clauses.rights[clause.right as usize] {
                if let C::ObjectSomeValuesFrom(p, inner) = d
                    && let C::ObjectComplementOf(e) = inner.as_ref()
                    && !matches!(e.as_ref(), C::ObjectComplementOf(_))
                {
                    *uncond_comp_counts.entry(p.clone()).or_insert(0) += 1;
                }
            }
        }
    }
    let mut coalesced_props: BTreeSet<ObjectPropertyExpression> = BTreeSet::new();
    for (p, cnt) in uncond_comp_counts {
        if cnt >= 2 {
            coalesced_props.insert(p);
        }
    }
    // Collect elected existential clauses `L ⊑ ∃p.F` where `L` is a named class.
    let mut exists_by_prop: BTreeMap<ObjectPropertyExpression, Vec<(u32, usize, C)>> =
        BTreeMap::new();
    for clause in &clauses.open {
        let c = clause.right as usize;
        if let [C::Class(lk)] = clause.left.as_slice()
            && let [C::ObjectSomeValuesFrom(p, f)] = clauses.rights[c].as_slice()
            && let Some(ln) = low_tax.node_of(lk)
        {
            let ln = ln as u32;
            if ln != low_rows.bottom {
                s.grow(size_of::<(u32, usize, C)>() + dl_reduce::ce_retained_bytes(f))?;
                exists_by_prop
                    .entry(p.clone())
                    .or_default()
                    .push((ln, c, (**f).clone()));
            }
        }
    }
    if exists_by_prop.is_empty() {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    // Collect `A ⊑ ∀p.G` and `A ⊑ ∃p.{ind}` on properties that have an elected existential clause.
    let mut univ_by_ap: BTreeMap<(u32, ObjectPropertyExpression), Vec<C>> = BTreeMap::new();
    let mut has_val_by_p: BTreeMap<ObjectPropertyExpression, Vec<(u32, u32)>> = BTreeMap::new();
    let mut collect_rhs = |a: u32, rhs: &C| -> Result<bool, Error> {
        let mut stack = vec![rhs];
        let mut steps = 0usize;
        while let Some(e) = stack.pop() {
            steps += 1;
            if steps > 64 {
                break;
            }
            match e {
                C::ObjectIntersectionOf(cs) => {
                    for c in cs {
                        stack.push(c);
                    }
                }
                C::ObjectAllValuesFrom(p, g)
                    if exists_by_prop.contains_key(p) && !is(g, crate::vocab::OWL_THING) =>
                {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    s.grow(size_of::<C>() + dl_reduce::ce_retained_bytes(g))?;
                    univ_by_ap
                        .entry((a, p.clone()))
                        .or_default()
                        .push((**g).clone());
                }
                C::ObjectHasValue(p, Individual::Named(ind)) if exists_by_prop.contains_key(p) => {
                    if let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(ind.as_str()))
                    {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.grow(size_of::<(u32, u32)>())?;
                        has_val_by_p
                            .entry(p.clone())
                            .or_default()
                            .push((a, idx as u32));
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    };
    let node_of = |k: &Class| {
        low_tax
            .node_of(k)
            .map(|n| n as u32)
            .filter(|&n| n != low_rows.top && n != low_rows.bottom)
    };
    for ax in plain
        .iter()
        .copied()
        .chain(clauses.horn.iter())
        .chain(triggers.iter().copied())
    {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::SubClassOf(C::Class(k), r) => {
                if let Some(a) = node_of(k)
                    && !collect_rhs(a, r)?
                {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if let C::Class(k) = c
                        && let Some(a) = node_of(k)
                    {
                        for other in cs {
                            if !std::ptr::eq(c, other) && !collect_rhs(a, other)? {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if univ_by_ap.is_empty() {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    let mut extra_horn: Vec<K> = Vec::new();
    let mut extra_witness: Vec<K> = Vec::new();
    struct HornSpec {
        a_node: u32,
        a_class: Class,
        p: ObjectPropertyExpression,
        l_node: u32,
        c_orig: usize,
        f: C,
        horn_gs: Vec<C>,
        ex: C,
    }
    let mut horn_specs: Vec<HornSpec> = Vec::new();
    let mut specs = 0usize;
    for ((a_node, p), gs) in univ_by_ap {
        if specs >= MAX_SPECS {
            break;
        }
        let Some(a_class) = low_tax.node(a_node as usize).classes.first() else {
            continue;
        };
        let Some(ex_list) = exists_by_prop.get(&p) else {
            continue;
        };
        // Partition `gs` into Horn conjuncts and at most one finite disjunction/enumeration
        // (intersecting multiple `ObjectOneOf`s into one).
        let mut horn_gs: Vec<C> = Vec::new();
        let mut one_of: Option<BTreeSet<Individual>> = None;
        let mut union_gs: Option<Vec<C>> = None;
        let mut usable = true;
        for g in gs {
            match g {
                C::ObjectOneOf(is) if !is.is_empty() => {
                    one_of = Some(match one_of {
                        None => is,
                        Some(prev) => prev.intersection(&is).cloned().collect(),
                    });
                }
                C::ObjectUnionOf(ds) if (2..=16).contains(&ds.len()) => {
                    if union_gs.is_some() {
                        usable = false;
                        break;
                    }
                    union_gs = Some(ds.into_iter().collect());
                }
                other => {
                    if horn(&K::SubClassOf(C::Class(a_class.clone()), other.clone()), s)? {
                        horn_gs.push(other);
                    } else {
                        usable = false;
                        break;
                    }
                }
            }
        }
        if !usable {
            continue;
        }
        let disj: Option<Vec<C>> = match (one_of, union_gs) {
            (Some(is), None) if is.is_empty() => continue,
            (Some(is), None) if is.len() == 1 => {
                horn_gs.push(C::ObjectOneOf(is));
                None
            }
            (Some(is), None) if is.len() <= 16 => Some(
                is.into_iter()
                    .map(|i| C::ObjectOneOf([i].into_iter().collect()))
                    .collect(),
            ),
            (Some(_), _) => continue,
            (None, Some(ds)) => Some(ds),
            (None, None) => None,
        };
        for (l_node, c_orig, f) in ex_list {
            if specs >= MAX_SPECS {
                break;
            }
            if !s.spend(1)? {
                return Ok(None);
            }
            if !low_rows.has(a_node, *l_node) {
                continue;
            }
            if let Some(ds) = &disj {
                let mut right_disjuncts: Vec<C> = Vec::with_capacity(ds.len());
                let mut all_horn = true;
                for d in ds {
                    let mut parts = Vec::with_capacity(2 + horn_gs.len());
                    parts.push(f.clone());
                    parts.extend(horn_gs.iter().cloned());
                    parts.push(d.clone());
                    let ex = C::ObjectSomeValuesFrom(p.clone(), Box::new(and(parts)));
                    if !horn(&K::SubClassOf(C::Class(a_class.clone()), ex.clone()), s)? {
                        all_horn = false;
                        break;
                    }
                    right_disjuncts.push(ex);
                }
                if all_horn && right_disjuncts.len() >= 2 {
                    if !clauses.open(vec![C::Class(a_class.clone())], right_disjuncts, s)? {
                        return Ok(None);
                    }
                    keep(
                        &mut extra_witness,
                        K::SubClassOf(C::Class(a_class.clone()), C::Class(witness(*c_orig))),
                        s,
                    )?;
                    specs += 1;
                }
            } else if !horn_gs.is_empty() {
                if coalesced_props.contains(&p) && is(f, crate::vocab::OWL_THING) {
                    continue;
                }
                // Skip if `f` already implies every `g` in `horn_gs`.
                let redundant = horn_gs.iter().all(|g| {
                    if g == f {
                        return true;
                    }
                    if let (C::Class(kf), C::Class(kg)) = (f, g)
                        && let (Some(nf), Some(ng)) = (low_tax.node_of(kf), low_tax.node_of(kg))
                    {
                        return low_rows.has(nf as u32, ng as u32);
                    }
                    false
                });
                if redundant {
                    continue;
                }
                let mut parts = Vec::with_capacity(1 + horn_gs.len());
                if !is(f, crate::vocab::OWL_THING) {
                    parts.push(f.clone());
                }
                parts.extend(horn_gs.iter().cloned());
                let ex = C::ObjectSomeValuesFrom(p.clone(), Box::new(and(parts)));
                let ax = K::SubClassOf(C::Class(a_class.clone()), ex.clone());
                if horn(&ax, s)? {
                    s.grow(size_of::<HornSpec>() + dl_reduce::ce_retained_bytes(&ex))?;
                    horn_specs.push(HornSpec {
                        a_node,
                        a_class: a_class.clone(),
                        p: p.clone(),
                        l_node: *l_node,
                        c_orig: *c_orig,
                        f: f.clone(),
                        horn_gs: horn_gs.clone(),
                        ex,
                    });
                    specs += 1;
                }
            }
        }
    }
    if !horn_specs.is_empty() {
        let implies_all = |sub_gs: &[C], sup_gs: &[C]| -> bool {
            sup_gs.iter().all(|ga| {
                sub_gs.iter().any(|gb| {
                    if gb == ga {
                        return true;
                    }
                    if let (C::Class(kb), C::Class(ka)) = (gb, ga)
                        && let (Some(nb), Some(na)) = (low_tax.node_of(kb), low_tax.node_of(ka))
                    {
                        return low_rows.has(nb as u32, na as u32);
                    }
                    false
                })
            })
        };
        let mut by_key: BTreeMap<(u32, &ObjectPropertyExpression), Vec<usize>> = BTreeMap::new();
        for (idx, hs) in horn_specs.iter().enumerate() {
            by_key.entry((hs.l_node, &hs.p)).or_default().push(idx);
        }
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); horn_specs.len()];
        for group in by_key.values() {
            if group.len() < 2 {
                continue;
            }
            for &i in group {
                let a = &horn_specs[i];
                for &j in group {
                    if i == j {
                        continue;
                    }
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    let b = &horn_specs[j];
                    if b.a_node != a.a_node
                        && b.f == a.f
                        && low_rows.has(b.a_node, a.a_node)
                        && implies_all(&b.horn_gs, &a.horn_gs)
                    {
                        children[i].push(j);
                    }
                }
            }
        }
        let ind_satisfies = |ind_idx: u32, e: &C| -> bool {
            if is(e, crate::vocab::OWL_THING) {
                return true;
            }
            if let C::Class(k) = e
                && let Some(n) = low_tax.node_of(k)
            {
                let pair = (ind_idx as u64) << 32 | n as u64;
                return low_types.binary_search(&pair).is_ok();
            }
            false
        };
        let mut hv_children: Vec<Vec<u32>> = vec![Vec::new(); horn_specs.len()];
        for (i, hs) in horn_specs.iter().enumerate() {
            if let Some(hvs) = has_val_by_p.get(&hs.p) {
                for &(a_hv, ind_idx) in hvs {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if a_hv != hs.a_node
                        && low_rows.has(a_hv, hs.a_node)
                        && ind_satisfies(ind_idx, &hs.f)
                        && hs.horn_gs.iter().all(|g| ind_satisfies(ind_idx, g))
                    {
                        hv_children[i].push(a_hv);
                    }
                }
                hv_children[i].sort_unstable();
                hv_children[i].dedup();
            }
        }
        for (i, hs) in horn_specs.iter().enumerate() {
            if children[i].is_empty() && hv_children[i].is_empty() {
                keep(
                    &mut extra_horn,
                    K::SubClassOf(C::Class(hs.a_class.clone()), hs.ex.clone()),
                    s,
                )?;
            } else {
                if !clauses.open(vec![C::Class(hs.a_class.clone())], vec![hs.ex.clone()], s)? {
                    return Ok(None);
                }
                let c_new = clauses.open.last().expect("just pushed").right as usize;
                keep(
                    &mut extra_witness,
                    K::SubClassOf(C::Class(hs.a_class.clone()), C::Class(witness(hs.c_orig))),
                    s,
                )?;
                for &j in &children[i] {
                    keep(
                        &mut extra_witness,
                        K::SubClassOf(
                            C::Class(horn_specs[j].a_class.clone()),
                            C::Class(witness(c_new)),
                        ),
                        s,
                    )?;
                }
                for &a_hv in &hv_children[i] {
                    if let Some(cls) = low_tax.node(a_hv as usize).classes.first() {
                        keep(
                            &mut extra_witness,
                            K::SubClassOf(C::Class(cls.clone()), C::Class(witness(c_new))),
                            s,
                        )?;
                        keep(
                            &mut extra_witness,
                            K::SubClassOf(C::Class(cls.clone()), C::Class(witness(hs.c_orig))),
                            s,
                        )?;
                    }
                }
            }
        }
    }
    // For `coalesced_props`, still exempt classes with `ObjectHasValue(p, ind)` from any
    // elected `L ⊑ ∃p.owl:Thing` so functional `ObjectHasValue` classes keep their own profile.
    for p in &coalesced_props {
        if let (Some(ex_list), Some(hvs)) = (exists_by_prop.get(p), has_val_by_p.get(p)) {
            for (l_node, c_orig, f) in ex_list {
                if !is(f, crate::vocab::OWL_THING) {
                    continue;
                }
                for &(a_hv, _) in hvs {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if low_rows.has(a_hv, *l_node)
                        && let Some(cls) = low_tax.node(a_hv as usize).classes.first()
                    {
                        keep(
                            &mut extra_witness,
                            K::SubClassOf(C::Class(cls.clone()), C::Class(witness(*c_orig))),
                            s,
                        )?;
                    }
                }
            }
        }
    }
    Ok(Some((extra_horn, extra_witness)))
}

/// An upper-bound specialization of `A ⊑ ≥m p.F` under `A ⊑ ∀p.{g_1, …, g_k}` (`2 ≤ m ≤ k`).
/// In an upper bound `U`, replacing `A ⊑ ≥m p.F` with `A ⊑ ∃p.{g_{i_1}} ⊓ … ⊓ ∃p.{g_{i_m}}`
/// and `DifferentIndividuals(g_{i_1}, …, g_{i_m})` entails `A ⊑ ≥m p.F` whenever every `g_j`
/// is in `F`, while letting each successor take a distinct nominal from `{g_1, …, g_k}`.
pub(super) struct MinCardSpec {
    class: Class,
    prop: ObjectPropertyExpression,
    min: u32,
    filler: Option<C>,
    individuals: Vec<Individual>,
}

impl MinCardSpec {
    fn strip_expr(&self, e: &C) -> Option<C> {
        match e {
            C::ObjectMinCardinality(m, p, f)
                if *m == self.min && p == &self.prop && f.as_deref() == self.filler.as_ref() =>
            {
                Some(thing())
            }
            C::ObjectIntersectionOf(cs) => {
                let mut changed = false;
                let mut parts: Vec<C> = Vec::with_capacity(cs.len());
                for c in cs {
                    if let Some(rep) = self.strip_expr(c) {
                        changed = true;
                        if !is(&rep, crate::vocab::OWL_THING) {
                            parts.push(rep);
                        }
                    } else {
                        parts.push(c.clone());
                    }
                }
                changed.then(|| and(parts))
            }
            _ => None,
        }
    }
}

/// Collects [`MinCardSpec`] entries from `plain`, `clauses.horn`, and `triggers`.
#[allow(clippy::too_many_arguments)]
pub(super) fn min_card_specs(
    plain: &[&K],
    clauses: &Clauses,
    triggers: &[&K],
    low_tax: &Taxonomy,
    low_rows: &Closure,
    individuals: &[&NamedIndividual],
    low_types: &[u64],
    s: &Scratch<'_>,
) -> Result<Option<Vec<MinCardSpec>>, Error> {
    let node_of = |k: &Class| {
        low_tax
            .node_of(k)
            .map(|n| n as u32)
            .filter(|&n| n != low_rows.top && n != low_rows.bottom)
    };
    // Collect `A ⊑ ≥m p.F` with `2 <= m <= 4`.
    let mut mins: Vec<(u32, Class, ObjectPropertyExpression, u32, Option<C>)> = Vec::new();
    let mut visit_min = |a_node: u32, a_class: &Class, rhs: &C| -> Result<bool, Error> {
        let mut stack = vec![rhs];
        let mut steps = 0usize;
        while let Some(e) = stack.pop() {
            steps += 1;
            if steps > 64 {
                break;
            }
            match e {
                C::ObjectIntersectionOf(cs) => {
                    for c in cs {
                        stack.push(c);
                    }
                }
                C::ObjectMinCardinality(m, p, f) if (2..=4).contains(m) => {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    let filler = f.as_deref().cloned();
                    s.grow(
                        size_of::<(u32, Class, ObjectPropertyExpression, u32, Option<C>)>()
                            + filler.as_ref().map_or(0, dl_reduce::ce_retained_bytes),
                    )?;
                    mins.push((a_node, a_class.clone(), p.clone(), *m, filler));
                }
                _ => {}
            }
        }
        Ok(true)
    };
    for ax in plain.iter().copied().chain(clauses.horn.iter()) {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::SubClassOf(C::Class(k), r) = ax
            && let Some(n) = node_of(k)
            && !visit_min(n, k, r)?
        {
            return Ok(None);
        }
    }
    if mins.is_empty() {
        return Ok(Some(Vec::new()));
    }
    // Collect `B ⊑ ∀p.ObjectOneOf(gs)` with `2 <= gs.len() <= 16`.
    let mut univ_oneof: BTreeMap<ObjectPropertyExpression, Vec<(u32, BTreeSet<Individual>)>> =
        BTreeMap::new();
    let mut visit_univ = |b_node: u32, rhs: &C| -> Result<bool, Error> {
        let mut stack = vec![rhs];
        let mut steps = 0usize;
        while let Some(e) = stack.pop() {
            steps += 1;
            if steps > 64 {
                break;
            }
            match e {
                C::ObjectIntersectionOf(cs) => {
                    for c in cs {
                        stack.push(c);
                    }
                }
                C::ObjectAllValuesFrom(p, f) => {
                    if let C::ObjectOneOf(is) = f.as_ref()
                        && (2..=16).contains(&is.len())
                        && is.iter().all(|i| matches!(i, Individual::Named(_)))
                    {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        univ_oneof
                            .entry(p.clone())
                            .or_default()
                            .push((b_node, is.clone()));
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    };
    for ax in plain
        .iter()
        .copied()
        .chain(clauses.horn.iter())
        .chain(triggers.iter().copied())
    {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::SubClassOf(C::Class(k), r) => {
                if let Some(n) = node_of(k)
                    && !visit_univ(n, r)?
                {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if let C::Class(k) = c
                        && let Some(n) = node_of(k)
                    {
                        for other in cs {
                            if !std::ptr::eq(c, other) && !visit_univ(n, other)? {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut specs: Vec<MinCardSpec> = Vec::new();
    let mut seen: BTreeSet<(Class, ObjectPropertyExpression, u32, Option<C>)> = BTreeSet::new();
    for (a_node, a_class, p, m, filler) in mins {
        let Some(cands) = univ_oneof.get(&p) else {
            continue;
        };
        let mut allowed: Option<BTreeSet<Individual>> = None;
        for (b_node, gs) in cands {
            if !s.spend(1)? {
                return Ok(None);
            }
            if low_rows.has(a_node, *b_node) {
                allowed = Some(match allowed {
                    None => gs.clone(),
                    Some(prev) => prev.intersection(gs).cloned().collect(),
                });
            }
        }
        let Some(allowed) = allowed else {
            continue;
        };
        if allowed.len() < m as usize {
            continue;
        }
        // Verify every candidate individual is provably in `filler` (when qualified).
        let filler_ok = match &filler {
            None => true,
            Some(f) if is(f, crate::vocab::OWL_THING) => true,
            Some(C::Class(kf)) => {
                if let Some(nf) = low_tax.node_of(kf) {
                    allowed.iter().all(|ind| {
                        let Individual::Named(name) = ind else {
                            return false;
                        };
                        let Ok(idx) =
                            individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                        else {
                            return false;
                        };
                        let pair = (idx as u64) << 32 | nf as u64;
                        low_types.binary_search(&pair).is_ok()
                    })
                } else {
                    false
                }
            }
            Some(_) => false,
        };
        if !filler_ok {
            continue;
        }
        if seen.insert((a_class.clone(), p.clone(), m, filler.clone())) {
            let inds: Vec<Individual> = allowed.into_iter().collect();
            s.grow(inds.len() * size_of::<Individual>() + size_of::<MinCardSpec>())?;
            s.push(
                &mut specs,
                MinCardSpec {
                    class: a_class,
                    prop: p,
                    min: m,
                    filler,
                    individuals: inds,
                },
            )?;
        }
    }
    Ok(Some(specs))
}

/// Emits witness exemptions `A ⊑ W_c` for each [`MinCardSpec`] and each right side `c`
/// containing a disjunct `≥m' p.f'` implied by `A ⊑ ≥m p.f` (`m' <= m` and `f' = None` or
/// `f' == f`).
pub(super) fn min_card_witnesses(
    specs: &[MinCardSpec],
    clauses: &Clauses,
    out: &mut Vec<K>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if specs.is_empty() {
        return Ok(true);
    }
    for (c, right) in clauses.rights.iter().enumerate() {
        for d in right {
            if let C::ObjectMinCardinality(m2, p2, f2) = d {
                for spec in specs {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    if p2 == &spec.prop
                        && *m2 <= spec.min
                        && (f2.is_none()
                            || f2
                                .as_deref()
                                .is_some_and(|x| is(x, crate::vocab::OWL_THING))
                            || f2.as_deref() == spec.filler.as_ref())
                    {
                        keep(
                            out,
                            K::SubClassOf(C::Class(spec.class.clone()), C::Class(witness(c))),
                            s,
                        )?;
                    }
                }
            }
        }
    }
    Ok(true)
}

/// Emits the upper-bound axioms for `min_specs` at `pick`: `A ⊑ ∃p.{g_{i_1}}`, …,
/// `A ⊑ ∃p.{g_{i_m}}` and `DifferentIndividuals(g_{i_1}, …, g_{i_m})`.
pub(super) fn min_card_pick_axioms(
    specs: &[MinCardSpec],
    pick: usize,
    out: &mut Vec<K>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    for spec in specs {
        let k = spec.individuals.len();
        let m = spec.min as usize;
        if k < m || m < 2 {
            continue;
        }
        let mut chosen: Vec<Individual> = Vec::with_capacity(m);
        for r in 0..m {
            if !s.spend(1)? {
                return Ok(false);
            }
            let ind = spec.individuals[(pick + r) % k].clone();
            keep(
                out,
                K::SubClassOf(
                    C::Class(spec.class.clone()),
                    C::ObjectHasValue(spec.prop.clone(), ind.clone()),
                ),
                s,
            )?;
            chosen.push(ind);
        }
        keep(
            out,
            K::DifferentIndividuals(chosen.into_iter().collect()),
            s,
        )?;
    }
    Ok(true)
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
    min_specs: &[MinCardSpec],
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
            comp_origins: &[],
        },
        s,
        made: Vec::new(),
        split: Vec::new(),
    };
    let strip_min = |ax: &K| -> Option<Option<K>> {
        if min_specs.is_empty() {
            return None;
        }
        let K::SubClassOf(C::Class(k), rhs) = ax else {
            return None;
        };
        let mut cur: Option<C> = None;
        for spec in min_specs {
            if &spec.class == k {
                let target = cur.as_ref().unwrap_or(rhs);
                if let Some(next) = spec.strip_expr(target) {
                    cur = Some(next);
                }
            }
        }
        cur.map(|rhs| {
            if is(&rhs, crate::vocab::OWL_THING) {
                None
            } else {
                Some(K::SubClassOf(C::Class(k.clone()), rhs))
            }
        })
    };
    for &ax in base {
        if let Some(stripped) = strip_min(ax) {
            if let Some(ax2) = stripped {
                match filler.axiom(&ax2, &mut owned)? {
                    Some(false) => keep(&mut owned, ax2, s)?,
                    Some(true) => {}
                    None => return Ok(None),
                }
            }
            continue;
        }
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
        if let Some(stripped) = strip_min(ax) {
            if let Some(ax2) = stripped {
                match filler.axiom(&ax2, &mut owned)? {
                    Some(false) => keep(&mut owned, ax2, s)?,
                    Some(true) => {}
                    None => return Ok(None),
                }
            }
            continue;
        }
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
            // Every profile is already below the common guard.
            if !shared {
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
    // the probe (or direct profile inclusion) of each named class that the lower bound
    // leaves satisfiable
    for (x, node) in tax.nodes().iter().enumerate() {
        if x == bottom {
            continue;
        }
        let is_direct = profiles.direct[x];
        for class in &node.classes {
            if !s.spend(1)? {
                return Ok(None);
            }
            if ours(class.as_str()) || class.as_str() == crate::vocab::OWL_THING {
                continue;
            }
            if is_direct {
                keep(
                    &mut owned,
                    K::SubClassOf(C::Class(class.clone()), C::Class(profile(profiles.node[x]))),
                    s,
                )?;
            } else {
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
            comp_origins: &[],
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
            shun: None,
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
    let n_rights = clauses.rights.len();
    let mut shared_held = Held::new(s.meter);
    shared_held.grow(n_rights, s)?;
    let mut shared = vec![true; n_rights];
    for set in &profiles.sets {
        for &code in set.iter() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if (code as usize) < n_rights {
                shared[code as usize] = false;
            } else if let Some(&(c, _)) = clauses.hints.get(code as usize - n_rights) {
                shared[c as usize] = false;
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
        let g = if shared[c] { all() } else { guard(c) };
        let Some((k, picks)) = strengthened(clause, &clauses.rights[c], pick, g, None, s)? else {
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
            if let C::ObjectComplementOf(inner) = filler {
                match inner.as_ref() {
                    C::ObjectOneOf(is) if is.len() <= DISJOINT => {
                        for ind in is {
                            if !s.spend(1)? {
                                return Ok(false);
                            }
                            let apart = K::SubClassOf(
                                and(vec![
                                    class.clone(),
                                    C::ObjectOneOf([ind.clone()].into_iter().collect()),
                                ]),
                                nothing(),
                            );
                            if horn(&apart, s)? {
                                keep(out, apart, s)?;
                            }
                        }
                    }
                    C::Class(_) => {
                        let apart =
                            K::SubClassOf(and(vec![class.clone(), (**inner).clone()]), nothing());
                        if horn(&apart, s)? {
                            keep(out, apart, s)?;
                        }
                    }
                    _ => {}
                }
            }
            // the class is below the filler as a lower bound states it, which holds
            // of every element of the filler
            let mut rw = Rewrite {
                up: false,
                pick: 0,
                common: None,
                shun: None,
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
            K::SubClassOf(a, C::ObjectComplementOf(b)) => match b.as_ref() {
                C::ObjectUnionOf(bs) if bs.len() <= DISJOINT => {
                    for b in bs {
                        two(a, b, pairs)?;
                    }
                }
                b => two(a, b, pairs)?,
            },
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

fn ruled_out_node(
    n: u32,
    tag: u32,
    pairs: &[(u32, u32)],
    rows: &Closure,
    out: &mut Vec<(u32, u32)>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if n == rows.top || n == rows.bottom {
        return Ok(true);
    }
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
    ruled_out_node(n, tag, pairs, rows, out, s)
}

/// Pairs of named individual indices that `DifferentIndividuals` states distinct (closed
/// under `SameIndividual`), each way and sorted, together with the canonical `SameIndividual`
/// representative of each named individual. `None` past the call's bound on rows.
fn different_individuals<'a>(
    axioms: impl Iterator<Item = &'a K>,
    individuals: &[&NamedIndividual],
    s: &Scratch<'_>,
) -> Result<Option<DiffInds>, Error> {
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut same_edges: Vec<(u32, u32)> = Vec::new();
    for ax in axioms {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::DifferentIndividuals(is) if is.len() <= DISJOINT => {
                let slice = is.as_slice();
                if !s.spend(slice.len() * slice.len())? {
                    return Ok(None);
                }
                for (i, a) in slice.iter().enumerate() {
                    let Individual::Named(na) = a else { continue };
                    let Ok(ia) = individuals.binary_search_by(|x| x.as_str().cmp(na.as_str()))
                    else {
                        continue;
                    };
                    for b in &slice[i + 1..] {
                        let Individual::Named(nb) = b else { continue };
                        let Ok(ib) = individuals.binary_search_by(|x| x.as_str().cmp(nb.as_str()))
                        else {
                            continue;
                        };
                        if ia != ib {
                            s.push(&mut pairs, (ia as u32, ib as u32))?;
                            s.push(&mut pairs, (ib as u32, ia as u32))?;
                        }
                    }
                }
            }
            K::SameIndividual(is) if is.len() >= 2 && is.len() <= DISJOINT => {
                let mut first: Option<u32> = None;
                for a in is {
                    let Individual::Named(na) = a else { continue };
                    let Ok(ia) = individuals.binary_search_by(|x| x.as_str().cmp(na.as_str()))
                    else {
                        continue;
                    };
                    let ia = ia as u32;
                    match first {
                        None => first = Some(ia),
                        Some(f) if f != ia => s.push(&mut same_edges, (f, ia))?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut same_rep: Vec<u32> = Vec::new();
    if !same_edges.is_empty() {
        let n = individuals.len();
        s.grow(n * size_of::<u32>())?;
        let mut parent: Vec<u32> = (0..n as u32).collect();
        let find = |parent: &mut [u32], mut x: u32| -> u32 {
            while parent[x as usize] != x {
                let p = parent[x as usize];
                parent[x as usize] = parent[p as usize];
                x = p;
            }
            x
        };
        for &(a, b) in &same_edges {
            let ra = find(&mut parent, a);
            let rb = find(&mut parent, b);
            if ra != rb {
                let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
                parent[hi as usize] = lo;
            }
        }
        let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for i in 0..n as u32 {
            let r = find(&mut parent, i);
            parent[i as usize] = r;
            if r != i {
                groups.entry(r).or_insert_with(|| vec![r]).push(i);
            }
        }
        if !groups.is_empty() && !pairs.is_empty() {
            let orig = pairs.clone();
            for (a, b) in orig {
                let ra = parent[a as usize];
                let rb = parent[b as usize];
                let ga = groups
                    .get(&ra)
                    .map(|v| v.as_slice())
                    .unwrap_or(std::slice::from_ref(&a));
                let gb = groups
                    .get(&rb)
                    .map(|v| v.as_slice())
                    .unwrap_or(std::slice::from_ref(&b));
                if ga.len() == 1 && gb.len() == 1 {
                    continue;
                }
                if !s.spend(ga.len() * gb.len())? {
                    return Ok(None);
                }
                for &x in ga {
                    for &y in gb {
                        if x != y {
                            s.push(&mut pairs, (x, y))?;
                        }
                    }
                }
            }
        }
        same_rep = parent;
    }
    sort(&mut pairs, s.limits)?;
    pairs.dedup();
    Ok(Some((pairs, same_rep)))
}

/// Whether every element of `f` is provably in `target` given `tax`/`rows`/`types` and
/// `SameIndividual` representatives `same_rep`.
#[allow(clippy::too_many_arguments)]
fn filler_implies(
    f: &C,
    target: &C,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    same_rep: &[u32],
    depth: usize,
) -> bool {
    if depth == 0 {
        return false;
    }
    if f == target || is(f, crate::vocab::OWL_NOTHING) || is(target, crate::vocab::OWL_THING) {
        return true;
    }
    if let C::ObjectIntersectionOf(fs) = f {
        return fs.iter().any(|x| {
            filler_implies(
                x,
                target,
                tax,
                rows,
                individuals,
                types,
                same_rep,
                depth - 1,
            )
        });
    }
    if let C::ObjectUnionOf(fs) = f {
        return !fs.is_empty()
            && fs.iter().all(|x| {
                filler_implies(
                    x,
                    target,
                    tax,
                    rows,
                    individuals,
                    types,
                    same_rep,
                    depth - 1,
                )
            });
    }
    if let C::ObjectUnionOf(ts) = target {
        return ts
            .iter()
            .any(|t| filler_implies(f, t, tax, rows, individuals, types, same_rep, depth - 1));
    }
    if let C::ObjectIntersectionOf(ts) = target {
        return ts
            .iter()
            .all(|t| filler_implies(f, t, tax, rows, individuals, types, same_rep, depth - 1));
    }
    match (f, target) {
        (C::Class(kf), C::Class(kt)) => {
            let (Some(nf), Some(nt)) = (tax.node_of(kf), tax.node_of(kt)) else {
                return false;
            };
            nf as u32 == rows.bottom || rows.has(nf as u32, nt as u32)
        }
        (C::ObjectOneOf(fs), C::ObjectOneOf(ts)) => {
            if fs.is_subset(ts) {
                return true;
            }
            if same_rep.is_empty() || fs.len() * ts.len() > 64 {
                return false;
            }
            let rep_of = |ind: &Individual| -> Option<u32> {
                let Individual::Named(name) = ind else {
                    return None;
                };
                let idx = individuals
                    .binary_search_by(|x| x.as_str().cmp(name.as_str()))
                    .ok()?;
                same_rep.get(idx).copied()
            };
            fs.iter().all(|a| {
                ts.contains(a)
                    || rep_of(a).is_some_and(|ra| ts.iter().any(|b| rep_of(b) == Some(ra)))
            })
        }
        (C::ObjectOneOf(fs), C::Class(kt)) => {
            let Some(nt) = tax.node_of(kt) else {
                return false;
            };
            let nt = nt as u32;
            !fs.is_empty()
                && fs.iter().all(|ind| {
                    let Individual::Named(name) = ind else {
                        return false;
                    };
                    let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                    else {
                        return false;
                    };
                    let pair = (idx as u64) << 32 | nt as u64;
                    types.binary_search(&pair).is_ok()
                })
        }
        _ => false,
    }
}

/// Whether `f` and `g` are provably disjoint given `pairs` (told/derived disjointness) and
/// `diff` (`DifferentIndividuals` closed under `SameIndividual`).
#[allow(clippy::too_many_arguments)]
fn fillers_disjoint(
    f: &C,
    g: &C,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    pairs: &[(u32, u32)],
    diff: &[(u32, u32)],
) -> bool {
    let class_disjoint = |a: u32, b: u32| -> bool {
        if a == rows.top || a == rows.bottom || b == rows.top || b == rows.bottom {
            return false;
        }
        for &ma in std::iter::once(&a).chain(rows.above[a as usize].iter()) {
            let lo = pairs.partition_point(|&(x, _)| x < ma);
            for &(x, y) in &pairs[lo..] {
                if x != ma {
                    break;
                }
                if rows.has(b, y) {
                    return true;
                }
            }
        }
        false
    };
    match (f, g) {
        (C::Class(kf), C::Class(kg)) => {
            let (Some(nf), Some(ng)) = (tax.node_of(kf), tax.node_of(kg)) else {
                return false;
            };
            class_disjoint(nf as u32, ng as u32)
        }
        (C::ObjectOneOf(fs), C::ObjectOneOf(gs))
            if !fs.is_empty() && !gs.is_empty() && fs.len() * gs.len() <= 64 =>
        {
            fs.iter().all(|a| {
                let Individual::Named(na) = a else {
                    return false;
                };
                let Ok(ia) = individuals.binary_search_by(|x| x.as_str().cmp(na.as_str())) else {
                    return false;
                };
                gs.iter().all(|b| {
                    let Individual::Named(nb) = b else {
                        return false;
                    };
                    let Ok(ib) = individuals.binary_search_by(|x| x.as_str().cmp(nb.as_str()))
                    else {
                        return false;
                    };
                    diff.binary_search(&(ia as u32, ib as u32)).is_ok()
                })
            })
        }
        (C::ObjectOneOf(fs), C::Class(kg)) | (C::Class(kg), C::ObjectOneOf(fs))
            if !fs.is_empty() && fs.len() <= 16 =>
        {
            let Some(ng) = tax.node_of(kg) else {
                return false;
            };
            fs.iter().all(|a| {
                let Individual::Named(nf) = a else {
                    return false;
                };
                let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(nf.as_str())) else {
                    return false;
                };
                let key = idx as u64;
                let from = types.partition_point(|&p| p >> 32 < key);
                let to = types.partition_point(|&p| p >> 32 <= key);
                types[from..to]
                    .iter()
                    .any(|&p| class_disjoint((p & u32::MAX as u64) as u32, ng as u32))
            })
        }
        _ => false,
    }
}

/// Subject of a property restriction (a class node or a named individual index).
#[derive(Clone, Copy)]
enum AllSubj {
    Node(u32),
    Ind(u32),
}

/// Universal (`subj ⊑ ∀p.f`, including via `FunctionalObjectProperty`) and existential
/// (`subj ⊑ ∃p.g`) constraints indexed by property `p`.
struct PropConstraints<'m> {
    all_by_prop: BTreeMap<ObjectPropertyExpression, Vec<(AllSubj, C)>>,
    ex_by_prop: BTreeMap<ObjectPropertyExpression, Vec<(AllSubj, C)>>,
    held: Held<'m>,
}

impl<'m> PropConstraints<'m> {
    fn empty(meter: &'m Meter<'m>) -> Self {
        Self {
            all_by_prop: BTreeMap::new(),
            ex_by_prop: BTreeMap::new(),
            held: Held::new(meter),
        }
    }

    fn push_into(
        map: &mut BTreeMap<ObjectPropertyExpression, Vec<(AllSubj, C)>>,
        held: &mut Held<'_>,
        p: &ObjectPropertyExpression,
        subj: AllSubj,
        f: C,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        if !map.contains_key(p) {
            let entry_bytes = (size_of::<ObjectPropertyExpression>()
                + size_of::<Vec<(AllSubj, C)>>())
            .saturating_mul(2)
            .saturating_add(p.named().as_str().len());
            held.grow(entry_bytes, s)?;
            map.insert(p.clone(), Vec::new());
        }
        let ce_bytes = dl_reduce::ce_retained_bytes(&f);
        let entry = map.get_mut(p).expect("just inserted");
        s.grow(ce_bytes)?;
        let old = vec_bytes(entry);
        if let Err(e) = s.push(entry, (subj, f)) {
            s.meter.free(ce_bytes);
            return Err(e);
        }
        let new = vec_bytes(entry);
        held.bytes = held
            .bytes
            .saturating_add(ce_bytes)
            .saturating_add(new.saturating_sub(old));
        Ok(())
    }

    fn push_all(
        &mut self,
        p: &ObjectPropertyExpression,
        subj: AllSubj,
        f: C,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        Self::push_into(&mut self.all_by_prop, &mut self.held, p, subj, f, s)
    }

    fn push_ex(
        &mut self,
        p: &ObjectPropertyExpression,
        subj: AllSubj,
        f: C,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        Self::push_into(&mut self.ex_by_prop, &mut self.held, p, subj, f, s)
    }
}

/// Collects universal (`subj ⊑ ∀p.f`, including those implied by `FunctionalObjectProperty(p)`
/// with `∃p.f`, `∃p.{b}`, or `p(a, b)`) and existential (`subj ⊑ ∃p.g`) constraints indexed by `p`.
#[allow(clippy::too_many_arguments)]
fn universal_constraints<'a, 'm>(
    axioms: &[&'a K],
    beside: &'a [K],
    horn: &'a [K],
    triggers: &[&'a K],
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    s: &Scratch<'m>,
) -> Result<Option<PropConstraints<'m>>, Error> {
    let mut functional: BTreeSet<&ObjectPropertyExpression> = BTreeSet::new();
    let mut func_held = Held::new(s.meter);
    for &ax in axioms.iter().chain(triggers.iter()) {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::FunctionalObjectProperty(p) = ax
            && functional.insert(p)
        {
            func_held.grow(size_of::<&ObjectPropertyExpression>().saturating_mul(2), s)?;
        }
    }
    let mut props = PropConstraints::empty(s.meter);
    let add_all = |props: &mut PropConstraints<'m>,
                   subj: AllSubj,
                   p: &ObjectPropertyExpression,
                   f: C|
     -> Result<bool, Error> {
        if !s.spend(1)? {
            return Ok(false);
        }
        props.push_all(p, subj, f, s)?;
        Ok(true)
    };
    let add_ex = |props: &mut PropConstraints<'m>,
                  subj: AllSubj,
                  p: &ObjectPropertyExpression,
                  f: C|
     -> Result<bool, Error> {
        if !s.spend(1)? {
            return Ok(false);
        }
        props.push_ex(p, subj, f, s)?;
        Ok(true)
    };
    let visit_rhs = |props: &mut PropConstraints<'m>,
                     subj: AllSubj,
                     rhs: &C|
     -> Result<bool, Error> {
        let mut stack = vec![rhs];
        let mut steps = 0usize;
        while let Some(e) = stack.pop() {
            steps += 1;
            if steps > 64 {
                break;
            }
            match e {
                C::ObjectIntersectionOf(cs) => {
                    for c in cs {
                        stack.push(c);
                    }
                }
                C::ObjectAllValuesFrom(p, f) => {
                    if !add_all(props, subj, p, (**f).clone())? {
                        return Ok(false);
                    }
                }
                C::ObjectMaxCardinality(0, p, None) => {
                    if !add_all(props, subj, p, nothing())? {
                        return Ok(false);
                    }
                }
                C::ObjectSomeValuesFrom(p, f) => {
                    if !is(f, crate::vocab::OWL_THING) && !add_ex(props, subj, p, (**f).clone())? {
                        return Ok(false);
                    }
                    if functional.contains(p) && !add_all(props, subj, p, (**f).clone())? {
                        return Ok(false);
                    }
                }
                C::ObjectMinCardinality(m, p, Some(f))
                | C::ObjectExactCardinality(m, p, Some(f))
                    if *m >= 1 =>
                {
                    if !is(f, crate::vocab::OWL_THING) && !add_ex(props, subj, p, (**f).clone())? {
                        return Ok(false);
                    }
                    if functional.contains(p) && !add_all(props, subj, p, (**f).clone())? {
                        return Ok(false);
                    }
                }
                C::ObjectHasValue(p, i) => {
                    let filler = C::ObjectOneOf([i.clone()].into_iter().collect());
                    if !add_ex(props, subj, p, filler.clone())? {
                        return Ok(false);
                    }
                    if functional.contains(p) && !add_all(props, subj, p, filler)? {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    };
    let names = NodeNames::new(tax, s)?;
    let node_of = |k: &Class| {
        names
            .node_of(k)
            .map(|n| n as u32)
            .filter(|&n| n != rows.top && n != rows.bottom)
    };
    for ax in axioms
        .iter()
        .copied()
        .chain(beside.iter())
        .chain(horn.iter())
        .chain(triggers.iter().copied())
    {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::ObjectPropertyRange(p, r) => {
                if !is(r, crate::vocab::OWL_THING)
                    && !add_all(&mut props, AllSubj::Node(rows.top), p, r.clone())?
                {
                    return Ok(None);
                }
            }
            K::SubClassOf(C::Class(k), r) => {
                let subj = if k.as_str() == crate::vocab::OWL_THING {
                    Some(rows.top)
                } else {
                    node_of(k)
                };
                if let Some(n) = subj
                    && !visit_rhs(&mut props, AllSubj::Node(n), r)?
                {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if let C::Class(k) = c
                        && let Some(n) = node_of(k)
                    {
                        for other in cs {
                            if !std::ptr::eq(c, other)
                                && !visit_rhs(&mut props, AllSubj::Node(n), other)?
                            {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            K::ClassAssertion(r, Individual::Named(name)) => {
                if let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                    && !visit_rhs(&mut props, AllSubj::Ind(idx as u32), r)?
                {
                    return Ok(None);
                }
            }
            K::ObjectPropertyAssertion(p, Individual::Named(a), b @ Individual::Named(_)) => {
                if let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(a.as_str())) {
                    let filler = C::ObjectOneOf([b.clone()].into_iter().collect());
                    if !add_ex(&mut props, AllSubj::Ind(idx as u32), p, filler.clone())? {
                        return Ok(None);
                    }
                    if functional.contains(p)
                        && !add_all(&mut props, AllSubj::Ind(idx as u32), p, filler)?
                    {
                        return Ok(None);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Some(props))
}

/// Extends `all_by_prop` with universal constraints implied by local functionality: if a
/// subject has `≤1 p.⊤` (directly or via a superclass/type in `rows`/`types`) and `∃p.G`,
/// then `O ⊨ subj ⊑ ∀p.G`.
fn add_local_functional_universals(
    props: &mut PropConstraints<'_>,
    cards: &CardConstraints<'_>,
    rows: &Closure,
    types: &[u64],
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if cards.max_by_prop.is_empty() || props.ex_by_prop.is_empty() {
        return Ok(true);
    }
    let mut scratch_held = Held::new(s.meter);
    let mut to_add: Vec<(ObjectPropertyExpression, AllSubj, C)> = Vec::new();
    for (p, maxs) in &cards.max_by_prop {
        let Some(exs) = props.ex_by_prop.get(p) else {
            continue;
        };
        let mut func_held = Held::new(s.meter);
        let mut func_nodes: Vec<u32> = Vec::new();
        let mut func_inds: Vec<u32> = Vec::new();
        for (subj, n, f) in maxs {
            if *n <= 1 && f.as_ref().is_none_or(|c| is(c, crate::vocab::OWL_THING)) {
                match *subj {
                    AllSubj::Node(node) => func_held.push_vec(&mut func_nodes, node, s)?,
                    AllSubj::Ind(idx) => func_held.push_vec(&mut func_inds, idx, s)?,
                }
            }
        }
        if func_nodes.is_empty() && func_inds.is_empty() {
            continue;
        }
        sort(&mut func_nodes, s.limits)?;
        func_nodes.dedup();
        sort(&mut func_inds, s.limits)?;
        func_inds.dedup();
        let node_is_func = |n: u32| -> bool {
            func_nodes.binary_search(&n).is_ok()
                || rows.above[n as usize]
                    .iter()
                    .any(|m| func_nodes.binary_search(m).is_ok())
        };
        for (subj, g) in exs {
            if !s.spend(1)? {
                return Ok(false);
            }
            let is_func = match *subj {
                AllSubj::Node(n) => node_is_func(n),
                AllSubj::Ind(idx) => {
                    func_inds.binary_search(&idx).is_ok() || {
                        let key = idx as u64;
                        let from = types.partition_point(|&pair| pair >> 32 < key);
                        let to = types.partition_point(|&pair| pair >> 32 <= key);
                        types[from..to]
                            .iter()
                            .any(|&pair| node_is_func((pair & u32::MAX as u64) as u32))
                    }
                }
            };
            if is_func {
                let extra = p
                    .named()
                    .as_str()
                    .len()
                    .saturating_add(dl_reduce::ce_retained_bytes(g));
                scratch_held.grow(extra, s)?;
                scratch_held.push_vec(&mut to_add, (p.clone(), *subj, g.clone()), s)?;
            }
        }
    }
    for (p, subj, g) in to_add {
        props.push_all(&p, subj, g, s)?;
    }
    Ok(true)
}

/// Extends `pairs` (node-node disjointness) and `ind_disj` (individual-node disjointness,
/// when `Some`) with sound disjointness derived from `A ⊑ ∀p.F` and `B ⊑ ∃p.G` whenever
/// `fillers_disjoint(F, G)` holds, and from `A ⊑ ≤n p.F` and `B ⊑ ≥m p.G` whenever
/// `m > n` and `G ⊑ F`.
#[allow(clippy::too_many_arguments)]
fn derive_prop_disjointness(
    props: &PropConstraints<'_>,
    cards: &CardConstraints<'_>,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    same_rep: &[u32],
    diff: &[(u32, u32)],
    pairs: &mut Vec<(u32, u32)>,
    mut ind_disj: Option<&mut Vec<(u32, u32)>>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let mut added: Vec<(u32, u32)> = Vec::new();
    if !props.all_by_prop.is_empty() && !props.ex_by_prop.is_empty() {
        for (p, alls) in &props.all_by_prop {
            let Some(exs) = props.ex_by_prop.get(p) else {
                continue;
            };
            if alls.len().saturating_mul(exs.len()) > 16384 {
                continue;
            }
            for (sa, fa) in alls {
                for (sb, gb) in exs {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    match (*sa, *sb) {
                        (AllSubj::Node(na), AllSubj::Node(nb)) => {
                            if na != nb
                                && na != rows.top
                                && nb != rows.top
                                && fillers_disjoint(
                                    fa,
                                    gb,
                                    tax,
                                    rows,
                                    individuals,
                                    types,
                                    pairs,
                                    diff,
                                )
                            {
                                s.push(&mut added, (na, nb))?;
                                s.push(&mut added, (nb, na))?;
                            }
                        }
                        (AllSubj::Ind(ia), AllSubj::Node(nb))
                        | (AllSubj::Node(nb), AllSubj::Ind(ia)) => {
                            if nb != rows.top
                                && let Some(id) = ind_disj.as_deref_mut()
                                && fillers_disjoint(
                                    fa,
                                    gb,
                                    tax,
                                    rows,
                                    individuals,
                                    types,
                                    pairs,
                                    diff,
                                )
                            {
                                s.push(id, (nb, ia))?;
                            }
                        }
                        (AllSubj::Ind(_), AllSubj::Ind(_)) => {}
                    }
                }
            }
        }
    }
    if !cards.max_by_prop.is_empty() && !cards.min_by_prop.is_empty() {
        let opt_implies = |g: Option<&C>, f: Option<&C>| -> bool {
            match (g, f) {
                (_, None) => true,
                (None, Some(f)) => is(f, crate::vocab::OWL_THING),
                (Some(g), Some(f)) => {
                    filler_implies(g, f, tax, rows, individuals, types, same_rep, 16)
                }
            }
        };
        for (p, maxs) in &cards.max_by_prop {
            let Some(mins) = cards.min_by_prop.get(p) else {
                continue;
            };
            if maxs.len().saturating_mul(mins.len()) > 16384 {
                continue;
            }
            for (sa, n, f) in maxs {
                for (sb, m, g) in mins {
                    if *m <= *n {
                        continue;
                    }
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    match (*sa, *sb) {
                        (AllSubj::Node(na), AllSubj::Node(nb)) => {
                            if na != nb && opt_implies(g.as_ref(), f.as_ref()) {
                                s.push(&mut added, (na, nb))?;
                                s.push(&mut added, (nb, na))?;
                            }
                        }
                        (AllSubj::Ind(ia), AllSubj::Node(nb))
                        | (AllSubj::Node(nb), AllSubj::Ind(ia)) => {
                            if let Some(id) = ind_disj.as_deref_mut()
                                && opt_implies(g.as_ref(), f.as_ref())
                            {
                                s.push(id, (nb, ia))?;
                            }
                        }
                        (AllSubj::Ind(_), AllSubj::Ind(_)) => {}
                    }
                }
            }
        }
    }
    if !added.is_empty() {
        for pair in added {
            s.push(pairs, pair)?;
        }
        sort(pairs, s.limits)?;
        pairs.dedup();
    }
    if let Some(id) = ind_disj {
        sort(id, s.limits)?;
        id.dedup();
    }
    Ok(true)
}

/// Cardinality constraints collected per object property from the ontology.
struct CardConstraints<'m> {
    /// `subj ⊑ ≤n p.f` (`None` filler means `owl:Thing`).
    max_by_prop: CardMap,
    /// `subj ⊑ ≥m p.g` (`None` filler means `owl:Thing`).
    min_by_prop: CardMap,
    /// Object properties declared `FunctionalObjectProperty(p)` (`⊤ ⊑ ≤1 p.⊤`).
    functional: BTreeSet<ObjectPropertyExpression>,
    held: Held<'m>,
}

impl<'m> CardConstraints<'m> {
    fn empty(meter: &'m Meter<'m>) -> Self {
        Self {
            max_by_prop: BTreeMap::new(),
            min_by_prop: BTreeMap::new(),
            functional: BTreeSet::new(),
            held: Held::new(meter),
        }
    }

    fn is_empty(&self) -> bool {
        self.max_by_prop.is_empty() && self.min_by_prop.is_empty() && self.functional.is_empty()
    }

    fn push_into(
        map: &mut CardMap,
        held: &mut Held<'_>,
        p: &ObjectPropertyExpression,
        subj: AllSubj,
        n: u32,
        f: Option<C>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        if !map.contains_key(p) {
            let entry_bytes = (size_of::<ObjectPropertyExpression>()
                + size_of::<Vec<(AllSubj, u32, Option<C>)>>())
            .saturating_mul(2)
            .saturating_add(p.named().as_str().len());
            held.grow(entry_bytes, s)?;
            map.insert(p.clone(), Vec::new());
        }
        let ce_bytes = f.as_ref().map_or(0, dl_reduce::ce_retained_bytes);
        let entry = map.get_mut(p).expect("just inserted");
        s.grow(ce_bytes)?;
        let old = vec_bytes(entry);
        if let Err(e) = s.push(entry, (subj, n, f)) {
            s.meter.free(ce_bytes);
            return Err(e);
        }
        let new = vec_bytes(entry);
        held.bytes = held
            .bytes
            .saturating_add(ce_bytes)
            .saturating_add(new.saturating_sub(old));
        Ok(())
    }
}

/// Checks whether a disjunct expression (or one of its conjuncts) contains an existential
/// restriction (for universal-constraint refutation) or a cardinality restriction.
fn disjunct_needs_prop_constraints(e: &C) -> (bool, bool) {
    let mut has_exist = false;
    let mut has_card = false;
    let mut check = |c: &C| match c {
        C::ObjectSomeValuesFrom(..) | C::ObjectHasValue(..) => {
            has_exist = true;
            has_card = true;
        }
        C::ObjectMinCardinality(m, ..) | C::ObjectExactCardinality(m, ..) => {
            if *m >= 1 {
                has_exist = true;
            }
            has_card = true;
        }
        C::ObjectMaxCardinality(..) => {
            has_card = true;
        }
        C::ObjectComplementOf(inner) if matches!(inner.as_ref(), C::ObjectSomeValuesFrom(..)) => {
            has_card = true;
        }
        _ => {}
    };
    match e {
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                check(c);
            }
        }
        other => check(other),
    }
    (has_exist, has_card)
}

/// Collects cardinality constraints `subj ⊑ ≤n p.f`, `subj ⊑ ≥m p.g`, and
/// `FunctionalObjectProperty(p)` from `axioms`, `beside`, `horn`, and `triggers`.
#[allow(clippy::too_many_arguments)]
fn cardinality_constraints<'a, 'm>(
    axioms: &[&'a K],
    beside: &'a [K],
    horn: &'a [K],
    triggers: &[&'a K],
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    s: &Scratch<'m>,
) -> Result<Option<CardConstraints<'m>>, Error> {
    let mut out = CardConstraints::empty(s.meter);
    let add_max = |out: &mut CardConstraints<'m>,
                   subj: AllSubj,
                   p: &ObjectPropertyExpression,
                   n: u32,
                   f: Option<C>|
     -> Result<bool, Error> {
        if !s.spend(1)? {
            return Ok(false);
        }
        CardConstraints::push_into(&mut out.max_by_prop, &mut out.held, p, subj, n, f, s)?;
        Ok(true)
    };
    let add_min = |out: &mut CardConstraints<'m>,
                   subj: AllSubj,
                   p: &ObjectPropertyExpression,
                   n: u32,
                   f: Option<C>|
     -> Result<bool, Error> {
        if !s.spend(1)? {
            return Ok(false);
        }
        CardConstraints::push_into(&mut out.min_by_prop, &mut out.held, p, subj, n, f, s)?;
        Ok(true)
    };
    let visit_rhs =
        |out: &mut CardConstraints<'m>, subj: AllSubj, rhs: &C| -> Result<bool, Error> {
            let mut stack = vec![rhs];
            let mut steps = 0usize;
            while let Some(e) = stack.pop() {
                steps += 1;
                if steps > 64 {
                    break;
                }
                match e {
                    C::ObjectIntersectionOf(cs) => {
                        for c in cs {
                            stack.push(c);
                        }
                    }
                    C::ObjectMaxCardinality(n, p, f) => {
                        if !add_max(out, subj, p, *n, f.as_deref().cloned())? {
                            return Ok(false);
                        }
                    }
                    C::ObjectMinCardinality(m, p, g) if *m >= 1 => {
                        if !add_min(out, subj, p, *m, g.as_deref().cloned())? {
                            return Ok(false);
                        }
                    }
                    C::ObjectExactCardinality(k, p, fg) => {
                        let fg = fg.as_deref().cloned();
                        if !add_max(out, subj, p, *k, fg.clone())? {
                            return Ok(false);
                        }
                        if *k >= 1 && !add_min(out, subj, p, *k, fg)? {
                            return Ok(false);
                        }
                    }
                    C::ObjectSomeValuesFrom(p, g) => {
                        if !add_min(out, subj, p, 1, Some((**g).clone()))? {
                            return Ok(false);
                        }
                    }
                    C::ObjectHasValue(p, i) => {
                        let filler = C::ObjectOneOf([i.clone()].into_iter().collect());
                        if !add_min(out, subj, p, 1, Some(filler))? {
                            return Ok(false);
                        }
                    }
                    C::ObjectComplementOf(inner) => {
                        if let C::ObjectSomeValuesFrom(p, f) = inner.as_ref()
                            && !add_max(out, subj, p, 0, Some((**f).clone()))?
                        {
                            return Ok(false);
                        }
                    }
                    _ => {}
                }
            }
            Ok(true)
        };
    let names = NodeNames::new(tax, s)?;
    let node_of = |k: &Class| {
        names
            .node_of(k)
            .map(|n| n as u32)
            .filter(|&n| n != rows.top && n != rows.bottom)
    };
    for ax in axioms
        .iter()
        .copied()
        .chain(beside.iter())
        .chain(horn.iter())
        .chain(triggers.iter().copied())
    {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::FunctionalObjectProperty(p) => {
                if !out.functional.contains(p) {
                    out.held.grow(
                        size_of::<ObjectPropertyExpression>()
                            .saturating_mul(2)
                            .saturating_add(p.named().as_str().len()),
                        s,
                    )?;
                    out.functional.insert(p.clone());
                }
            }
            K::SubClassOf(C::Class(k), r) => {
                if let Some(n) = node_of(k)
                    && !visit_rhs(&mut out, AllSubj::Node(n), r)?
                {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if let C::Class(k) = c
                        && let Some(n) = node_of(k)
                    {
                        for other in cs {
                            if !std::ptr::eq(c, other)
                                && !visit_rhs(&mut out, AllSubj::Node(n), other)?
                            {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            K::ClassAssertion(r, Individual::Named(name)) => {
                if let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                    && !visit_rhs(&mut out, AllSubj::Ind(idx as u32), r)?
                {
                    return Ok(None);
                }
            }
            K::ObjectPropertyAssertion(p, Individual::Named(a), b @ Individual::Named(_)) => {
                if let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(a.as_str())) {
                    let filler = C::ObjectOneOf([b.clone()].into_iter().collect());
                    if !add_min(&mut out, AllSubj::Ind(idx as u32), p, 1, Some(filler))? {
                        return Ok(None);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Some(out))
}

/// Checks whether a disjunct `k` contradicts `cards` (cardinality constraints) and appends
/// refuting subjects to `out` (class nodes, including `rows.top` for global refutation by
/// `FunctionalObjectProperty`) and `ind_out` (when `Some`). `false` past the work bound.
#[allow(clippy::too_many_arguments)]
fn refute_cardinality(
    k: &C,
    tag: u32,
    cards: &CardConstraints<'_>,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    same_rep: &[u32],
    out: &mut Vec<(u32, u32)>,
    mut ind_out: Option<&mut Vec<(u32, u32)>>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if cards.is_empty() {
        return Ok(true);
    }
    let opt_implies = |g: Option<&C>, f: Option<&C>| -> bool {
        match (g, f) {
            (_, None) => true,
            (None, Some(f)) => is(f, crate::vocab::OWL_THING),
            (Some(g), Some(f)) => filler_implies(g, f, tax, rows, individuals, types, same_rep, 16),
        }
    };
    let check_min = |m: u32,
                     p: &ObjectPropertyExpression,
                     g: Option<&C>,
                     out: &mut Vec<(u32, u32)>,
                     ind_out: &mut Option<&mut Vec<(u32, u32)>>|
     -> Result<bool, Error> {
        if m == 0 {
            return Ok(true);
        }
        if m >= 2 && cards.functional.contains(p) {
            if !s.spend(1)? {
                return Ok(false);
            }
            s.push(out, (rows.top, tag))?;
            return Ok(true);
        }
        if let Some(list) = cards.max_by_prop.get(p) {
            for (subj, n, f) in list {
                if *n >= m {
                    continue;
                }
                if !s.spend(1)? {
                    return Ok(false);
                }
                if opt_implies(g, f.as_ref()) {
                    match *subj {
                        AllSubj::Node(node) => s.push(out, (node, tag))?,
                        AllSubj::Ind(idx) => {
                            if let Some(io) = ind_out.as_deref_mut() {
                                s.push(io, (idx, tag))?;
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    };
    let check_max = |n: u32,
                     p: &ObjectPropertyExpression,
                     f: Option<&C>,
                     out: &mut Vec<(u32, u32)>,
                     ind_out: &mut Option<&mut Vec<(u32, u32)>>|
     -> Result<bool, Error> {
        if let Some(list) = cards.min_by_prop.get(p) {
            for (subj, m, g) in list {
                if *m <= n {
                    continue;
                }
                if !s.spend(1)? {
                    return Ok(false);
                }
                if opt_implies(g.as_ref(), f) {
                    match *subj {
                        AllSubj::Node(node) => s.push(out, (node, tag))?,
                        AllSubj::Ind(idx) => {
                            if let Some(io) = ind_out.as_deref_mut() {
                                s.push(io, (idx, tag))?;
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    };
    match k {
        C::ObjectMinCardinality(m, p, g) => check_min(*m, p, g.as_deref(), out, &mut ind_out),
        C::ObjectMaxCardinality(n, p, f) => check_max(*n, p, f.as_deref(), out, &mut ind_out),
        C::ObjectExactCardinality(n, p, fg) => {
            Ok(check_min(*n, p, fg.as_deref(), out, &mut ind_out)?
                && check_max(*n, p, fg.as_deref(), out, &mut ind_out)?)
        }
        C::ObjectSomeValuesFrom(p, g) => check_min(1, p, Some(g.as_ref()), out, &mut ind_out),
        C::ObjectHasValue(p, i) => {
            let filler = C::ObjectOneOf([i.clone()].into_iter().collect());
            check_min(1, p, Some(&filler), out, &mut ind_out)
        }
        C::ObjectComplementOf(inner) => {
            if let C::ObjectSomeValuesFrom(p, f) = inner.as_ref() {
                check_max(0, p, Some(f.as_ref()), out, &mut ind_out)
            } else {
                Ok(true)
            }
        }
        _ => Ok(true),
    }
}

/// The disjuncts that a told disjointness of named classes, `DifferentIndividuals`, a
/// universal/functional restriction, or a cardinality restriction rules out. Returns
/// `(node_refute, ind_refute)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn refutations<'a>(
    axioms: &[&'a K],
    beside: &'a [K],
    triggers: &[&'a K],
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    clauses: &mut Clauses,
    s: &Scratch<'_>,
) -> Result<Option<RefutationTables>, Error> {
    let Some(mut pairs) = told(
        axioms.iter().copied().chain(beside.iter()),
        &clauses.horn,
        tax,
        rows,
        s,
    )?
    else {
        return Ok(None);
    };
    let Some((diff, same_rep)) = different_individuals(axioms.iter().copied(), individuals, s)?
    else {
        return Ok(None);
    };
    let mut has_exist_disjunct = false;
    let mut has_card_disjunct = false;
    let mut has_multi_right = false;
    for right in &clauses.rights {
        if right.len() >= 2 {
            has_multi_right = true;
            for d in right {
                let (e, c) = disjunct_needs_prop_constraints(d);
                has_exist_disjunct |= e;
                has_card_disjunct |= c;
            }
        }
    }
    let need_props = has_exist_disjunct
        || (has_multi_right && (!diff.is_empty() || (!pairs.is_empty() && axioms.len() <= 20_000)));
    let mut props = if need_props {
        let Some(m) = universal_constraints(
            axioms,
            beside,
            &clauses.horn,
            triggers,
            tax,
            rows,
            individuals,
            s,
        )?
        else {
            return Ok(None);
        };
        m
    } else {
        PropConstraints::empty(s.meter)
    };
    let cards = if has_card_disjunct || need_props {
        let Some(c) = cardinality_constraints(
            axioms,
            beside,
            &clauses.horn,
            triggers,
            tax,
            rows,
            individuals,
            s,
        )?
        else {
            return Ok(None);
        };
        c
    } else {
        CardConstraints::empty(s.meter)
    };
    if !add_local_functional_universals(&mut props, &cards, rows, types, s)? {
        return Ok(None);
    }
    let mut ind_disj: Vec<(u32, u32)> = Vec::new();
    let mut site_disj_ind: Vec<(u32, u32)> = Vec::new();
    for ax in beside {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::SubClassOf(C::ObjectIntersectionOf(cs), r) = ax
            && cs.len() == 2
            && is(r, crate::vocab::OWL_NOTHING)
        {
            let mut it = cs.iter();
            if let (Some(a), Some(b)) = (it.next(), it.next()) {
                let pair = match (a, b) {
                    (C::Class(k), C::ObjectOneOf(is)) | (C::ObjectOneOf(is), C::Class(k))
                        if is.len() == 1 =>
                    {
                        Some((k, is.first()))
                    }
                    _ => None,
                };
                if let Some((k, Some(Individual::Named(name)))) = pair
                    && let Some(n) = tax
                        .node_of(k)
                        .map(|n| n as u32)
                        .filter(|&n| n != rows.top && n != rows.bottom)
                    && let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                {
                    s.push(&mut site_disj_ind, (idx as u32, n))?;
                }
            }
        }
    }
    sort(&mut site_disj_ind, s.limits)?;
    site_disj_ind.dedup();
    if !derive_prop_disjointness(
        &props,
        &cards,
        tax,
        rows,
        individuals,
        types,
        &same_rep,
        &diff,
        &mut pairs,
        Some(&mut ind_disj),
        s,
    )? {
        return Ok(None);
    }
    let all_by_prop = props.all_by_prop;
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut ind_out: Vec<(u32, u32)> = Vec::new();
    let mut refutable: Vec<(u32, u32)> = Vec::new();
    let check_univ = |p: &ObjectPropertyExpression,
                      filler: &C,
                      r: u32,
                      out: &mut Vec<(u32, u32)>,
                      ind_out: &mut Vec<(u32, u32)>|
     -> Result<bool, Error> {
        if let Some(list) = all_by_prop.get(p) {
            for (subj, f) in list {
                if !s.spend(1)? {
                    return Ok(false);
                }
                let refuted = match filler {
                    C::ObjectComplementOf(target) => {
                        filler_implies(f, target, tax, rows, individuals, types, &same_rep, 16)
                    }
                    other => {
                        fillers_disjoint(f, other, tax, rows, individuals, types, &pairs, &diff)
                    }
                };
                if refuted {
                    match *subj {
                        AllSubj::Node(n) => s.push(out, (n, r))?,
                        AllSubj::Ind(i) => s.push(ind_out, (i, r))?,
                    }
                }
            }
        }
        Ok(true)
    };
    let check_one = |k: &C,
                     r: u32,
                     out: &mut Vec<(u32, u32)>,
                     ind_out: &mut Vec<(u32, u32)>|
     -> Result<bool, Error> {
        if !refute_cardinality(
            k,
            r,
            &cards,
            tax,
            rows,
            individuals,
            types,
            &same_rep,
            out,
            Some(ind_out),
            s,
        )? {
            return Ok(false);
        }
        match k {
            C::ObjectOneOf(is) if is.len() == 1 => {
                if let Some(Individual::Named(name)) = is.first()
                    && let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                {
                    let key = idx as u64;
                    let from = types.partition_point(|&p| p >> 32 < key);
                    let to = types.partition_point(|&p| p >> 32 <= key);
                    for &p in &types[from..to] {
                        let n = (p & u32::MAX as u64) as u32;
                        if !ruled_out_node(n, r, &pairs, rows, out, s)? {
                            return Ok(false);
                        }
                    }
                    let lo = diff.partition_point(|&(a, _)| a < idx as u32);
                    for &(a, b) in &diff[lo..] {
                        if a != idx as u32 {
                            break;
                        }
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.push(ind_out, (b, r))?;
                    }
                    let lo_s = site_disj_ind.partition_point(|&(i, _)| i < idx as u32);
                    for &(i, node) in &site_disj_ind[lo_s..] {
                        if i != idx as u32 {
                            break;
                        }
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.push(out, (node, r))?;
                    }
                }
                Ok(true)
            }
            C::ObjectSomeValuesFrom(p, filler) => check_univ(p, filler, r, out, ind_out),
            C::ObjectHasValue(p, i) => {
                let filler = C::ObjectOneOf([i.clone()].into_iter().collect());
                check_univ(p, &filler, r, out, ind_out)
            }
            C::ObjectMinCardinality(m, p, Some(filler))
            | C::ObjectExactCardinality(m, p, Some(filler))
                if *m >= 1 =>
            {
                check_univ(p, filler, r, out, ind_out)
            }
            C::Class(ck) => {
                if !ruled_out(k, r, &pairs, tax, rows, out, s)? {
                    return Ok(false);
                }
                if !ind_disj.is_empty()
                    && let Some(n) = tax
                        .node_of(ck)
                        .map(|n| n as u32)
                        .filter(|&n| n != rows.top && n != rows.bottom)
                {
                    for &m in std::iter::once(&n).chain(rows.above[n as usize].iter()) {
                        let lo = ind_disj.partition_point(|&(node, _)| node < m);
                        for &(node, ia) in &ind_disj[lo..] {
                            if node != m {
                                break;
                            }
                            if !s.spend(1)? {
                                return Ok(false);
                            }
                            s.push(ind_out, (ia, r))?;
                        }
                    }
                }
                Ok(true)
            }
            _ => ruled_out(k, r, &pairs, tax, rows, out, s),
        }
    };
    for (c, right) in clauses.rights.iter().enumerate() {
        if right.len() < 2 {
            continue;
        }
        for (i, d) in right.iter().enumerate() {
            let r = refutable.len() as u32;
            let from_n = out.len();
            let from_i = ind_out.len();
            let within = match d {
                C::ObjectIntersectionOf(cs) => {
                    let mut within = true;
                    for k in cs {
                        within = within && check_one(k, r, &mut out, &mut ind_out)?;
                    }
                    within
                }
                d => check_one(d, r, &mut out, &mut ind_out)?,
            };
            if !within {
                return Ok(None);
            }
            if out.len() > from_n || ind_out.len() > from_i {
                s.push(&mut refutable, (c as u32, i as u32))?;
            }
        }
    }
    sort(&mut ind_out, s.limits)?;
    ind_out.dedup();
    clauses.refutable = refutable;
    Ok(Some((out, ind_out)))
}

/// Resolve a binary domain against a disjointness between two existential
/// restrictions. If x has a P edge and a Q predecessor in D, then x cannot
/// be in A. That predecessor would be in both D and ∃Q.A. The domain
/// axiom then entails x ∈ B. D must itself be a Horn antecedent.
fn resolve_domains<'m>(
    axioms: &[&K],
    triggers: &[&K],
    mut out: MeteredAxioms<'m>,
    pending: usize,
    s: &Scratch<'m>,
) -> Result<Option<MeteredAxioms<'m>>, Error> {
    // The caller reads the entire refinement before removing duplicates.
    // Protect every pending row and lemma. Leave at least half the remaining
    // work for later passes, even if no orientation in a large product hits.
    let spare = ROW_WORK
        .saturating_sub(s.work.get())
        .saturating_sub(pending)
        .saturating_sub(out.len());
    let reserve = pending.saturating_add(spare.div_ceil(2).max(1));
    let spend = |n: usize, kept: usize| {
        let needed = n.saturating_add(kept).saturating_add(reserve);
        if needed > ROW_WORK.saturating_sub(s.work.get()) {
            poll(s.limits)?;
            return Ok(false);
        }
        s.spend(n)
    };
    if out.len() >= LEMMAS || !spend(triggers.len(), out.len())? {
        return Ok(Some(out));
    }
    fn domain(ax: &K) -> Option<(&ObjectPropertyExpression, &Class, &Class)> {
        let K::ObjectPropertyDomain(p, C::ObjectUnionOf(ds)) = ax else {
            return None;
        };
        match (ds.len(), ds.first(), ds.last()) {
            (2, Some(C::Class(a)), Some(C::Class(b))) => Some((p, a, b)),
            _ => None,
        }
    }
    let mut domains = 0usize;
    for (i, &ax) in triggers.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(s.limits)?;
        }
        domains += usize::from(domain(ax).is_some());
    }
    if domains == 0 || !spend(axioms.len(), out.len())? {
        return Ok(Some(out));
    }
    let mut held = Held::new(s.meter);
    let mut conflicts = Vec::new();
    for (i, &ax) in axioms.iter().enumerate() {
        if i.is_multiple_of(RANGE_POLL_STEP) {
            poll(s.limits)?;
        }
        if let K::DisjointClasses(cs) = ax
            && let [
                left @ C::ObjectSomeValuesFrom(_, x),
                right @ C::ObjectSomeValuesFrom(_, y),
            ] = cs.as_slice()
            && matches!((x.as_ref(), y.as_ref()), (C::Class(_), C::Class(_)))
        {
            held.push_vec(&mut conflicts, (left, right), s)?;
        }
    }
    if conflicts.is_empty() {
        return Ok(Some(out));
    }
    // Charge each orientation as it is visited. One match can fill the
    // final slot even when many thousands of pairs remain.
    for &ax in triggers {
        if !spend(1, out.len())? {
            return Ok(Some(out));
        }
        let Some((p, a, b)) = domain(ax) else {
            continue;
        };
        for &(left, right) in &conflicts {
            for (pattern, other) in [(left, right), (right, left)] {
                if !spend(2, out.len())? {
                    return Ok(Some(out));
                }
                let C::ObjectSomeValuesFrom(q, f) = pattern else {
                    continue;
                };
                let C::Class(x) = f.as_ref() else { continue };
                let consequent = if x == a {
                    b
                } else if x == b {
                    a
                } else {
                    continue;
                };
                if !spend(8, out.len() + 1)? {
                    return Ok(Some(out));
                }
                // Admit the fixed-shape construction before cloning any operands.
                let mut tmp = Held::new(s.meter);
                tmp.grow(
                    dl_reduce::btree_set_bytes::<C>(2)
                        .saturating_add(2 * size_of::<C>())
                        .saturating_add(p.named().as_str().len())
                        .saturating_add(crate::vocab::OWL_THING.len())
                        .saturating_add(q.named().as_str().len())
                        .saturating_add(dl_reduce::ce_retained_bytes(other))
                        .saturating_add(consequent.as_str().len()),
                    s,
                )?;
                let mut lhs = BTreeSet::new();
                lhs.insert(C::ObjectSomeValuesFrom(p.clone(), Box::new(thing())));
                lhs.insert(C::ObjectSomeValuesFrom(
                    q.inverse(),
                    Box::new(other.clone()),
                ));
                let k = K::SubClassOf(C::ObjectIntersectionOf(lhs), C::Class(consequent.clone()));
                if horn(&k, s)? {
                    out.push(k, s)?;
                    if out.len() == LEMMAS {
                        return Ok(Some(out));
                    }
                }
            }
        }
    }
    Ok(Some(out))
}

/// The most disjuncts of a right side that lemmas are made for.
const LEMMA_WIDTH: usize = 64;
/// The most lemmas of one lower bound.
const LEMMAS: usize = 1 << 15;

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
pub(super) fn lemmas<'a, 'm>(
    clauses: &Clauses,
    axioms: &[&'a K],
    triggers: &[&'a K],
    common: &Common<'_>,
    pending: usize,
    s: &Scratch<'m>,
) -> Result<Option<MeteredAxioms<'m>>, Error> {
    struct VecDrop<'m, T> {
        meter: &'m Meter<'m>,
        vec: Vec<T>,
    }
    impl<T> Drop for VecDrop<'_, T> {
        fn drop(&mut self) {
            self.meter.free(vec_bytes(&self.vec));
        }
    }
    let (tax, rows) = (common.tax, common.rows);
    let pairs_mark = s.meter.mark();
    let pairs_res = told(axioms.iter().copied(), &clauses.horn, tax, rows, s);
    let Some(pairs) = (match pairs_res {
        Ok(Some(p)) => Some(p),
        Ok(None) => {
            s.meter.free(s.meter.mark().saturating_sub(pairs_mark));
            None
        }
        Err(e) => {
            s.meter.free(s.meter.mark().saturating_sub(pairs_mark));
            return Err(e);
        }
    }) else {
        return Ok(None);
    };
    let mut pairs = VecDrop {
        meter: s.meter,
        vec: pairs,
    };
    let diff_mark = s.meter.mark();
    let diff_res = different_individuals(axioms.iter().copied(), common.names, s);
    let Some((diff, same_rep)) = (match diff_res {
        Ok(Some(v)) => Some(v),
        Ok(None) => {
            s.meter.free(s.meter.mark().saturating_sub(diff_mark));
            None
        }
        Err(e) => {
            s.meter.free(s.meter.mark().saturating_sub(diff_mark));
            return Err(e);
        }
    }) else {
        return Ok(None);
    };
    let _diff_held = Held {
        meter: s.meter,
        bytes: s.meter.mark().saturating_sub(diff_mark),
    };
    let mut has_exist_disjunct = false;
    let mut has_card_disjunct = false;
    let mut has_multi_right = false;
    for right in &clauses.rights {
        if (2..=LEMMA_WIDTH).contains(&right.len()) {
            has_multi_right = true;
            for d in right {
                let (e, c) = disjunct_needs_prop_constraints(d);
                has_exist_disjunct |= e;
                has_card_disjunct |= c;
            }
        }
    }
    let need_props = has_exist_disjunct
        || (has_multi_right
            && (!diff.is_empty() || (!pairs.vec.is_empty() && axioms.len() <= 20_000)));
    let mut props = if need_props {
        let Some(m) = universal_constraints(
            axioms,
            &[],
            &clauses.horn,
            triggers,
            tax,
            rows,
            common.names,
            s,
        )?
        else {
            return Ok(None);
        };
        m
    } else {
        PropConstraints::empty(s.meter)
    };
    let cards = if has_card_disjunct || need_props {
        let Some(c) = cardinality_constraints(
            axioms,
            &[],
            &clauses.horn,
            triggers,
            tax,
            rows,
            common.names,
            s,
        )?
        else {
            return Ok(None);
        };
        c
    } else {
        CardConstraints::empty(s.meter)
    };
    if !add_local_functional_universals(&mut props, &cards, rows, common.types, s)? {
        return Ok(None);
    }
    if !derive_prop_disjointness(
        &props,
        &cards,
        tax,
        rows,
        common.names,
        common.types,
        &same_rep,
        &diff,
        &mut pairs.vec,
        None,
        s,
    )? {
        return Ok(None);
    }
    if pairs.vec.is_empty() && props.all_by_prop.is_empty() && diff.is_empty() && cards.is_empty() {
        return resolve_domains(axioms, triggers, MeteredAxioms::new(s.meter), pending, s);
    }
    // for each right side, the classes that rule disjuncts out (or `rows.top` for global
    // refutations) and what the rest gives
    let mut found_held = Held::new(s.meter);
    let mut found: Vec<Vec<(u32, C)>> = Vec::new();
    found_held.reserve_vec(&mut found, clauses.rights.len(), s)?;
    let mut ruled = VecDrop {
        meter: s.meter,
        vec: Vec::<(u32, u32)>::new(),
    };
    let check_lemma_univ = |p: &ObjectPropertyExpression,
                            filler: &C,
                            i: u32,
                            ruled: &mut Vec<(u32, u32)>|
     -> Result<bool, Error> {
        if let Some(list) = props.all_by_prop.get(p) {
            for (subj, f) in list {
                let AllSubj::Node(n) = *subj else {
                    continue;
                };
                if !s.spend(1)? {
                    return Ok(false);
                }
                let refuted = match filler {
                    C::ObjectComplementOf(target) => filler_implies(
                        f,
                        target,
                        tax,
                        rows,
                        common.names,
                        common.types,
                        &same_rep,
                        16,
                    ),
                    other => fillers_disjoint(
                        f,
                        other,
                        tax,
                        rows,
                        common.names,
                        common.types,
                        &pairs.vec,
                        &diff,
                    ),
                };
                if refuted {
                    s.push(ruled, (n, i))?;
                }
            }
        }
        Ok(true)
    };
    let check_lemma_disjunct =
        |k: &C, i: u32, ruled: &mut Vec<(u32, u32)>| -> Result<bool, Error> {
            if !refute_cardinality(
                k,
                i,
                &cards,
                tax,
                rows,
                common.names,
                common.types,
                &same_rep,
                ruled,
                None,
                s,
            )? {
                return Ok(false);
            }
            match k {
                C::ObjectSomeValuesFrom(p, filler) => check_lemma_univ(p, filler, i, ruled),
                C::ObjectHasValue(p, ind) => {
                    let filler = C::ObjectOneOf([ind.clone()].into_iter().collect());
                    check_lemma_univ(p, &filler, i, ruled)
                }
                C::ObjectMinCardinality(m, p, Some(filler))
                | C::ObjectExactCardinality(m, p, Some(filler))
                    if *m >= 1 =>
                {
                    check_lemma_univ(p, filler, i, ruled)
                }
                _ => ruled_out(k, i, &pairs.vec, tax, rows, ruled, s),
            }
        };
    for right in &clauses.rights {
        let mut mine: Vec<(u32, C)> = Vec::new();
        if (2..=LEMMA_WIDTH).contains(&right.len()) {
            ruled.vec.clear();
            for (i, d) in right.iter().enumerate() {
                let within = match d {
                    C::ObjectIntersectionOf(cs) => {
                        let mut within = true;
                        for k in cs {
                            within = within && check_lemma_disjunct(k, i as u32, &mut ruled.vec)?;
                        }
                        within
                    }
                    d => check_lemma_disjunct(d, i as u32, &mut ruled.vec)?,
                };
                if !within {
                    return Ok(None);
                }
            }
            sort(&mut ruled.vec, s.limits)?;
            ruled.vec.dedup();
            let top_lo = ruled.vec.partition_point(|&(n, _)| n < rows.top);
            let top_hi = top_lo + ruled.vec[top_lo..].partition_point(|&(n, _)| n == rows.top);
            let top_out = &ruled.vec[top_lo..top_hi];
            let mut top_mask = 0u64;
            for &(_, idx) in top_out {
                if (idx as usize) < 64 {
                    top_mask |= 1u64 << idx;
                }
            }
            let mut from = 0;
            while from < ruled.vec.len() {
                let b = ruled.vec[from].0;
                let to = from + ruled.vec[from..].partition_point(|&(n, _)| n == b);
                let out = &ruled.vec[from..to];
                from = to;
                let above_b = &rows.above[b as usize];
                if !s.spend(right.len().saturating_add(above_b.len()))? {
                    return Ok(None);
                }
                let mut mask = top_mask;
                for &(_, idx) in out {
                    if (idx as usize) < 64 {
                        mask |= 1u64 << idx;
                    }
                }
                // Any disjunct ruled out by an ancestor of `b` in the lower bound is also
                // ruled out for `b` itself. Combining `b` with its ancestors detects full
                // clashes when sibling/parent disjointnesses split across levels of the hierarchy.
                for &anc in above_b.iter() {
                    let lo = ruled.vec.partition_point(|&(n, _)| n < anc);
                    for &(n, idx) in &ruled.vec[lo..] {
                        if n != anc {
                            break;
                        }
                        if (idx as usize) < 64 {
                            mask |= 1u64 << idx;
                        }
                    }
                }
                let mut rest_held = Held::new(s.meter);
                let mut rest: BTreeSet<C> = BTreeSet::new();
                for (i, d) in right.iter().enumerate() {
                    if (mask & (1u64 << i)) == 0 {
                        rest_held.grow(
                            size_of::<C>()
                                .saturating_mul(2)
                                .saturating_add(dl_reduce::ce_retained_bytes(d)),
                            s,
                        )?;
                        rest.insert(d.clone());
                    }
                }
                let gives = match rest.len() {
                    0 => Some(nothing()),
                    1 => rest.into_iter().next(),
                    _ => common.of(&rest),
                };
                drop(rest_held);
                if let Some(e) = common.stopped.borrow_mut().take() {
                    return Err(e);
                }
                if let Some(gives) = gives {
                    let ce_bytes = dl_reduce::ce_retained_bytes(&gives);
                    s.grow(ce_bytes)?;
                    let old = vec_bytes(&mine);
                    if let Err(e) = s.push(&mut mine, (b, gives)) {
                        s.meter.free(ce_bytes);
                        return Err(e);
                    }
                    let new = vec_bytes(&mine);
                    found_held.bytes = found_held
                        .bytes
                        .saturating_add(ce_bytes)
                        .saturating_add(new.saturating_sub(old));
                }
            }
        }
        found_held.push_vec(&mut found, mine, s)?;
    }
    drop(ruled);
    drop(cards);
    drop(props);
    drop(_diff_held);
    drop(pairs);
    let mut out = MeteredAxioms::new(s.meter);
    let mut made = Vec::new();
    let mut made_held = Held::new(s.meter);
    // Emit bottom lemmas (`gives == owl:Nothing`) first so large ontologies with many
    // non-bottom lemmas never crowd out unsatisfiability proofs before hitting `LEMMAS`.
    'lemmas: for only_bottom in [true, false] {
        for clause in &clauses.open {
            for (b, gives) in &found[clause.right as usize] {
                let is_bot = is(gives, crate::vocab::OWL_NOTHING);
                if is_bot != only_bottom {
                    continue;
                }
                if !s.spend(1)? {
                    return Ok(None);
                }
                if out.len() >= LEMMAS {
                    break 'lemmas;
                }
                let lemma = match clause.of() {
                    Some(name) => {
                        // the individual has the class when the lower bound gave it the type
                        // (or when `b == rows.top`, meaning the disjunct is globally refuted)
                        if *b != rows.top {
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
                        }
                        K::ClassAssertion(gives.clone(), Individual::Named(name.clone()))
                    }
                    None => {
                        if clause.left.is_empty()
                            && let C::Class(gk) = gives
                            && let Some(gn) = tax.node_of(gk)
                            && rows.has(*b, gn as u32)
                        {
                            continue;
                        }
                        if *b == rows.top {
                            K::SubClassOf(and(clause.left.clone()), gives.clone())
                        } else {
                            let Some(class) = tax.node(*b as usize).classes.first() else {
                                continue;
                            };
                            let mut left = clause.left.clone();
                            left.push(C::Class(class.clone()));
                            K::SubClassOf(and(left), gives.clone())
                        }
                    }
                };
                let mut rw = Rewrite {
                    up: false,
                    pick: 0,
                    common: None,
                    shun: None,
                    left: EXPR_NODES,
                    width: 0,
                    unions: 0,
                };
                let old_cap = vec_bytes(&made);
                made.clear();
                let covered = rw.axiom(&lemma, &mut made).is_some();
                let new_cap = vec_bytes(&made);
                if new_cap > old_cap {
                    made_held.grow(new_cap - old_cap, s)?;
                }
                let mut made_ax_held = Held::new(s.meter);
                let made_heap: usize = made.iter().map(dl_reduce::axiom_retained_heap_bytes).sum();
                made_ax_held.grow(made_heap, s)?;
                if !s.spend(1 + EXPR_NODES - rw.left)? {
                    return Ok(None);
                }
                if !covered {
                    continue;
                }
                for k in made.drain(..) {
                    if horn(&k, s)? {
                        out.push(k, s)?;
                    }
                }
                drop(made_ax_held);
            }
        }
    }
    resolve_domains(axioms, triggers, out, pending, s)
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
    /// the named individual index of each singleton nominal disjunct, and else [`NONE`]
    nominal: &'a [u32],
    /// the index into `clauses.refutable` for each disjunct, and else [`NONE`]
    ref_id: &'a [u32],
    /// the disjuncts of each right side, up to 64, that a pick can strengthen a clause to
    usable: &'a [u64],
    /// the disjuncts of each right side, up to 64, that are below a class to avoid
    shunned: &'a [u64],
    /// when `Some`, only profiles with `true` apply `shunned`; all others keep their
    /// unshunned picks
    shun_profiles: Option<&'a [bool]>,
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
    fn refuted(&self, set: &[u32], set_bits: &[u64], c: u32, j: usize) -> bool {
        let r = self.ref_id[self.at[c as usize] as usize + j];
        if r == NONE {
            return false;
        }
        let code = self.base + r as usize;
        if !set_bits.is_empty() {
            set_bits
                .get(code / 64)
                .is_some_and(|w| w >> (code % 64) & 1 == 1)
        } else {
            set.binary_search(&(code as u32)).is_ok()
        }
    }

    fn shunned(&self, profile: u32, c: u32, j: usize) -> bool {
        self.shun_profiles
            .is_none_or(|mask| mask.get(profile as usize).copied().unwrap_or(false))
            && j < 64
            && self.shunned[c as usize] >> j & 1 == 1
    }

    /// Whether the bits of `ruled` rule disjunct `j` of right side `c` out.
    fn ruled(&self, ruled: &[u64], c: u32, j: usize) -> bool {
        let r = self.ref_id[self.at[c as usize] as usize + j];
        if r == NONE {
            return false;
        }
        let r = r as usize;
        ruled.get(r / 64).is_some_and(|w| w >> (r % 64) & 1 == 1)
    }

    /// The disjunct of right side `c` that the bound's pick names among those that a
    /// pick can strengthen to, that neither `set` nor `also` rules out and that are
    /// below no class to avoid, else among those without the test of `also`, else
    /// among those that `set` does not rule out, and else among those that a pick can
    /// strengthen to. The bounds of a round then take each such disjunct in turn.
    fn first(&self, profile: u32, set: &[u32], set_bits: &[u64], also: &[u64], c: u32) -> u32 {
        let k = self.width(c);
        if k < 2 {
            return 0;
        }
        for stage in 0..4 {
            let fits = |j: &usize| {
                self.usable(c, *j)
                    && (stage == 3 || !self.refuted(set, set_bits, c, *j))
                    && (stage >= 2 || !self.shunned(profile, c, *j))
                    && (stage >= 1 || !self.ruled(also, c, *j))
            };
            let count = (0..k).filter(fits).count();
            if count > 0 {
                // Keep picks 0..4 uniform across right sides, then mix by right-side index
                // on retry picks so equal-width enumerations do not move in lockstep.
                let slot = if self.pick < 4 {
                    self.pick % count
                } else {
                    let h = (self.pick as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        ^ (c as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    ((h ^ (h >> 30)) as usize) % count
                };
                if let Some(j) = (0..k).filter(fits).nth(slot) {
                    return j as u32;
                }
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
            chosen_inds,
            ind_list,
            ruled,
            codes: marked,
            set_bits,
        } = marks;
        for &code in set.iter() {
            if !s.spend(1)? {
                return Ok(false);
            }
            let idx = code as usize;
            if let Some(w) = set_bits.get_mut(idx / 64) {
                *w |= 1 << (idx % 64);
            }
        }
        let has_hints = !self.clauses.hints.is_empty();
        let mut within = true;
        for &c in self.live {
            let k = self.width(c);
            // [`Picks::first`] reads every disjunct
            if !s.spend(1 + k)? {
                within = false;
                break;
            }
            let from = self.at[c as usize] as usize;
            let is_exempt = set_bits
                .get(c as usize / 64)
                .is_some_and(|w| w >> (c as usize % 64) & 1 == 1);
            let j = if is_exempt {
                NONE
            } else if has_hints
                && let Some(hint) = self.profiles.hinted(profile, c as usize, self.clauses)
            {
                hint
            } else if k < 2 {
                // one disjunct leaves the pick within it, which is the bound's
                self.pick as u32
            } else {
                let met = (0..k.min(64)).find(|&i| {
                    let d = self.named[from + i];
                    let ind = self.nominal[from + i];
                    let already = (d != NONE && above[d as usize / 64] >> (d % 64) & 1 == 1)
                        || (ind != NONE && chosen_inds[ind as usize / 64] >> (ind % 64) & 1 == 1);
                    already
                        && self.usable(c, i)
                        && !self.refuted(set, set_bits, c, i)
                        && !self.shunned(profile, c, i)
                        && (!self.follow || !self.ruled(ruled, c, i))
                });
                match met {
                    Some(i) => i as u32,
                    None => self.first(profile, set, set_bits, ruled, c),
                }
            };
            s.push(cur, j)?;
            if j == NONE || k == 0 {
                continue;
            }
            // the pick of a right side of one disjunct names no other disjunct
            let chosen = if k < 2 { 0 } else { j as usize };
            if let Some(&ind) = self.nominal[from..from + k].get(chosen)
                && ind != NONE
            {
                let word = &mut chosen_inds[ind as usize / 64];
                if *word >> (ind % 64) & 1 == 0 {
                    *word |= 1 << (ind % 64);
                    s.push(ind_list, ind)?;
                }
                if self.follow
                    && let Some(&prof) = self.profiles.individual.get(ind as usize)
                {
                    let codes = &self.profiles.sets[prof as usize];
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
                continue;
            }
            let Some(&d) = self.named[from..from + k].get(chosen) else {
                continue;
            };
            if d == NONE {
                continue;
            }
            // Even if `d` was marked only as an ancestor of a pick, transitive
            // closure already marked its superclasses. We follow the pick's
            // profile only. Missing a refutation filtered from that profile
            // can change later picks, but each still strengthens its clause.
            if above[d as usize / 64] >> (d % 64) & 1 == 1 {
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
        for ind in ind_list.drain(..) {
            chosen_inds[ind as usize / 64] &= !(1 << (ind % 64));
        }
        for r in marked.drain(..) {
            ruled[r as usize / 64] &= !(1 << (r % 64));
        }
        for &code in set.iter() {
            if !s.spend(1)? {
                return Ok(false);
            }
            let idx = code as usize;
            if let Some(w) = set_bits.get_mut(idx / 64) {
                *w &= !(1 << (idx % 64));
            }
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
    chosen_inds: Vec<u64>,
    ind_list: Vec<u32>,
    ruled: Vec<u64>,
    codes: Vec<u32>,
    set_bits: Vec<u64>,
}

/// The axioms of one pick of a bound. The first `placed` of them place the profiles
/// below their guards. Those are distinct, no other axiom of the pick has their form,
/// and two picks that make the same choices list them in the same order, so a caller
/// that looks for a pick it has seen sorts and deduplicates only the axioms after them.
pub(super) struct Pick {
    pub(super) axioms: Vec<K>,
    pub(super) placed: usize,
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
    plain: &[&K],
    triggers: &[&K],
    clauses: &Clauses,
    profiles: &Profiles,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    sites: Option<&Sites>,
    pick: usize,
    shun: Option<&[u64]>,
    shun_profiles: Option<&[bool]>,
    s: &Scratch<'_>,
) -> Result<Option<(Pick, usize)>, Error> {
    let mark = s.meter.mark();
    let res = assigned_inner(
        plain,
        triggers,
        clauses,
        profiles,
        tax,
        rows,
        individuals,
        types,
        sites,
        pick,
        shun,
        shun_profiles,
        s,
    );
    let kept = match &res {
        Ok(Some((pick, _))) => vec_bytes(&pick.axioms).saturating_add(heap(&pick.axioms)),
        _ => 0,
    };
    s.meter.settle(mark, 0, kept);
    res
}

/// A balanced tree groups consecutive profiles. A branch is below its
/// parent, so an inclusion from an interval to a guard says exactly the
/// same thing about the profiles as one inclusion for each leaf. Conversely
/// interpret each interval as the union of its leaves. No other axiom
/// mentions the fresh interval names.
fn group(order: &[(&[u32], u32)], lo: usize, hi: usize) -> Class {
    if hi - lo == 1 {
        profile(order[lo].1)
    } else {
        Class::new(format!("{OURS}batch{lo}-{hi}"))
    }
}

fn groups(
    order: &[(&[u32], u32)],
    lo: usize,
    hi: usize,
    owned: &mut Vec<K>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if hi - lo < 2 {
        return Ok(true);
    }
    let mid = (lo + hi) / 2;
    for (a, b) in [(lo, mid), (mid, hi)] {
        if !s.spend(1)? || !groups(order, a, b, owned, s)? {
            return Ok(false);
        }
        keep(
            owned,
            K::SubClassOf(C::Class(group(order, a, b)), C::Class(group(order, lo, hi))),
            s,
        )?;
    }
    Ok(true)
}

/// Cover a run of identical choices with maximal complete subtrees.
fn emit_run(
    order: &[(&[u32], u32)],
    tree: std::ops::Range<usize>,
    run: &std::ops::Range<usize>,
    guard: &Class,
    owned: &mut Vec<K>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if !s.spend(1)? {
        return Ok(false);
    }
    let (a, b) = (tree.start, tree.end);
    if run.start <= a && b <= run.end {
        keep(
            owned,
            K::SubClassOf(C::Class(group(order, a, b)), C::Class(guard.clone())),
            s,
        )?;
        return Ok(true);
    }
    let mid = (a + b) / 2;
    Ok(
        (run.start >= mid || emit_run(order, a..mid, run, guard, owned, s)?)
            && (run.end <= mid || emit_run(order, mid..b, run, guard, owned, s)?),
    )
}

#[allow(clippy::too_many_arguments)]
fn assigned_inner(
    plain: &[&K],
    triggers: &[&K],
    clauses: &Clauses,
    profiles: &Profiles,
    tax: &Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    sites: Option<&Sites>,
    pick: usize,
    shun: Option<&[u64]>,
    shun_profiles: Option<&[bool]>,
    s: &Scratch<'_>,
) -> Result<Option<(Pick, usize)>, Error> {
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
            comp_origins: &[],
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
            shun: None,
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
    let mut nominal: Vec<u32> = Vec::new();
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
            let nom = match d {
                C::ObjectOneOf(is) if is.len() == 1 => match is.first() {
                    Some(Individual::Named(name)) => individuals
                        .binary_search_by(|x| x.as_str().cmp(name.as_str()))
                        .ok()
                        .map(|idx| idx as u32),
                    _ => None,
                },
                _ => None,
            };
            s.push(&mut named, node.unwrap_or(NONE))?;
            s.push(&mut nominal, nom.unwrap_or(NONE))?;
            // every disjunct is charged, the ones past the bits of a right side too
            if !s.spend(1)? {
                return Ok(None);
            }
            if j >= 64 {
                continue;
            }
            if shun.is_some() {
                let mut is_shunned = false;
                if let Some(x) = node {
                    let above = &rows.above[x as usize];
                    if !s.spend(1 + above.len())? {
                        return Ok(None);
                    }
                    is_shunned = marked(x) || above.iter().any(|&m| marked(m));
                } else if let C::ObjectOneOf(is) = d
                    && is.len() == 1
                    && let Some(Individual::Named(name)) = is.first()
                    && let Ok(idx) = individuals.binary_search_by(|x| x.as_str().cmp(name.as_str()))
                {
                    let key = idx as u64;
                    let from = types.partition_point(|&p| p >> 32 < key);
                    let to = types.partition_point(|&p| p >> 32 <= key);
                    if !s.spend(1 + (to - from))? {
                        return Ok(None);
                    }
                    is_shunned = types[from..to]
                        .iter()
                        .any(|&p| marked((p & u32::MAX as u64) as u32));
                } else if let C::ObjectAllValuesFrom(_, f) = d
                    && let C::Class(k) = f.as_ref()
                    && let Some(x) = tax
                        .node_of(k)
                        .map(|x| x as u32)
                        .filter(|&x| x != rows.top && x != rows.bottom)
                {
                    let above = &rows.above[x as usize];
                    if !s.spend(1 + above.len())? {
                        return Ok(None);
                    }
                    is_shunned = marked(x) || above.iter().any(|&m| marked(m));
                }
                if is_shunned {
                    shunned[c] |= 1 << j;
                }
            }
            // whether a pick strengthens a clause to the disjunct
            let mut rw = Rewrite {
                up: true,
                pick: 0,
                common: None,
                shun: None,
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
    let mut ref_id: Vec<u32> = Vec::new();
    s.reserve(&mut ref_id, named.len())?;
    ref_id.resize(named.len(), NONE);
    for (r, &(c, j)) in clauses.refutable.iter().enumerate() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let idx = at[c as usize] as usize + j as usize;
        if idx < ref_id.len() {
            ref_id[idx] = r as u32;
        }
    }
    let total_codes = n + clauses.hints.len() + clauses.refutable.len();
    let picks = Picks {
        clauses,
        profiles,
        rows,
        live: &live,
        at: &at,
        named: &named,
        nominal: &nominal,
        ref_id: &ref_id,
        usable: &usable,
        shunned: &shunned,
        shun_profiles,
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
    s.grow(
        (words(tax.nodes().len())
            + words(individuals.len())
            + words(clauses.refutable.len())
            + words(total_codes))
            * size_of::<u64>(),
    )?;
    let mut marks = Marks {
        above: vec![0u64; words(tax.nodes().len())],
        nodes: Vec::new(),
        chosen_inds: vec![0u64; words(individuals.len())],
        ind_list: Vec::new(),
        ruled: vec![0u64; words(clauses.refutable.len())],
        codes: Vec::new(),
        set_bits: vec![0u64; words(total_codes)],
    };
    let mut cur = Vec::new();
    for k in 0..count as u32 {
        if !picks.of(k, &mut cur, &mut marks, s)? {
            return Ok(None);
        }
        choice.extend_from_slice(&cur);
    }
    // Coalesce unconditional `⊤ ⊑ … ⊔ ∃p.¬B_i` complement picks on the same property `p`
    // per profile into a single existential `P_k ⊑ ∃p.(U_id ⊓ P_target)` with `U_id ⊑ N_i`.
    // This preserves soundness (a single `p`-successor in `U_id` avoids every `B_i`) while
    // preventing hundreds of separate `∃p.N_i` axioms from blowing up functional merges.
    s.grow(n)?;
    let mut uncond_right = vec![true; n];
    for clause in &clauses.open {
        if !clause.left.is_empty() || clause.of().is_some() {
            uncond_right[clause.right as usize] = false;
        }
    }
    let mut comp_exist: Vec<Option<(ObjectPropertyExpression, &C)>> = Vec::new();
    let total_disj: usize = live.iter().map(|&c| clauses.rights[c as usize].len()).sum();
    if uncond_right.iter().any(|&u| u) && total_disj > 0 {
        let total_all = named.len();
        s.grow(total_all * size_of::<Option<(ObjectPropertyExpression, &C)>>())?;
        comp_exist.resize(total_all, None);
        for &c in &live {
            if !uncond_right[c as usize] {
                continue;
            }
            let from = at[c as usize] as usize;
            for (j, d) in clauses.rights[c as usize].iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if let C::ObjectSomeValuesFrom(p, inner) = d
                    && let C::ObjectComplementOf(e) = inner.as_ref()
                    && !matches!(e.as_ref(), C::ObjectComplementOf(_))
                {
                    comp_exist[from + j] = Some((p.clone(), e.as_ref()));
                }
            }
        }
    }
    if !comp_exist.is_empty() {
        // Collect `A ⊑ ∀p.F` (named `A` and named `F`) and `InverseObjectProperties` from
        // plain axioms, triggers and Horn clauses so a coalesced `p`-successor of a profile
        // whose every holder provably satisfies `A` can soundly inherit `profile(F)`, and so
        // a parent that avoids every `B_c` of `inv(p)` can directly witness `inv(p)` for its
        // coalesced `p`-successor without forcing a fresh `inv(p)` existential back onto it.
        let mut univ_named: BTreeMap<ObjectPropertyExpression, Vec<(u32, u32)>> = BTreeMap::new();
        let mut inv_map: BTreeMap<ObjectPropertyExpression, ObjectPropertyExpression> =
            BTreeMap::new();
        let mut func_subj: BTreeMap<ObjectPropertyExpression, Vec<u32>> = BTreeMap::new();
        let mut hv_subj: BTreeMap<ObjectPropertyExpression, Vec<u32>> = BTreeMap::new();
        let mut global_func_props: Vec<ObjectPropertyExpression> = Vec::new();
        let mut record_univ = |a: &Class, rhs: &C| -> Result<bool, Error> {
            let Some(na) = tax
                .node_of(a)
                .map(|v| v as u32)
                .filter(|&v| v != rows.top && v != rows.bottom)
            else {
                return Ok(true);
            };
            let mut stack = vec![rhs];
            let mut steps = 0usize;
            while let Some(cur) = stack.pop() {
                steps += 1;
                if steps > 32 {
                    break;
                }
                match cur {
                    C::ObjectIntersectionOf(cs) => stack.extend(cs.iter()),
                    C::ObjectAllValuesFrom(p, f) => {
                        if let C::Class(fk) = f.as_ref()
                            && let Some(nf) = tax
                                .node_of(fk)
                                .map(|v| v as u32)
                                .filter(|&v| v != rows.top && v != rows.bottom)
                        {
                            if !s.spend(1)? {
                                return Ok(false);
                            }
                            s.grow(size_of::<(u32, u32)>())?;
                            univ_named.entry(p.clone()).or_default().push((na, nf));
                        }
                    }
                    C::ObjectMaxCardinality(1, p, f) | C::ObjectExactCardinality(1, p, f)
                        if f.as_deref().is_none_or(|e| is(e, crate::vocab::OWL_THING)) =>
                    {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.grow(size_of::<u32>())?;
                        func_subj.entry(p.clone()).or_default().push(na);
                    }
                    C::ObjectHasValue(p, Individual::Named(_)) => {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.grow(size_of::<u32>())?;
                        hv_subj.entry(p.clone()).or_default().push(na);
                    }
                    _ => {}
                }
            }
            Ok(true)
        };
        for ax in plain
            .iter()
            .copied()
            .chain(triggers.iter().copied())
            .chain(clauses.horn.iter())
        {
            match ax {
                K::FunctionalObjectProperty(p) => {
                    s.grow(size_of::<ObjectPropertyExpression>())?;
                    global_func_props.push(p.clone());
                }
                K::InverseObjectProperties(a, b) => {
                    inv_map.entry(a.clone()).or_insert_with(|| b.clone());
                    inv_map.entry(b.clone()).or_insert_with(|| a.clone());
                }
                K::SymmetricObjectProperty(a) => {
                    inv_map.entry(a.clone()).or_insert_with(|| a.clone());
                }
                K::SubClassOf(C::Class(a), r) => {
                    if !record_univ(a, r)? {
                        return Ok(None);
                    }
                }
                K::EquivalentClasses(cs) => {
                    for c in cs {
                        if let C::Class(a) = c {
                            for other in cs {
                                if !std::ptr::eq(c, other) && !record_univ(a, other)? {
                                    return Ok(None);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        drop(record_univ);
        for p in global_func_props {
            s.grow(size_of::<u32>())?;
            func_subj.entry(p).or_default().push(rows.top);
        }
        let mut func_hv_nodes: BTreeMap<ObjectPropertyExpression, Vec<u32>> = BTreeMap::new();
        for (p, hvs) in hv_subj {
            if let Some(funcs) = func_subj.get(&p) {
                let mut kept_na = Vec::new();
                for na in hvs {
                    if funcs.iter().any(|&nf| nf == rows.top || rows.has(na, nf)) {
                        kept_na.push(na);
                    }
                }
                kept_na.sort_unstable();
                kept_na.dedup();
                if !kept_na.is_empty() {
                    func_hv_nodes.insert(p, kept_na);
                }
            }
        }
        // Index holders of each profile `k > 0` for sound target-profile refinement and
        // inverse back-witness checks.
        s.grow(count.saturating_mul(2 * size_of::<Vec<u32>>() + size_of::<bool>()))?;
        let mut prof_nodes: Vec<Vec<u32>> = vec![Vec::new(); count];
        let mut prof_inds: Vec<Vec<u32>> = vec![Vec::new(); count];
        let mut prof_has_nameless = vec![false; count];
        if !univ_named.is_empty() || !inv_map.is_empty() || !func_hv_nodes.is_empty() {
            for (x, &k) in profiles.node.iter().enumerate() {
                if x.is_multiple_of(64) && !s.spend(64)? {
                    return Ok(None);
                }
                if k > 0 && x != rows.bottom as usize {
                    let is_holder = tax.node(x).classes.iter().any(|c| {
                        let s = c.as_str();
                        (!ours(s) && s != crate::vocab::OWL_THING)
                            || s.strip_prefix(OURS).is_some_and(|r| r.starts_with('s'))
                    });
                    if is_holder {
                        s.push(&mut prof_nodes[k as usize], x as u32)?;
                    }
                }
            }
            for (i, &k) in profiles.individual.iter().enumerate() {
                if i.is_multiple_of(64) && !s.spend(64)? {
                    return Ok(None);
                }
                if k > 0 {
                    s.push(&mut prof_inds[k as usize], i as u32)?;
                }
            }
            for (idx, &k) in profiles.nameless.iter().enumerate() {
                if idx.is_multiple_of(64) && !s.spend(64)? {
                    return Ok(None);
                }
                if k > 0 {
                    prof_has_nameless[k as usize] = true;
                }
            }
        }
        let target_profile =
            |k: usize, p: &ObjectPropertyExpression| -> Result<Option<u32>, Error> {
                if k == 0 || prof_has_nameless[k] {
                    return Ok(Some(0));
                }
                let Some(list) = univ_named.get(p) else {
                    return Ok(Some(0));
                };
                let nodes_k = &prof_nodes[k];
                let inds_k = &prof_inds[k];
                if nodes_k.is_empty() && inds_k.is_empty() {
                    return Ok(Some(0));
                }
                let ind_has = |idx: u32, a: u32| -> bool {
                    let pair = (idx as u64) << 32 | a as u64;
                    types.binary_search(&pair).is_ok()
                };
                let mut best: u32 = 0;
                for &(na, nf) in list {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    let ok_first = if let Some(&n0) = nodes_k.first() {
                        rows.has(n0, na)
                    } else {
                        ind_has(inds_k[0], na)
                    };
                    if !ok_first {
                        continue;
                    }
                    let pf = profiles.node[nf as usize];
                    if profiles.sets[pf as usize].len() <= profiles.sets[best as usize].len() {
                        continue;
                    }
                    if !s.spend(nodes_k.len() + inds_k.len())? {
                        return Ok(None);
                    }
                    if nodes_k.iter().all(|&n| rows.has(n, na))
                        && inds_k.iter().all(|&i| ind_has(i, na))
                    {
                        best = pf;
                    }
                }
                Ok(Some(best))
            };
        let mut coalesced_map: BTreeMap<(ObjectPropertyExpression, Vec<Class>), u32> =
            BTreeMap::new();
        // Named-class nodes avoided by each coalesced `u_id` (or `None` if any filler is complex).
        let mut coalesced_nodes: Vec<Option<Vec<u32>>> = Vec::new();
        let mut by_prop: BTreeMap<&ObjectPropertyExpression, Vec<(usize, &C)>> = BTreeMap::new();
        let mut profile_exist: Vec<(usize, ObjectPropertyExpression, u32, u32)> = Vec::new();
        type CoalEntry = (usize, u32, Class, Option<u32>);
        let mut by_prof_coal: BTreeMap<(usize, ObjectPropertyExpression), Vec<CoalEntry>> =
            BTreeMap::new();
        for k in 0..count {
            if !s.spend(live.len().max(1))? {
                return Ok(None);
            }
            by_prop.clear();
            for (x, &c) in live.iter().enumerate() {
                if !uncond_right[c as usize] {
                    continue;
                }
                let j = choice[k * each + x];
                if j == NONE {
                    continue;
                }
                let rlen = clauses.rights[c as usize].len();
                if rlen == 0 {
                    continue;
                }
                let slot = at[c as usize] as usize + (j as usize % rlen);
                if let Some(Some((p, e))) = comp_exist.get(slot) {
                    by_prop.entry(p).or_default().push((x, *e));
                }
            }
            for (p, entries) in &by_prop {
                if entries.len() < 2 {
                    continue;
                }
                if !s.spend(entries.len())? {
                    return Ok(None);
                }
                s.grow(entries.len().saturating_mul(
                    size_of::<Class>()
                        + size_of::<usize>()
                        + size_of::<u32>()
                        + size_of::<(usize, u32, Class, Option<u32>)>(),
                ))?;
                let mut comps: Vec<Class> = Vec::with_capacity(entries.len());
                let mut kept_xs: Vec<usize> = Vec::with_capacity(entries.len());
                let mut avoided_nodes: Option<Vec<u32>> = Some(Vec::with_capacity(entries.len()));
                let mut coal_entries: Vec<(usize, u32, Class, Option<u32>)> =
                    Vec::with_capacity(entries.len());
                for &(x, e) in entries {
                    if let Some(C::Class(comp_cls)) = complements.class(e, s)? {
                        let avoided_node = match e {
                            C::Class(ck) => tax.node_of(ck).map(|cn| cn as u32),
                            _ => None,
                        };
                        coal_entries.push((x, live[x], comp_cls.clone(), avoided_node));
                        comps.push(comp_cls);
                        kept_xs.push(x);
                        if let Some(ref mut ns) = avoided_nodes {
                            if let Some(cn) = avoided_node {
                                ns.push(cn);
                            } else {
                                avoided_nodes = None;
                            }
                        }
                    }
                }
                if kept_xs.len() < 2 {
                    continue;
                }
                comps.sort();
                comps.dedup();
                if let Some(ref mut ns) = avoided_nodes {
                    ns.sort_unstable();
                    ns.dedup();
                }
                let key = ((*p).clone(), comps);
                let u_id = if let Some(&id) = coalesced_map.get(&key) {
                    id
                } else {
                    let id = coalesced_map.len() as u32;
                    let u_cls = coalesced(id);
                    for comp_cls in &key.1 {
                        keep(
                            &mut owned,
                            K::SubClassOf(C::Class(u_cls.clone()), C::Class(comp_cls.clone())),
                            s,
                        )?;
                    }
                    s.grow(
                        size_of::<(ObjectPropertyExpression, Vec<Class>)>()
                            + key.1.len() * size_of::<Class>()
                            + avoided_nodes
                                .as_ref()
                                .map_or(0, |ns| ns.len() * size_of::<u32>())
                            + 64,
                    )?;
                    coalesced_map.insert(key, id);
                    coalesced_nodes.push(avoided_nodes);
                    id
                };
                for x in kept_xs {
                    choice[k * each + x] = NONE;
                }
                let Some(p_target) = target_profile(k, p)? else {
                    return Ok(None);
                };
                s.grow(
                    size_of::<(usize, ObjectPropertyExpression)>()
                        + coal_entries.len() * size_of::<(usize, u32, Class, Option<u32>)>()
                        + 48,
                )?;
                by_prof_coal.insert((k, (*p).clone()), coal_entries);
                s.push(&mut profile_exist, (k, (*p).clone(), u_id, p_target))?;
            }
        }
        // When `p` has an inverse `q` and every holder of profile `k > 0` avoids all `B_c`
        // of `p_target`'s coalesced `q`-existential `u_q_id`, assert `P_k ⊑ U_{u_q_id}` so
        // `P_k` itself witnesses `q` for its `p`-successor, letting that successor take a
        // skip-profile without `∃q.(U_{u_q_id} ⊓ …)` (preventing inverse-functional merges
        // from pulling `P_0` back onto `P_k`).
        let mut by_prof_prop: BTreeMap<(usize, ObjectPropertyExpression), (u32, u32)> =
            BTreeMap::new();
        for &(k, ref p, u_id, pt) in &profile_exist {
            by_prof_prop.insert((k, p.clone()), (u_id, pt));
        }
        // Any profile `k` that already emits a coalesced `∃p.(…)` existential satisfies
        // `∃p.owl:Thing` / `≥1 p.owl:Thing` directly, so omit redundant guards for those
        // clauses on `k` (preserving soundness while avoiding un-skipped `p`-successors).
        for k in 0..count {
            for (x, &c) in live.iter().enumerate() {
                let j = choice[k * each + x];
                if j == NONE {
                    continue;
                }
                let right = &clauses.rights[c as usize];
                if right.is_empty() {
                    continue;
                }
                let covered_by_coal = match &right[j as usize % right.len()] {
                    C::ObjectSomeValuesFrom(p, f) if is(f, crate::vocab::OWL_THING) => {
                        by_prof_prop.contains_key(&(k, p.clone()))
                    }
                    C::ObjectMinCardinality(1, p, f)
                        if f.as_deref().is_none_or(|e| is(e, crate::vocab::OWL_THING)) =>
                    {
                        by_prof_prop.contains_key(&(k, p.clone()))
                    }
                    _ => false,
                };
                if covered_by_coal {
                    choice[k * each + x] = NONE;
                }
            }
        }
        type SkipKey = (u32, ObjectPropertyExpression, Vec<(u32, u32)>);
        type SkipWork = (u32, ObjectPropertyExpression, Vec<(u32, u32)>, u32);
        let mut skip_map: BTreeMap<SkipKey, u32> = BTreeMap::new();
        let mut skip_queue: Vec<SkipWork> = Vec::new();
        let mut emitted_pk_u: BTreeSet<(usize, u32)> = BTreeSet::new();
        s.grow(count.saturating_mul(size_of::<Vec<(ObjectPropertyExpression, u32, u32)>>()))?;
        let mut by_prof_list: Vec<Vec<(ObjectPropertyExpression, u32, u32)>> =
            vec![Vec::new(); count];
        for &(k, ref p, u_id, pt) in &profile_exist {
            s.push(&mut by_prof_list[k], (p.clone(), u_id, pt))?;
        }
        let prof_avoids = |k: usize, avoid_ns: &[u32]| -> Result<Option<bool>, Error> {
            if k == 0 || prof_has_nameless[k] {
                return Ok(Some(false));
            }
            let nodes_k = &prof_nodes[k];
            let inds_k = &prof_inds[k];
            if !s.spend(nodes_k.len().max(1))? {
                return Ok(None);
            }
            let has_named_holder = !inds_k.is_empty()
                || nodes_k.iter().any(|&n| {
                    tax.node(n as usize)
                        .classes
                        .iter()
                        .any(|c| !ours(c.as_str()))
                });
            if !has_named_holder {
                return Ok(Some(false));
            }
            let ind_has = |idx: u32, a: u32| -> bool {
                let pair = (idx as u64) << 32 | a as u64;
                types.binary_search(&pair).is_ok()
            };
            for &nb in avoid_ns {
                if !s.spend(1 + nodes_k.len() + inds_k.len())? {
                    return Ok(None);
                }
                if nodes_k.iter().any(|&n| rows.has(n, nb))
                    || inds_k.iter().any(|&i| ind_has(i, nb))
                {
                    return Ok(Some(false));
                }
            }
            Ok(Some(true))
        };
        let prof_is_func_hv =
            |k: usize, p: &ObjectPropertyExpression| -> Result<Option<bool>, Error> {
                if k == 0 || prof_has_nameless[k] {
                    return Ok(Some(false));
                }
                let Some(fhvs) = func_hv_nodes.get(p) else {
                    return Ok(Some(false));
                };
                let nodes_k = &prof_nodes[k];
                let inds_k = &prof_inds[k];
                if nodes_k.is_empty() && inds_k.is_empty() {
                    return Ok(Some(false));
                }
                let ind_has = |idx: u32, a: u32| -> bool {
                    let pair = (idx as u64) << 32 | a as u64;
                    types.binary_search(&pair).is_ok()
                };
                for &n in nodes_k {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !fhvs.iter().any(|&na| rows.has(n, na)) {
                        return Ok(Some(false));
                    }
                }
                for &i in inds_k {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !fhvs.iter().any(|&na| ind_has(i, na)) {
                        return Ok(Some(false));
                    }
                }
                Ok(Some(true))
            };
        for (k, p, u_id, p_target) in profile_exist {
            // When every holder of `P_k` is functional on `p` and already has a named
            // `ObjectHasValue(p, ind)` successor, that named individual already carries its
            // own profile, so `P_k ⊑ ∃p.U_id` creates no fresh anonymous element.
            let Some(is_fhv) = prof_is_func_hv(k, &p)? else {
                return Ok(None);
            };
            if is_fhv {
                keep(
                    &mut owned,
                    K::SubClassOf(
                        C::Class(profile(k as u32)),
                        C::ObjectSomeValuesFrom(p, Box::new(C::Class(coalesced(u_id)))),
                    ),
                    s,
                )?;
                continue;
            }
            let mut target_cls = profile(p_target);
            if let Some(q) = inv_map.get(&p)
                && let Some(&(u_q_id, _)) = by_prof_prop.get(&(p_target as usize, q.clone()))
            {
                let mut can_skip = false;
                let mut witness_u: Option<u32> = None;
                let mut extra_guards: Vec<(u32, u32)> = Vec::new();
                if let Some(Some(avoid_ns)) = coalesced_nodes.get(u_q_id as usize) {
                    let Some(avoids) = prof_avoids(k, avoid_ns)? else {
                        return Ok(None);
                    };
                    if avoids {
                        can_skip = true;
                        witness_u = Some(u_q_id);
                    }
                }
                // When every holder of `P_k` satisfies multiple `A_i ⊑ ∀p.F_i` whose targets
                // carry distinct profiles `pf_i`, any `p`-successor lies in `⋂ F_i`. Track
                // coverage by right-side ID: omit a coalesced `q`-clause only when some `pf_i`
                // is genuinely exempt from it or `P_k` avoids its complement filler; otherwise
                // retain an explicit guard from a covering `pf_i` or fall back to `profile(p_target)`.
                if !can_skip
                    && k > 0
                    && !prof_has_nameless[k]
                    && let Some(list) = univ_named.get(&p)
                    && let Some(coal_entries) = by_prof_coal.get(&(p_target as usize, q.clone()))
                {
                    let nodes_k = &prof_nodes[k];
                    let inds_k = &prof_inds[k];
                    if !nodes_k.is_empty() || !inds_k.is_empty() {
                        let ind_has = |idx: u32, a: u32| -> bool {
                            let pair = (idx as u64) << 32 | a as u64;
                            types.binary_search(&pair).is_ok()
                        };
                        let mut pfs: Vec<u32> = Vec::new();
                        for &(na, nf) in list {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            let ok_first = if let Some(&n0) = nodes_k.first() {
                                rows.has(n0, na)
                            } else {
                                ind_has(inds_k[0], na)
                            };
                            if !ok_first {
                                continue;
                            }
                            let pf = profiles.node[nf as usize];
                            if pf > 0 && !pfs.contains(&pf) {
                                if !s.spend(nodes_k.len() + inds_k.len())? {
                                    return Ok(None);
                                }
                                if nodes_k.iter().all(|&n| rows.has(n, na))
                                    && inds_k.iter().all(|&i| ind_has(i, na))
                                {
                                    s.push(&mut pfs, pf)?;
                                }
                            }
                        }
                        if pfs.len() >= 2 {
                            let mut needed_ns: Vec<u32> = Vec::new();
                            let mut needed_cs: Vec<Class> = Vec::new();
                            let mut all_covered = true;
                            for (cx, c_id, comp_cls, avoided_node) in coal_entries {
                                if !s.spend(1)? {
                                    return Ok(None);
                                }
                                if pfs.iter().any(|&pf| profiles.exempt(pf, *c_id as usize)) {
                                    continue;
                                }
                                if let Some(nb) = avoided_node {
                                    let Some(av) = prof_avoids(k, &[*nb])? else {
                                        return Ok(None);
                                    };
                                    if av {
                                        s.push(&mut needed_ns, *nb)?;
                                        s.grow(size_of::<Class>())?;
                                        needed_cs.push(comp_cls.clone());
                                        continue;
                                    }
                                }
                                if let Some(j) = pfs.iter().find_map(|&pf| {
                                    let j = choice[pf as usize * each + *cx];
                                    (j != NONE).then_some(j)
                                }) {
                                    s.push(&mut extra_guards, (*c_id, j))?;
                                } else {
                                    all_covered = false;
                                    break;
                                }
                            }
                            if all_covered {
                                if !needed_cs.is_empty() {
                                    needed_ns.sort_unstable();
                                    needed_ns.dedup();
                                    needed_cs.sort();
                                    needed_cs.dedup();
                                    let key = (q.clone(), needed_cs);
                                    let uid = if let Some(&id) = coalesced_map.get(&key) {
                                        id
                                    } else {
                                        let id = coalesced_map.len() as u32;
                                        let u_cls = coalesced(id);
                                        for comp_cls in &key.1 {
                                            keep(
                                                &mut owned,
                                                K::SubClassOf(
                                                    C::Class(u_cls.clone()),
                                                    C::Class(comp_cls.clone()),
                                                ),
                                                s,
                                            )?;
                                        }
                                        s.grow(
                                            size_of::<(ObjectPropertyExpression, Vec<Class>)>()
                                                + key.1.len() * size_of::<Class>()
                                                + needed_ns.len() * size_of::<u32>()
                                                + 64,
                                        )?;
                                        coalesced_map.insert(key, id);
                                        coalesced_nodes.push(Some(needed_ns));
                                        id
                                    };
                                    witness_u = Some(uid);
                                }
                                extra_guards.sort_unstable();
                                extra_guards.dedup();
                                can_skip = true;
                            }
                        }
                    }
                }
                if can_skip {
                    if let Some(w_u) = witness_u
                        && emitted_pk_u.insert((k, w_u))
                    {
                        keep(
                            &mut owned,
                            K::SubClassOf(C::Class(profile(k as u32)), C::Class(coalesced(w_u))),
                            s,
                        )?;
                    }
                    let skey = (p_target, q.clone(), extra_guards);
                    let sid = if let Some(&id) = skip_map.get(&skey) {
                        id
                    } else {
                        let id = skip_map.len() as u32;
                        s.grow(
                            size_of::<(u32, ObjectPropertyExpression, Vec<(u32, u32)>)>()
                                + 2 * skey.2.len() * size_of::<(u32, u32)>()
                                + 64,
                        )?;
                        let eg_clone = skey.2.clone();
                        skip_map.insert(skey, id);
                        s.push(&mut skip_queue, (p_target, q.clone(), eg_clone, id))?;
                        id
                    };
                    target_cls = skip_profile(sid);
                }
            }
            let filler = and(vec![C::Class(coalesced(u_id)), C::Class(target_cls)]);
            keep(
                &mut owned,
                K::SubClassOf(
                    C::Class(profile(k as u32)),
                    C::ObjectSomeValuesFrom(p, Box::new(filler)),
                ),
                s,
            )?;
        }
        let mut sq_head = 0usize;
        while sq_head < skip_queue.len() {
            let (pt, q, extra_guards, sid) = skip_queue[sq_head].clone();
            sq_head += 1;
            let scls = skip_profile(sid);
            for (c_id, j) in extra_guards {
                keep(
                    &mut owned,
                    K::SubClassOf(C::Class(scls.clone()), C::Class(guard_of(c_id as usize, j))),
                    s,
                )?;
            }
            for (x, &c) in live.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let j = choice[pt as usize * each + x];
                if j != NONE {
                    // The parent already witnesses `∃q.owl:Thing` for this
                    // `p`-successor when `q = inv(p)`, so omit guards for
                    // `∃q.owl:Thing` / `≥1 q.owl:Thing`.
                    let right = &clauses.rights[c as usize];
                    let back_witnessed =
                        (!right.is_empty()).then(|| match &right[j as usize % right.len()] {
                            C::ObjectSomeValuesFrom(p2, f) => {
                                p2 == &q && is(f, crate::vocab::OWL_THING)
                            }
                            C::ObjectMinCardinality(1, p2, f) => {
                                p2 == &q
                                    && f.as_deref().is_none_or(|e| is(e, crate::vocab::OWL_THING))
                            }
                            _ => false,
                        }) == Some(true);
                    if !back_witnessed {
                        keep(
                            &mut owned,
                            K::SubClassOf(
                                C::Class(scls.clone()),
                                C::Class(guard_of(c as usize, j)),
                            ),
                            s,
                        )?;
                    }
                }
            }
            for (p2, u2, pt2) in &by_prof_list[pt as usize] {
                if p2 == &q {
                    continue;
                }
                let Some(is_fhv2) = prof_is_func_hv(pt as usize, p2)? else {
                    return Ok(None);
                };
                if is_fhv2 {
                    keep(
                        &mut owned,
                        K::SubClassOf(
                            C::Class(scls.clone()),
                            C::ObjectSomeValuesFrom(p2.clone(), Box::new(C::Class(coalesced(*u2)))),
                        ),
                        s,
                    )?;
                    continue;
                }
                let mut target2 = profile(*pt2);
                if let Some(q2) = inv_map.get(p2)
                    && let Some(&(u_q2_id, _)) = by_prof_prop.get(&(*pt2 as usize, q2.clone()))
                    && let Some(Some(avoid_ns2)) = coalesced_nodes.get(u_q2_id as usize)
                {
                    let ok2 = if pt == 0 && q2 == &q {
                        true
                    } else {
                        let Some(av) = prof_avoids(pt as usize, avoid_ns2)? else {
                            return Ok(None);
                        };
                        av
                    };
                    if ok2 {
                        keep(
                            &mut owned,
                            K::SubClassOf(C::Class(scls.clone()), C::Class(coalesced(u_q2_id))),
                            s,
                        )?;
                        let skey2 = (*pt2, q2.clone(), Vec::new());
                        let sid2 = if let Some(&id) = skip_map.get(&skey2) {
                            id
                        } else {
                            let id = skip_map.len() as u32;
                            s.grow(
                                size_of::<(u32, ObjectPropertyExpression, Vec<(u32, u32)>)>() + 64,
                            )?;
                            skip_map.insert(skey2, id);
                            s.push(&mut skip_queue, (*pt2, q2.clone(), Vec::new(), id))?;
                            id
                        };
                        target2 = skip_profile(sid2);
                    }
                }
                let f2 = and(vec![C::Class(coalesced(*u2)), C::Class(target2)]);
                keep(
                    &mut owned,
                    K::SubClassOf(
                        C::Class(scls.clone()),
                        C::ObjectSomeValuesFrom(p2.clone(), Box::new(f2)),
                    ),
                    s,
                )?;
            }
        }
    }
    // The guard of each disjunct that a profile chose. The classes of the profiles and
    // of the guards of one right side are made once and copied into each axiom.
    let mut chosen: Vec<(u32, u32)> = Vec::new();
    let mut axioms = 0usize;
    let placed_from = owned.len();
    // Each tree edge costs an inclusion. Only build it for a wide
    // matrix, and bound the edges and guard inclusions together by
    // the same work limit as the uncompressed matrix.
    let grouped = count >= 64 && each >= 64 && count * (each + 2) <= PROFILE_AXIOMS;
    let mut staging = Held::new(s.meter);
    let mut order = Vec::new();
    if grouped {
        // A group and guard name, including temporary formatting buffers,
        // stay live until keep charges their retained strings. All indices
        // fit in u32. Sorting puts similar rows next to each other without
        // changing the original profile ids that the bound refers to.
        staging.grow(4 * (OURS.len() + 32), s)?;
        staging.reserve_vec(&mut order, count, s)?;
        for (k, row) in choice.chunks_exact(each).enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            order.push((row, k as u32));
        }
        sort(&mut order, s.limits)?;
        if !groups(&order, 0, count, &mut owned, s)? {
            return Ok(None);
        }
    }
    let mut names = Held::new(s.meter);
    let mut profile_classes: Vec<Class> = Vec::new();
    let mut guards: Vec<(u32, Class)> = Vec::new();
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
        if grouped {
            let mut lo = 0;
            while lo < count {
                let j = order[lo].0[x];
                let mut hi = lo + 1;
                while hi < count && order[hi].0[x] == j {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    hi += 1;
                }
                if j != NONE {
                    if !emit_run(
                        &order,
                        0..count,
                        &(lo..hi),
                        &guard_of(c as usize, j),
                        &mut owned,
                        s,
                    )? {
                        return Ok(None);
                    }
                    s.push(&mut chosen, (c, j))?;
                }
                lo = hi;
            }
            continue;
        }
        if profile_classes.is_empty() {
            names.reserve_vec(&mut profile_classes, count, s)?;
            for k in 0..count as u32 {
                let class = profile(k);
                names.grow(class.as_str().len(), s)?;
                profile_classes.push(class);
            }
        }
        guards.clear();
        for k in 0..count {
            let j = choice[k * each + x];
            if j == NONE {
                continue;
            }
            axioms += 1;
            if axioms > PROFILE_AXIOMS {
                return Ok(None);
            }
            let guard = match guards.iter().find(|(of, _)| *of == j) {
                Some((_, guard)) => guard.clone(),
                None => {
                    let guard = guard_of(c as usize, j);
                    names.grow(size_of::<(u32, Class)>() + guard.as_str().len(), s)?;
                    guards.push((j, guard.clone()));
                    s.push(&mut chosen, (c, j))?;
                    guard
                }
            };
            keep(
                &mut owned,
                K::SubClassOf(C::Class(profile_classes[k].clone()), C::Class(guard)),
                s,
            )?;
        }
    }
    drop((profile_classes, guards, names));
    // the axioms that place the profiles come first
    let placed = owned.len() - placed_from;
    owned[..placed_from + placed].rotate_left(placed_from);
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
                        picks.first(profile, &profiles.sets[profile as usize], &[], &[], c)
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
            let mut cf = Filler {
                fill: Fill {
                    tax,
                    profiles,
                    bottom,
                    left: 0,
                    sites,
                    comp_origins: &complements.origins,
                },
                s,
                made: Vec::new(),
                split: Vec::new(),
            };
            match cf.axiom(&ax, &mut owned)? {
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
            let mut cf = Filler {
                fill: Fill {
                    tax,
                    profiles,
                    bottom,
                    left: 0,
                    sites,
                    comp_origins: &complements.origins,
                },
                s,
                made: Vec::new(),
                split: Vec::new(),
            };
            match cf.axiom(&ax, &mut owned)? {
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
    Ok(Some((
        Pick {
            axioms: owned,
            placed,
        },
        width,
    )))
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

#[cfg(test)]
#[test]
fn inverse_domain_admission_stops_before_publishing() {
    let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:test:p"));
    let a = C::Class(Class::new("urn:test:A"));
    let b = C::Class(Class::new("urn:test:B"));
    let domain =
        K::ObjectPropertyDomain(p.clone(), C::ObjectUnionOf([a.clone(), b.clone()].into()));
    let conflict = K::DisjointClasses(members(vec![
        C::ObjectSomeValuesFrom(p.clone(), Box::new(a)),
        C::ObjectSomeValuesFrom(p, Box::new(b)),
    ]));
    let run = |start: usize, cancel: bool, allow: bool| {
        let limits = Limits {
            cancelled: Some(std::sync::Arc::new(move || cancel)),
            ..Limits::default()
        };
        let gate = |_: usize| allow;
        let meter = Meter::new(Some(&gate));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(start),
        };
        let result = resolve_domains(&[&conflict], &[&domain], MeteredAxioms::new(&meter), 0, &s)
            .map(|out| out.map(|out| out.len()));
        assert_eq!(meter.live(), 0);
        result
    };
    assert_eq!(run(0, false, true).unwrap(), Some(2));
    assert_eq!(run(ROW_WORK - 1, false, true).unwrap(), Some(0));
    assert!(matches!(
        run(RANGE_POLL_STEP - 1, true, true),
        Err(Error::Cancelled)
    ));
    assert!(matches!(run(0, false, false), Err(Error::Memory { .. })));
}

#[cfg(test)]
#[test]
fn leaf_optional_domains_keep_prior_lemmas_and_final_guard_work() {
    let a = C::Class(Class::new("urn:test:A"));
    let b = C::Class(Class::new("urn:test:B"));
    let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:test:p"));
    let domain =
        K::ObjectPropertyDomain(p.clone(), C::ObjectUnionOf([a.clone(), b.clone()].into()));
    let prior = K::SubClassOf(a.clone(), b.clone());
    let conflict = K::DisjointClasses(members(vec![
        C::ObjectSomeValuesFrom(p.clone(), Box::new(a)),
        C::ObjectSomeValuesFrom(p, Box::new(b)),
    ]));
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(ROW_WORK - 4096),
    };
    let mut out = MeteredAxioms::new(&meter);
    out.push(prior.clone(), &s).unwrap();
    let out = resolve_domains(&[&prior; 64], &[&domain; 64], out, 0, &s)
        .unwrap()
        .unwrap();
    assert_eq!(out.as_slice(), std::slice::from_ref(&prior));
    assert!(s.spend(RANGE_POLL_STEP).unwrap());
    drop(out);
    assert_eq!(meter.live(), 0);

    // One output slot left, and two possible matches in the final axiom.
    s.work.set(0);
    let mut out = MeteredAxioms::new(&meter);
    for _ in 1..LEMMAS {
        out.push(prior.clone(), &s).unwrap();
    }
    let mut candidates = vec![&prior; 2 * RANGE_POLL_STEP];
    candidates.push(&conflict);
    let out = resolve_domains(&candidates, &[&domain], out, 0, &s)
        .unwrap()
        .unwrap();
    assert_eq!(out.len(), LEMMAS);
    assert_ne!(out.as_slice().last(), Some(&prior));
    drop(out);
    assert_eq!(meter.live(), 0);
    for (remaining, candidate) in [(82_112, &conflict), (128, &prior)] {
        s.work.set(ROW_WORK - remaining);
        let mut out = MeteredAxioms::new(&meter);
        for _ in 1..LEMMAS {
            out.push(prior.clone(), &s).unwrap();
        }
        let out = resolve_domains(&[candidate; 64], &[&domain; 64], out, 0, &s)
            .unwrap()
            .unwrap();
        let hit = candidate == &conflict;
        assert_eq!(out.len(), LEMMAS - usize::from(!hit));
        assert_eq!(out.as_slice().last() != Some(&prior), hit);
        // The refinement that consumes the result spends one unit per entry.
        // Only the first matching orientation was needed to fill the cap.
        if hit {
            for _ in out.as_slice() {
                assert!(s.spend(1).unwrap());
            }
        } else {
            assert!(s.spend(1).unwrap());
        }
        drop(out);
        assert_eq!(meter.live(), 0);
    }
}

#[cfg(test)]
#[test]
fn leaf_optional_domains_leave_the_entire_refinement_and_guard() {
    use super::tests::{class, ontology};
    let input = ontology(
        "ObjectPropertyDomain(:p ObjectUnionOf(:A :B)) DisjointUnion(:U :L :R)
         DisjointClasses(ObjectSomeValuesFrom(:q :C) ObjectSomeValuesFrom(:g :D))",
    );
    let find = |f: fn(&K) -> bool| input.iter().map(|a| &a.kind).find(|k| f(k)).unwrap();
    let domain = find(|a| matches!(a, K::ObjectPropertyDomain(..)));
    let union = find(|a| matches!(a, K::DisjointUnion(..)));
    let miss = find(|a| matches!(a, K::DisjointClasses(..)));
    let prior = K::SubClassOf(C::Class(class("A")), C::Class(class("B")));
    let triggers = [domain, union];
    for remaining in [11, 8192] {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let (mut refined, _) = variant(&triggers, false, 0, None, None, &s)
            .unwrap()
            .unwrap();
        assert!(refined.len() >= 3);
        let mut out = MeteredAxioms::new(&meter);
        out.push(prior.clone(), &s).unwrap();
        s.work.set(ROW_WORK - remaining);
        let out = if remaining == 11 {
            resolve_domains(&[miss; 2], &triggers, out, refined.len(), &s)
        } else {
            resolve_domains(&[miss; 64], &[domain; 64], out, refined.len(), &s)
        }
        .unwrap()
        .unwrap();
        assert_eq!(out.as_slice(), std::slice::from_ref(&prior));
        out.transfer_into(&mut refined, &s).unwrap();
        for _ in &refined {
            assert!(s.spend(1).unwrap(), "{remaining}");
        }
        let guard = if remaining == 11 { 1 } else { RANGE_POLL_STEP };
        assert!(s.spend(guard).unwrap(), "{remaining}");
        meter.free(heap(&refined) + vec_bytes(&refined));
        assert_eq!(meter.live(), 0);
    }
}

#[test]
fn profile_intervals_preserve_exactly_the_selected_guards() {
    // A non-power-of-two tree, with profile ids in a different order
    // from their rows. Check every possible half-open run.
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let order: Vec<_> = (0..13).map(|i| (&[][..], (7 * i) % 13)).collect();
    let mut owned = Vec::new();
    assert!(groups(&order, 0, order.len(), &mut owned, &s).unwrap());
    for start in 0..order.len() {
        for end in start + 1..=order.len() {
            let guard = guard_of(start, end as u32);
            assert!(
                emit_run(
                    &order,
                    0..order.len(),
                    &(start..end),
                    &guard,
                    &mut owned,
                    &s
                )
                .unwrap()
            );
        }
    }
    let rows: Vec<_> = owned.iter().collect();
    let (result, _) = super::tests::classify(&rows, &limits);
    assert!(result.complete && result.consistent);
    for (i, &(_, id)) in order.iter().enumerate() {
        for start in 0..order.len() {
            for end in start + 1..=order.len() {
                assert_eq!(
                    result
                        .taxonomy
                        .is_subclass(&profile(id), &guard_of(start, end as u32)),
                    (start..end).contains(&i)
                );
            }
        }
    }
}

#[cfg(test)]
#[test]
fn assigned_guard_deduplication_preserves_taxonomy_and_realization() {
    use super::tests::{classify as whole, ontology};
    let body = "
        DisjointClasses(:M :F)
        DisjointClasses(:P :Q)
        SubClassOf(:Person ObjectUnionOf(:M :F))
        SubClassOf(:Agent ObjectUnionOf(:P :Q))
        SubClassOf(:Worker ObjectUnionOf(:X :Y))
        SubClassOf(:Student ObjectUnionOf(:U :V))
        SubClassOf(:M :Person)
        SubClassOf(:F :Person)
        ClassAssertion(:Person :a)
        ClassAssertion(:M :a)
        ClassAssertion(:Person :b)
        ClassAssertion(:F :b)
        ClassAssertion(:Agent :c)
        ClassAssertion(:Worker :c)
        ClassAssertion(:Student :c)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, orig) = whole(
        &rows,
        &Limits {
            bounds: false,
            ..Limits::default()
        },
    );
    assert!(reference.complete);
    for threads in [1, 4] {
        let (got, sat) = whole(
            &rows,
            &Limits {
                threads,
                ..Limits::default()
            },
        );
        assert!(got.complete);
        assert_eq!(got.taxonomy.nodes(), reference.taxonomy.nodes());
        assert_eq!(sat.realization(), orig.realization());
    }
}
