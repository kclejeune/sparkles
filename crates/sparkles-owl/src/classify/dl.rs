//! What the axioms outside OWL 2 EL need of the classifier (roadmap item 603): whether
//! each is Horn, so that the deterministic rules of the Horn description logics suffice
//! for it, or needs case analysis, and whether a non-Horn axiom is global, so that its
//! premise holds in every context.
//!
//! An axiom is Horn when the clause it stands for has at most one disjunct. The polarity
//! counts of Krötzsch, Rudolph and Hitzler (*Complexities of Horn Description Logics*, ACM
//! TOCL 2013) give the number: for a class expression, how many disjuncts it adds to the
//! clause in a positive position and in a negative one. A disjunction or an enumeration of
//! several individuals in a positive position, a complement or a universal restriction in a
//! negative position, a maximum cardinality above one in a positive position and a minimum
//! above one in a negative position each add one. Data ranges count the same way. A finite
//! value space is a disjunction that the syntax does not show, which the datatype rules of
//! a later phase count.
//!
//! An axiom is global when it is not ⊥-local for the empty signature (Cuenca Grau,
//! Horrocks, Kazakov and Sattler, *Modular Reuse of Ontologies*, JAIR 2008): it does not
//! become a tautology when every class and property is empty, so its premise holds
//! everywhere, as in `⊤ ⊑ A ⊔ B` or `¬A ⊑ B`.

use crate::model::*;
use crate::vocab;

/// The rules a run needs, from the cheapest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// every axiom is inside OWL 2 EL
    #[default]
    El,
    /// every axiom is Horn
    Horn,
    /// some axiom needs case analysis
    Disjunctive,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::El => "el",
            Tier::Horn => "horn",
            Tier::Disjunctive => "disjunctive",
        }
    }
}

/// What an axiom outside OWL 2 EL needs: whether it is Horn, and, when it is not,
/// whether it is global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub horn: bool,
    pub global: bool,
}

/// The counts of disjuncts a class expression or a data range adds to a clause, in a
/// positive position and in a negative one, capped at two, which is all that matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pl {
    pos: u8,
    neg: u8,
}

const fn pl(pos: u8, neg: u8) -> Pl {
    Pl {
        pos: if pos > 2 { 2 } else { pos },
        neg: if neg > 2 { 2 } else { neg },
    }
}

fn add(a: u8, b: u8) -> u8 {
    (a + b).min(2)
}

struct PollState<'a, E> {
    step: usize,
    visited: usize,
    poll: &'a mut dyn FnMut() -> Result<(), E>,
}

impl<E> PollState<'_, E> {
    #[inline]
    fn tick(&mut self) -> Result<(), E> {
        self.visited += 1;
        if self.visited.is_multiple_of(self.step) {
            (self.poll)()?;
        }
        Ok(())
    }
}

/// The counts of a class expression, computed without heap allocation and polling
/// cooperatively every `state.step` nodes.
fn class<E>(c: &ClassExpression, state: &mut PollState<'_, E>) -> Result<Pl, E> {
    use ClassExpression as C;
    state.tick()?;
    Ok(match c {
        C::Class(c) => class_name_pl(c),
        C::ObjectIntersectionOf(cs) => {
            let (mut max_pos, mut sum_neg) = (0u8, 0u8);
            for c in cs {
                let p = class(c, state)?;
                max_pos = max_pos.max(p.pos);
                sum_neg = add(sum_neg, p.neg);
            }
            pl(max_pos, sum_neg)
        }
        C::ObjectUnionOf(cs) => {
            let (mut sum_pos, mut max_neg) = (0u8, 0u8);
            for c in cs {
                let p = class(c, state)?;
                sum_pos = add(sum_pos, p.pos);
                max_neg = max_neg.max(p.neg);
            }
            pl(sum_pos, max_neg)
        }
        C::ObjectComplementOf(c) => {
            let p = class(c, state)?;
            pl(p.neg, p.pos)
        }
        C::ObjectOneOf(is) => pl(is.len().min(2) as u8, 0),
        C::ObjectSomeValuesFrom(_, f) => {
            let p = class(f, state)?;
            pl(p.pos.max(1), p.neg)
        }
        C::ObjectAllValuesFrom(_, f) => {
            let p = class(f, state)?;
            pl(p.pos, p.neg.max(1))
        }
        C::ObjectHasValue(..) | C::ObjectHasSelf(_) | C::DataHasValue(..) => pl(1, 0),
        C::ObjectMinCardinality(n, _, f) => {
            let p = match f.as_deref() {
                Some(f) => class(f, state)?,
                None => pl(0, 0),
            };
            at_least(*n, p)
        }
        C::ObjectMaxCardinality(n, _, f) => {
            let p = match f.as_deref() {
                Some(f) => class(f, state)?,
                None => pl(0, 0),
            };
            at_most(*n, p)
        }
        C::ObjectExactCardinality(n, _, f) => {
            let p = match f.as_deref() {
                Some(f) => class(f, state)?,
                None => pl(0, 0),
            };
            both(at_least(*n, p), at_most(*n, p))
        }
        C::DataSomeValuesFrom(_, r) => {
            let p = data(r, state)?;
            pl(p.pos.max(1), p.neg)
        }
        C::DataAllValuesFrom(_, r) => {
            let p = data(r, state)?;
            pl(p.pos, p.neg.max(1))
        }
        C::DataMinCardinality(n, _, r) => {
            let p = match r.as_ref() {
                Some(r) => data(r, state)?,
                None => pl(1, 0),
            };
            at_least(*n, p)
        }
        C::DataMaxCardinality(n, _, r) => {
            let p = match r.as_ref() {
                Some(r) => data(r, state)?,
                None => pl(1, 0),
            };
            at_most(*n, p)
        }
        C::DataExactCardinality(n, _, r) => {
            let p = match r.as_ref() {
                Some(r) => data(r, state)?,
                None => pl(1, 0),
            };
            both(at_least(*n, p), at_most(*n, p))
        }
    })
}

fn class_name_pl(c: &Class) -> Pl {
    match c.as_str() {
        vocab::OWL_THING | vocab::OWL_NOTHING => pl(0, 0),
        _ => pl(1, 0),
    }
}

/// `≥n R.F`, F's counts being `f`: an existential in a positive position, and in a
/// negative position the dual `≤n-1 R.F` in a positive one.
fn at_least(n: u32, f: Pl) -> Pl {
    if n == 0 {
        return pl(0, 0);
    }
    pl(f.pos.max(1), at_most(n - 1, f).pos)
}

/// `≤n R.F`, the negation of `≥n+1 R.F`, whose filler keeps its position there: in a
/// positive position it is `∀R.¬F` for n zero, one disjunct more than F's negative count
/// for n one, and a disjunction for n above one; in a negative position it is the
/// existential `≥n+1 R.F`.
fn at_most(n: u32, f: Pl) -> Pl {
    let pos = match n {
        0 => f.neg,
        1 => add(1, f.neg),
        _ => 2,
    };
    pl(pos, f.pos.max(1))
}

/// An intersection of two counts.
fn both(a: Pl, b: Pl) -> Pl {
    pl(a.pos.max(b.pos), add(a.neg, b.neg))
}

/// The counts of a data range: a datatype, a value or a restriction is one disjunct, a
/// union adds its operands', an enumeration counts its values.
fn data<E>(r: &DataRange, state: &mut PollState<'_, E>) -> Result<Pl, E> {
    state.tick()?;
    Ok(match r {
        DataRange::Datatype(_) | DataRange::DatatypeRestriction(..) => pl(1, 0),
        DataRange::IntersectionOf(rs) => {
            let (mut max_pos, mut sum_neg) = (0u8, 0u8);
            for r in rs {
                let p = data(r, state)?;
                max_pos = max_pos.max(p.pos);
                sum_neg = add(sum_neg, p.neg);
            }
            pl(max_pos, sum_neg)
        }
        DataRange::UnionOf(rs) => {
            let (mut sum_pos, mut max_neg) = (0u8, 0u8);
            for r in rs {
                let p = data(r, state)?;
                sum_pos = add(sum_pos, p.pos);
                max_neg = max_neg.max(p.neg);
            }
            pl(sum_pos, max_neg)
        }
        DataRange::ComplementOf(r) => {
            let p = data(r, state)?;
            pl(p.neg, p.pos)
        }
        DataRange::OneOf(ls) => pl(ls.len().min(2) as u8, 0),
    })
}

/// Whether a class expression is empty when every class and property is.
fn bottom<E>(c: &ClassExpression, state: &mut PollState<'_, E>) -> Result<bool, E> {
    use ClassExpression as C;
    state.tick()?;
    Ok(match c {
        C::Class(c) => c.as_str() != vocab::OWL_THING,
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                if bottom(c, state)? {
                    return Ok(true);
                }
            }
            false
        }
        C::ObjectUnionOf(cs) => {
            for c in cs {
                if !bottom(c, state)? {
                    return Ok(false);
                }
            }
            true
        }
        C::ObjectComplementOf(c) => top(c, state)?,
        // the individuals of the signature are not emptied
        C::ObjectOneOf(_) => false,
        C::ObjectSomeValuesFrom(p, f) => !is_top_role(p) || bottom(f, state)?,
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => !is_top_role(p),
        C::ObjectMinCardinality(n, p, f) | C::ObjectExactCardinality(n, p, f) => {
            *n > 0
                && (!is_top_role(p)
                    || match f.as_deref() {
                        Some(f) => bottom(f, state)?,
                        None => false,
                    })
        }
        // the top property relates every element to every other, so `∀U.F` is empty
        // when F is
        C::ObjectAllValuesFrom(p, f) => is_top_role(p) && bottom(f, state)?,
        C::DataSomeValuesFrom(ps, _) => ps.iter().all(|d| !is_top_data(d)),
        C::DataHasValue(d, _) => !is_top_data(d),
        C::DataMinCardinality(n, d, _) | C::DataExactCardinality(n, d, _) => {
            *n > 0 && !is_top_data(d)
        }
        C::ObjectMaxCardinality(..) => false,
        C::DataAllValuesFrom(..) | C::DataMaxCardinality(..) => false,
    })
}

/// Whether a class expression is everything when every class and property is empty.
fn top<E>(c: &ClassExpression, state: &mut PollState<'_, E>) -> Result<bool, E> {
    use ClassExpression as C;
    state.tick()?;
    Ok(match c {
        C::Class(c) => c.as_str() == vocab::OWL_THING,
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                if !top(c, state)? {
                    return Ok(false);
                }
            }
            true
        }
        C::ObjectUnionOf(cs) => {
            for c in cs {
                if top(c, state)? {
                    return Ok(true);
                }
            }
            false
        }
        C::ObjectComplementOf(c) => bottom(c, state)?,
        C::ObjectAllValuesFrom(p, f) => !is_top_role(p) || top(f, state)?,
        C::ObjectMaxCardinality(_, p, f) | C::ObjectExactCardinality(0, p, f) => {
            !is_top_role(p)
                || match f.as_deref() {
                    Some(f) => bottom(f, state)?,
                    None => false,
                }
        }
        C::ObjectMinCardinality(0, ..) | C::DataMinCardinality(0, ..) => true,
        C::DataAllValuesFrom(ps, _) => ps.iter().all(|d| !is_top_data(d)),
        C::DataMaxCardinality(_, d, _) | C::DataExactCardinality(0, d, _) => !is_top_data(d),
        _ => false,
    })
}

fn is_top_role(p: &ObjectPropertyExpression) -> bool {
    p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
}

fn is_top_data(d: &DataProperty) -> bool {
    d.as_str() == vocab::OWL_TOP_DATA_PROPERTY
}

/// The counts of the clauses an axiom stands for, as the largest number of disjuncts of
/// one of them, and whether one of them is not ⊥-local for the empty signature. Axioms
/// about properties alone are Horn and local.
fn clauses<E>(
    ax: &AxiomKind,
    state: &mut PollState<'_, E>,
    report_global: bool,
) -> Result<(u8, bool), E> {
    use AxiomKind as K;
    // C ⊑ D has ¬C ⊔ D as its clause
    let sub = |c: Pl, d: Pl| add(c.neg, d.pos);
    Ok(match ax {
        K::SubClassOf(c, d) => {
            let most = sub(class(c, state)?, class(d, state)?);
            let global = report_global && most > 1 && !bottom(c, state)? && !top(d, state)?;
            (most, global)
        }
        K::EquivalentClasses(cs) => {
            let mut best_pos: [(u8, usize); 2] = [(0, usize::MAX); 2];
            let mut best_neg: [(u8, usize); 2] = [(0, usize::MAX); 2];
            for (i, c) in cs.iter().enumerate() {
                let p = class(c, state)?;
                if best_pos[0].1 == usize::MAX || p.pos > best_pos[0].0 {
                    best_pos = [(p.pos, i), best_pos[0]];
                } else if best_pos[1].1 == usize::MAX || p.pos > best_pos[1].0 {
                    best_pos[1] = (p.pos, i);
                }
                if best_neg[0].1 == usize::MAX || p.neg > best_neg[0].0 {
                    best_neg = [(p.neg, i), best_neg[0]];
                } else if best_neg[1].1 == usize::MAX || p.neg > best_neg[1].0 {
                    best_neg[1] = (p.neg, i);
                }
            }
            let mut most = 0u8;
            for &(neg, i) in &best_neg {
                if i == usize::MAX {
                    continue;
                }
                for &(pos, j) in &best_pos {
                    if j != usize::MAX && i != j {
                        most = most.max(add(neg, pos));
                    }
                }
            }
            // Report `global` only when a disjunctive direction `cs[i] ⊑ cs[j]` (`i != j`,
            // `add(p_i.neg, p_j.pos) > 1`) is not ⊥-local (`!bottom(cs[i]) && !top(cs[j])`).
            let global = if report_global && most > 1 {
                let mut best_nonbot_neg: [(u8, usize); 2] = [(0, usize::MAX); 2];
                let mut best_nontop_pos: [(u8, usize); 2] = [(0, usize::MAX); 2];
                for (i, c) in cs.iter().enumerate() {
                    let p = class(c, state)?;
                    if (best_nonbot_neg[1].1 == usize::MAX || p.neg > best_nonbot_neg[1].0)
                        && !bottom(c, state)?
                    {
                        if best_nonbot_neg[0].1 == usize::MAX || p.neg > best_nonbot_neg[0].0 {
                            best_nonbot_neg = [(p.neg, i), best_nonbot_neg[0]];
                        } else {
                            best_nonbot_neg[1] = (p.neg, i);
                        }
                    }
                    if (best_nontop_pos[1].1 == usize::MAX || p.pos > best_nontop_pos[1].0)
                        && !top(c, state)?
                    {
                        if best_nontop_pos[0].1 == usize::MAX || p.pos > best_nontop_pos[0].0 {
                            best_nontop_pos = [(p.pos, i), best_nontop_pos[0]];
                        } else {
                            best_nontop_pos[1] = (p.pos, i);
                        }
                    }
                }
                let mut found = false;
                for &(neg, i) in &best_nonbot_neg {
                    if i == usize::MAX {
                        continue;
                    }
                    for &(pos, j) in &best_nontop_pos {
                        if j != usize::MAX && i != j && add(neg, pos) > 1 {
                            found = true;
                            break;
                        }
                    }
                    if found {
                        break;
                    }
                }
                found
            } else {
                false
            };
            (most, global)
        }
        K::DisjointClasses(cs) => {
            let (_, most) = disjoint_counts(cs, state)?;
            let mut non_bot = 0;
            if report_global && most > 1 {
                for c in cs {
                    if !bottom(c, state)? {
                        non_bot += 1;
                        if non_bot > 1 {
                            break;
                        }
                    }
                }
            }
            (most, non_bot > 1)
        }
        K::DisjointUnion(c, cs) => {
            let (union, disjoint) = disjoint_counts(cs, state)?;
            let named = class_name_pl(c);
            let most = sub(named, union).max(sub(union, named)).max(disjoint);
            let global = if report_global && most > 1 {
                let named_top = c.as_str() == vocab::OWL_THING;
                let mut non_bot = 0;
                let mut any_top = false;
                for part in cs {
                    if !bottom(part, state)? {
                        non_bot += 1;
                        if non_bot > 1 {
                            break;
                        }
                    }
                    if named_top && !any_top {
                        any_top = top(part, state)?;
                    }
                }
                let equal = (!named_top && non_bot == 0) || (named_top && any_top);
                !(equal && non_bot <= 1)
            } else {
                false
            };
            (most, global)
        }
        K::ClassAssertion(c, _) => {
            let most = class(c, state)?.pos;
            let global = report_global && most > 1 && !top(c, state)?;
            (most, global)
        }
        K::ObjectPropertyDomain(p, c) => {
            let most = class(c, state)?.pos;
            let global = report_global && most > 1 && is_top_role(p) && !top(c, state)?;
            (most, global)
        }
        K::ObjectPropertyRange(p, c) => {
            let most = class(c, state)?.pos;
            let global = report_global && most > 1 && is_top_role(p) && !top(c, state)?;
            (most, global)
        }
        K::DataPropertyDomain(d, c) => {
            let most = class(c, state)?.pos;
            let global = report_global && most > 1 && is_top_data(d) && !top(c, state)?;
            (most, global)
        }
        // a data range is not emptied with the signature, so a range of the top data
        // property is global unless it holds of every value
        K::DataPropertyRange(d, r) => {
            let most = data(r, state)?.pos;
            let global = report_global && most > 1 && is_top_data(d) && !all_values(r, state)?;
            (most, global)
        }
        K::DatatypeDefinition(_, r) => {
            let p = data(r, state)?;
            (p.pos.max(add(p.neg, 1)), false)
        }
        // C(x) ∧ C(y) ∧ the key's values shared → x = y, an equality besides the two
        // negative occurrences of C
        K::HasKey(c, ..) => {
            let n = class(c, state)?.neg;
            (add(1, add(n, n)), false)
        }
        K::DlSafeRule(_) => (2, false),
        _ => (0, false),
    })
}

/// Count the union and pairwise clauses over single-occurrence operands. A repeated
/// operand must be empty, so it contributes only its own negative count.
fn disjoint_counts<E>(
    cs: &Multiset<ClassExpression>,
    state: &mut PollState<'_, E>,
) -> Result<(Pl, u8), E> {
    let mut parts = cs.iter().peekable();
    let (mut sum_pos, mut max_neg) = (0, 0);
    let (mut first, mut second) = (0, 0);
    let mut singles = 0;
    let mut repeated = 0;
    while let Some(part) = parts.next() {
        let counts = class(part, state)?;
        let mut duplicate = false;
        while let Some(&other) = parts.peek() {
            if !super::dl_reduce::class_eq_polled(part, other, &mut || state.tick())? {
                break;
            }
            parts.next();
            duplicate = true;
        }
        if duplicate {
            repeated = repeated.max(counts.neg);
            continue;
        }
        singles += 1;
        sum_pos = add(sum_pos, counts.pos);
        max_neg = max_neg.max(counts.neg);
        if counts.neg > first {
            second = first;
            first = counts.neg;
        } else if counts.neg > second {
            second = counts.neg;
        }
    }
    let pair = if singles < 2 { 0 } else { add(first, second) };
    Ok((pl(sum_pos, max_neg), pair.max(repeated)))
}

/// Partitions a sorted multiset into its surviving single-occurrence members and the
/// distinct members that occur at least twice.
pub(super) fn split_multiset<T: Eq>(ms: &Multiset<T>) -> (Vec<&T>, Vec<&T>) {
    let mut unique = Vec::new();
    let mut repeated = Vec::new();
    let slice = ms.as_slice();
    let mut i = 0;
    while i < slice.len() {
        let mut j = i + 1;
        while j < slice.len() && slice[j] == slice[i] {
            j += 1;
        }
        if j - i == 1 {
            unique.push(&slice[i]);
        } else {
            repeated.push(&slice[i]);
        }
        i = j;
    }
    (unique, repeated)
}

/// Whether a data range holds of every data value.
fn all_values<E>(r: &DataRange, state: &mut PollState<'_, E>) -> Result<bool, E> {
    state.tick()?;
    Ok(match r {
        DataRange::Datatype(d) => d.as_str() == vocab::RDFS_LITERAL,
        DataRange::UnionOf(rs) => {
            for r in rs {
                if all_values(r, state)? {
                    return Ok(true);
                }
            }
            false
        }
        DataRange::IntersectionOf(rs) => {
            for r in rs {
                if !all_values(r, state)? {
                    return Ok(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// What an axiom needs: whether it is Horn and, when it is not, whether it is global,
/// computed without heap allocation and polling `poll` every `poll_step` nodes.
pub(super) fn shape_polled<E>(
    ax: &AxiomKind,
    poll_step: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Shape, E> {
    shape_polled_with_visits(ax, poll_step, &mut 0, poll)
}

/// Continue the caller's cadence across profile checks and successive axioms.
pub(super) fn shape_polled_with_visits<E>(
    ax: &AxiomKind,
    poll_step: usize,
    visited: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Shape, E> {
    let mut state = PollState {
        step: poll_step.max(1),
        visited: *visited,
        poll,
    };
    state.tick()?;
    let (most, global) = clauses(ax, &mut state, true)?;
    *visited = state.visited;
    let horn = most <= 1;
    Ok(Shape {
        horn,
        global: !horn && global,
    })
}

/// Streaming, allocation-free, cooperatively polled Horn check.
pub(super) fn is_horn_polled<E>(
    ax: &AxiomKind,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let mut state = PollState {
        step: 1,
        visited: 0,
        poll,
    };
    Ok(clauses(ax, &mut state, false)?.0 <= 1)
}

/// What an axiom needs: whether it is Horn and, when it is not, whether it is global.
pub fn shape(ax: &AxiomKind) -> Shape {
    shape_polled(ax, usize::MAX, &mut || Ok::<(), ()>(())).unwrap()
}

/// The axioms outside OWL 2 EL of a run, counted by what they need.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutsideEl {
    /// Horn axioms outside OWL 2 EL
    pub horn: usize,
    /// axioms that need case analysis
    pub disjunctive: usize,
    /// the disjunctive axioms whose premise holds everywhere
    pub global: usize,
    /// the axioms the Horn rules take, which the run does not leave out
    pub taken: usize,
}

impl OutsideEl {
    pub fn add(&mut self, s: Shape) {
        if s.horn {
            self.horn += 1;
        } else {
            self.disjunctive += 1;
            if s.global {
                self.global += 1;
            }
        }
    }

    /// The tier these axioms need.
    pub fn tier(&self) -> Tier {
        if self.disjunctive > 0 {
            Tier::Disjunctive
        } else if self.horn > 0 {
            Tier::Horn
        } else {
            Tier::El
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ofn_read;

    /// The shape of the one logical axiom of a functional-style document.
    fn of(axiom: &str) -> Shape {
        let doc = ofn_read::parse(&format!(
            "Prefix(:=<http://ex.org/>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
             Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{axiom}\n)"
        ))
        .unwrap();
        let ax: Vec<&AxiomKind> = doc
            .axioms
            .iter()
            .map(|a| &a.kind)
            .filter(|k| !matches!(k, AxiomKind::Declaration(_)))
            .collect();
        assert_eq!(ax.len(), 1, "{axiom}");
        shape(ax[0])
    }

    fn horn(axiom: &str) -> bool {
        of(axiom).horn
    }

    #[test]
    fn disjunctions_count_by_their_position() {
        assert!(!horn("SubClassOf(:A ObjectUnionOf(:B :C))"));
        assert!(horn("SubClassOf(ObjectUnionOf(:B :C) :A)"));
        assert!(!horn(
            "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectUnionOf(:B :C)))"
        ));
        assert!(horn(
            "SubClassOf(ObjectSomeValuesFrom(:r ObjectUnionOf(:B :C)) :A)"
        ));
        assert!(!horn(
            "SubClassOf(:A ObjectUnionOf(ObjectSomeValuesFrom(:r :B) :C))"
        ));
        assert!(!horn("EquivalentClasses(:A ObjectUnionOf(:B :C))"));
        assert!(!horn("DisjointUnion(:A :B :C)"));
        assert!(!horn("ClassAssertion(ObjectOneOf(:a :b) :c)"));
        assert!(horn("SubClassOf(ObjectOneOf(:a :b) :C)"));
        assert!(horn("SubClassOf(:A ObjectOneOf(:a))"));
    }

    #[test]
    fn a_complement_on_the_left_is_a_disjunction() {
        assert!(!horn("SubClassOf(ObjectComplementOf(:A) :B)"));
        assert!(horn("SubClassOf(:A ObjectComplementOf(:B))"));
        assert!(horn("DisjointClasses(:A :B)"));
        assert!(horn("DisjointClasses(ObjectComplementOf(:A) :B)"));
        assert!(!horn(
            "DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:B))"
        ));
        assert!(horn(
            "SubClassOf(:A ObjectComplementOf(ObjectIntersectionOf(:B :C)))"
        ));
        assert!(!horn(
            "SubClassOf(:A ObjectComplementOf(ObjectIntersectionOf(ObjectComplementOf(:B) ObjectComplementOf(:C))))"
        ));
    }

    #[test]
    fn universals_and_counting_count_by_their_position() {
        assert!(horn("SubClassOf(:A ObjectAllValuesFrom(:r :B))"));
        assert!(!horn("SubClassOf(ObjectAllValuesFrom(:r :B) :A)"));
        assert!(horn("SubClassOf(ObjectAllValuesFrom(:r :B) owl:Nothing)"));
        assert!(horn("SubClassOf(:A ObjectMaxCardinality(1 :r :B))"));
        assert!(horn("SubClassOf(:A ObjectMaxCardinality(0 :r :B))"));
        assert!(!horn("SubClassOf(:A ObjectMaxCardinality(2 :r :B))"));
        assert!(!horn(
            "SubClassOf(:A ObjectMaxCardinality(1 :r ObjectAllValuesFrom(:s :B)))"
        ));
        assert!(!horn("SubClassOf(ObjectMaxCardinality(1 :r :B) :A)"));
        assert!(horn("SubClassOf(:A ObjectMinCardinality(3 :r :B))"));
        assert!(!horn("SubClassOf(ObjectMinCardinality(2 :r :B) :A)"));
        assert!(horn(
            "SubClassOf(ObjectMinCardinality(2 :r :B) owl:Nothing)"
        ));
        assert!(horn("SubClassOf(ObjectMinCardinality(1 :r :B) :A)"));
        assert!(!horn("SubClassOf(:A ObjectExactCardinality(2 :r :B))"));
        assert!(horn("SubClassOf(:A ObjectExactCardinality(1 :r :B))"));
        assert!(horn("SubClassOf(:A ObjectHasValue(:r :a))"));
        assert!(horn("FunctionalObjectProperty(:r)"));
        assert!(horn("ObjectPropertyRange(:r ObjectAllValuesFrom(:s :B))"));
        assert!(!horn("ObjectPropertyRange(:r ObjectUnionOf(:B :C))"));
        assert!(horn("HasKey(:C (:r) ())"));
    }

    #[test]
    fn data_ranges_count_like_classes() {
        assert!(horn("SubClassOf(:A DataAllValuesFrom(:d xsd:integer))"));
        assert!(!horn("SubClassOf(DataAllValuesFrom(:d xsd:integer) :A)"));
        assert!(horn("SubClassOf(:A DataMinCardinality(2 :d xsd:boolean))"));
        assert!(!horn("SubClassOf(DataMinCardinality(2 :d xsd:boolean) :A)"));
        assert!(!horn(
            "SubClassOf(:A DataSomeValuesFrom(:d DataUnionOf(xsd:int xsd:string)))"
        ));
        assert!(!horn(
            "SubClassOf(:A DataSomeValuesFrom(:d DataOneOf(\"1\"^^xsd:integer \"2\"^^xsd:integer)))"
        ));
        assert!(!horn(
            "DataPropertyRange(:d DataUnionOf(xsd:int xsd:string))"
        ));
        assert!(horn("DataPropertyRange(:d DataComplementOf(xsd:int))"));
        assert!(!horn("SubClassOf(:A DataMaxCardinality(2 :d))"));
    }

    #[test]
    fn global_axioms_hold_where_every_name_is_empty() {
        let global = |a: &str| of(a).global;
        assert!(global("SubClassOf(owl:Thing ObjectUnionOf(:A :B))"));
        assert!(global("SubClassOf(ObjectComplementOf(:A) :B)"));
        assert!(global("SubClassOf(ObjectAllValuesFrom(:r :A) :B)"));
        assert!(global("SubClassOf(ObjectMaxCardinality(1 :r :A) :B)"));
        assert!(global("DisjointUnion(owl:Thing :A :B)"));
        assert!(global("ClassAssertion(ObjectUnionOf(:A :B) :a)"));
        assert!(!global("SubClassOf(:A ObjectUnionOf(:B :C))"));
        assert!(!global(
            "SubClassOf(ObjectSomeValuesFrom(:r :A) ObjectUnionOf(:B :C))"
        ));
        assert!(!global("EquivalentClasses(:A ObjectUnionOf(:B :C))"));
        assert!(!global("DisjointUnion(:A :B :C)"));
        // Horn axioms are never reported as global
        assert!(!global("SubClassOf(owl:Thing :A)"));
        // the top properties are not emptied
        assert!(global(
            "ObjectPropertyRange(owl:topObjectProperty ObjectUnionOf(:A :B))"
        ));
        assert!(!global("ObjectPropertyRange(:r ObjectUnionOf(:A :B))"));
        assert!(global(
            "DataPropertyRange(owl:topDataProperty DataUnionOf(xsd:integer xsd:string))"
        ));
        // a restriction is emptied when its filler is
        assert!(!global(
            "SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty owl:Nothing) ObjectUnionOf(:A :B))"
        ));
        assert!(!global(
            "SubClassOf(ObjectMinCardinality(2 owl:topObjectProperty owl:Nothing) ObjectUnionOf(:A :B))"
        ));
        assert!(!global(
            "SubClassOf(owl:Thing ObjectUnionOf(:A ObjectAllValuesFrom(owl:topObjectProperty owl:Thing)))"
        ));
        assert!(!global(
            "SubClassOf(owl:Thing ObjectUnionOf(:A ObjectMinCardinality(0 :r :B)))"
        ));
        // both sides of a disjoint union are everything and its parts but one are emptied
        assert!(!global(
            "DisjointUnion(owl:Thing ObjectComplementOf(:A) ObjectUnionOf(:B :C))"
        ));
    }

    #[test]
    fn minimums_in_a_negative_position_count_as_their_dual_maximum() {
        assert!(!horn(
            "SubClassOf(ObjectMinCardinality(3 :r :B) owl:Nothing)"
        ));
        assert!(!horn(
            "SubClassOf(ObjectComplementOf(ObjectMaxCardinality(2 :r :B)) owl:Nothing)"
        ));
        // ≥2 r.B ⊑ C is ≤1 r.B ⊔ C, an equality and C
        assert!(!horn("SubClassOf(ObjectMinCardinality(2 :r :B) :C)"));
        assert!(horn(
            "SubClassOf(ObjectMinCardinality(2 :r :B) owl:Nothing)"
        ));
        assert!(!horn(
            "SubClassOf(ObjectMinCardinality(2 :r ObjectComplementOf(:B)) owl:Nothing)"
        ));
        assert!(horn(
            "SubClassOf(ObjectMinCardinality(0 :r ObjectComplementOf(:B)) :C)"
        ));
    }

    #[test]
    fn a_key_concludes_an_equality() {
        assert!(horn("HasKey(:A (:r) ())"));
        assert!(!horn("HasKey(ObjectComplementOf(:A) (:r) ())"));
    }

    #[test]
    fn the_tier_is_the_most_that_one_axiom_needs() {
        let mut c = OutsideEl::default();
        assert_eq!(c.tier(), Tier::El);
        c.add(of("SubClassOf(:A ObjectAllValuesFrom(:r :B))"));
        assert_eq!(c.tier(), Tier::Horn);
        c.add(of("SubClassOf(owl:Thing ObjectUnionOf(:A :B))"));
        assert_eq!(c.tier(), Tier::Disjunctive);
        assert_eq!(
            c,
            OutsideEl {
                horn: 1,
                disjunctive: 1,
                global: 1,
                taken: 0
            }
        );
    }

    #[test]
    fn repeated_disjoint_shapes_follow_surviving_members() {
        assert_eq!(
            of("DisjointUnion(:C :A :A)"),
            Shape {
                horn: true,
                global: false
            }
        );
        assert_eq!(
            of("DisjointUnion(:C :A :A :B)"),
            Shape {
                horn: true,
                global: false
            }
        );
        assert_eq!(
            of("DisjointUnion(:C :A :A :B :B)"),
            Shape {
                horn: true,
                global: false
            }
        );
        assert!(!horn("DisjointUnion(:C :A :A :B :D)"));
        assert_eq!(
            of("DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:A))"),
            Shape {
                horn: true,
                global: false
            }
        );
        assert_eq!(
            of(
                "DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:A) ObjectComplementOf(:B))"
            ),
            Shape {
                horn: true,
                global: false
            }
        );
        assert_eq!(
            of(
                "DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:A) ObjectComplementOf(:B) ObjectComplementOf(:C))"
            ),
            Shape {
                horn: false,
                global: true
            }
        );
        assert_eq!(
            of(
                "DisjointClasses(ObjectIntersectionOf(ObjectComplementOf(:A) ObjectComplementOf(:B)) ObjectIntersectionOf(ObjectComplementOf(:A) ObjectComplementOf(:B)))"
            ),
            Shape {
                horn: false,
                global: true
            }
        );
        assert_eq!(
            of(
                "DisjointClasses(:A :A ObjectIntersectionOf(ObjectComplementOf(:B) ObjectComplementOf(:C)))"
            ),
            Shape {
                horn: true,
                global: false
            }
        );
        assert_eq!(
            of(
                "DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:A) ObjectComplementOf(ObjectUnionOf(:B :C)))"
            ),
            Shape {
                horn: true,
                global: false
            }
        );
    }

    #[test]
    fn disjoint_operand_comparison_polls_before_finishing() {
        fn operand(last: &str) -> ClassExpression {
            let individuals = (0..64)
                .map(|i| Individual::named(format!("urn:disjoint:i{i:02}")))
                .chain(std::iter::once(Individual::named(last)))
                .collect();
            ClassExpression::ObjectIntersectionOf(
                [ClassExpression::ObjectOneOf(individuals)].into(),
            )
        }

        for (last, horn) in [("urn:disjoint:z0", true), ("urn:disjoint:z1", false)] {
            let parts = [operand("urn:disjoint:z0"), operand(last)].into();
            let axiom = AxiomKind::DisjointUnion(Class::new("urn:disjoint:Union"), parts);
            assert_eq!(is_horn_polled(&axiom, &mut || Ok::<(), ()>(())), Ok(horn));

            // The polarity count sees only the intersection and enumeration nodes in
            // each operand. Reaching ten polls requires visiting individuals in equality.
            let mut ticks = 0;
            let result = is_horn_polled(&axiom, &mut || {
                ticks += 1;
                if ticks == 10 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err("cancelled"), "{last}");
            assert_eq!(ticks, 10);
        }
    }

    #[test]
    fn streaming_is_horn_polled_matches_shape_and_stops_on_poll_error() {
        let cases = [
            "SubClassOf(:A ObjectUnionOf(:B :C))",
            "SubClassOf(ObjectUnionOf(:B :C) :A)",
            "EquivalentClasses(:A :B)",
            "EquivalentClasses(:A ObjectUnionOf(:B :C))",
            "EquivalentClasses(:A ObjectComplementOf(:B))",
            "EquivalentClasses(:A ObjectAllValuesFrom(:r :B) :C)",
            "DisjointClasses(:A :B :C)",
            "DisjointClasses(ObjectComplementOf(:A) ObjectComplementOf(:B))",
            "DisjointUnion(:A :B :C)",
            "DisjointUnion(:A owl:Nothing :B)",
            "HasKey(:A (:r) ())",
            "HasKey(ObjectComplementOf(:A) (:r) ())",
            "DataPropertyRange(:d DataUnionOf(xsd:int xsd:string))",
            "DataPropertyRange(:d DataIntersectionOf(xsd:int xsd:string))",
        ];
        for src in cases {
            let doc = ofn_read::parse(&format!(
                "Prefix(:=<http://ex.org/>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
                 Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{src}\n)"
            ))
            .unwrap();
            let ax = doc
                .axioms
                .iter()
                .map(|a| &a.kind)
                .find(|k| !matches!(k, AxiomKind::Declaration(_)))
                .unwrap();
            let polled = is_horn_polled(ax, &mut || Ok::<(), ()>(())).unwrap();
            assert_eq!(polled, shape(ax).horn, "{src}");
        }

        // Cooperative poll error halts mid-expression.
        let wide = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("http://ex.org/A")),
            ClassExpression::ObjectUnionOf(
                (0..100usize)
                    .map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/C{i}"))))
                    .collect(),
            ),
        );
        let mut ticks = 0usize;
        let res = is_horn_polled(&wide, &mut || {
            ticks += 1;
            if ticks == 10 { Err(()) } else { Ok(()) }
        });
        assert_eq!(res, Err(()));
        assert_eq!(ticks, 10);
    }

    #[test]
    fn equivalent_classes_named_one_of_is_local_while_top_disjunction_is_global() {
        let eq_c = of("EquivalentClasses(:C ObjectOneOf(:a :b :c))");
        assert!(!eq_c.horn);
        assert!(
            !eq_c.global,
            "C ≡ {{a, b, c}} has ⊥-local disjunctive direction C ⊑ {{a, b, c}}"
        );

        let eq_rev = of("EquivalentClasses(ObjectOneOf(:a :b :c) :C)");
        assert!(!eq_rev.horn);
        assert!(!eq_rev.global);

        let eq_top = of("EquivalentClasses(owl:Thing ObjectOneOf(:a :b))");
        assert!(!eq_top.horn);
        assert!(eq_top.global, "⊤ ⊑ {{a, b}} is global");

        let eq_comp = of("EquivalentClasses(:A ObjectComplementOf(:B))");
        assert!(!eq_comp.horn);
        assert!(eq_comp.global, "¬B ⊑ A is global");

        let pos_ctrl = of("SubClassOf(owl:Thing ObjectUnionOf(:A :B))");
        assert!(!pos_ctrl.horn);
        assert!(pos_ctrl.global, "⊤ ⊑ A ⊔ B remains global");
    }
}
