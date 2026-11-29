//! The normalization of roadmap item 603's Tier D for ALCHI: the axioms outside OWL 2 EL
//! of an ontology that needs case analysis, turned into the DL-clauses of the
//! consequence-based calculus of Bate, Motik, Cuenca Grau, Tena Cucala, Simančík and
//! Horrocks (*Consequence-Based Reasoning for Description Logics with Disjunctions and
//! Number Restrictions*, JAIR 2018, Table 1).
//!
//! A class expression in a positive position becomes an expression `x` with `x ⊑ E`, and one
//! in a negative position an expression `y` with `E ⊑ y`, by the polarity rules of the
//! structural transformation, with fresh classes for what the index cannot read in place.
//! An axiom whose clause has one disjunct at most goes to the EL index as a told subsumer,
//! as the Horn normalization does, and one with two or more goes to Tier D's index of
//! clauses. A union in a positive position, a complement in a negative position and a
//! universal in a negative position are what make clauses, the last two with an empty body,
//! so that they hold in every context.
//!
//! Without number restrictions a minimum in a positive position has the models of the
//! existential restriction, up to the duplication of successors, which keeps the concepts
//! of ALCHI, so the normalization takes it as `∃R.C`, and a maximum in a negative position
//! as its dual. That is sound in every case and complete when the run takes no number
//! restriction, which this phase never does. What needs counting, nominals, data outside
//! OWL 2 EL and the role axioms beyond the hierarchy, inverses, symmetry,
//! transitivity and chains stay left out and reported.
//!
//! The role hierarchy is closed under inverses. A universal restriction on a role that a
//! chain or transitivity reaches, a negative existential restriction over one and a range of
//! one are unfolded by the role's automaton (Horrocks, Kutz and Sattler, *The Even More
//! Irresistible SROIQ*, KR 2006), a fresh class for each state, with the Horn tier's role
//! box. A run whose role inclusions are not regular takes nothing.

use super::horn::RoleBox;
use super::index::{Axioms, BOTTOM, Ex, Halt, Interner, NO_ROLE, Node, Role, RoleName, Scope, TOP};
use crate::model::*;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};

/// Item 728 / item 896 (R4) clause for a cardinality in a negative position:
/// `(guard, n - 1, role, qualifier, head)`.
pub type LazyAx = (Option<Ex>, u32, Role, Ex, Vec<Ex>);

/// What the normalization of a Tier D run adds beside the normalized axioms.
#[derive(Default)]
pub struct DlAx {
    /// the clauses with two or more disjuncts: the body's expressions, which hold of x
    /// together, and the head's, of which one does; an empty body is `owl:Thing`
    pub clauses: Vec<(Vec<Ex>, Vec<Ex>)>,
    /// for each existential restriction, the fresh class whose context is its
    /// hypothetical successor, with the empty core
    pub hyp: FxHashMap<Ex, Ex>,
    /// the at-most restrictions `M ⊑ ≤n S.B`: the holder M, n, S and B, ⊤ when unqualified
    pub atmost: Vec<(Ex, u32, Role, Ex)>,
    /// the pairs of disjoint roles
    pub rdis: Vec<(Role, Role)>,
    /// Simple irreflexive roles whose loops the rooted rules check.
    pub irreflexive: Vec<Role>,
    /// whether the run takes a number restriction, so that successors can be equal
    pub counting: bool,
    /// in a run with individuals, nominals or the universal property, the fresh class
    /// whose context is the root, where the constants' facts meet
    pub root: Option<Ex>,
    /// in a rooted run with counting, the minimum restrictions: a holder M and the
    /// existential restrictions whose successor terms differ, `M(x) → f_i(x) ≉ f_j(x)`
    pub ne: Vec<(Ex, Vec<Ex>)>,
    /// item 728 / item 896 (R4) clauses for an exact or minimum cardinality in a negative
    /// position, `[guard(x) ∧] r_B(x, z_1) ∧ … ∧ r_B(x, z_n) → head ⊔ ⋁ z_i ≈ z_j`: the
    /// optional guard expression over x, the bound `n - 1` that the at-most rule counts
    /// to, the role, the filler's negative form B (⊤ when unqualified), and the head's
    /// atoms over x
    pub lazy: Vec<LazyAx>,
    /// the at-least conjunctions `H` that a cardinality in a negative position makes,
    /// which the order of a run without the root ranks below every class
    pub low: Vec<Ex>,
    /// whether the run orders its number restrictions by entailment, which
    /// [`Limits::number_order`](super::Limits::number_order) asks of a run that counts
    /// without the root (F24, "The order between number restrictions")
    pub order: bool,
    /// with the order, the name of each minimum, a fresh class, with the conjunction of
    /// its witnesses, its told subsumer. A name that is told below an equivalent minimum's
    /// name has none, since that minimum's witnesses are its own.
    pub least: Vec<(Ex, Option<Ex>)>,
    /// with the order, for a minimum's name, the names of the minimums that entail it, a
    /// minimum at least as large over a role below its role and a filler below its
    /// filler: a context that holds one of them as a unit does not make the witnesses of
    /// this one. The relation has no cycle, since it lies within a strict order, two
    /// minimums that entail each other being ordered by their names. It need not hold
    /// every pair of that order.
    pub blockers: FxHashMap<Ex, Vec<Ex>>,
    /// with the order, when [`number_order`] completed without truncating any eligible
    /// bundle, the optional generated weakening pairs `G₁ → G₂` that non-unit clause
    /// processing may skip while unit processing still fires every pair in `ax.subs`
    /// (item 896, R1b).
    pub skip_weaken: FxHashMap<Ex, Vec<Ex>>,
    /// item 1450: for each counted role S and filler B (⊤ when unqualified) of an at-most
    /// or lazy clause that a diagonal can reach, the unary atom of the current element as
    /// its own `S_B`-neighbour, `S(x, x) ∧ B(x)`: the diagonal of S, or its conjunction
    /// with B
    pub self_counts: Vec<(Role, Ex, Ex)>,
}

impl DlAx {
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        // every slot of a table is counted once at its capacity, and each slot's own
        // buffers in the walk, so that spare slots count as the allocation holds them
        let mut total = super::saturate::table_bytes(self.hyp.capacity(), 8)
            + self.clauses.capacity() * std::mem::size_of::<(Vec<Ex>, Vec<Ex>)>()
            + self.atmost.capacity() * 16
            + self.rdis.capacity() * 8
            + self.irreflexive.capacity() * size_of::<Role>()
            + self.ne.capacity() * std::mem::size_of::<(Ex, Vec<Ex>)>()
            + self.lazy.capacity() * std::mem::size_of::<LazyAx>()
            + self.low.capacity() * 4
            + self.least.capacity() * std::mem::size_of::<(Ex, Option<Ex>)>()
            + self.self_counts.capacity() * 12
            + super::saturate::table_bytes(
                self.blockers.capacity(),
                std::mem::size_of::<(Ex, Vec<Ex>)>(),
            )
            + super::saturate::table_bytes(
                self.skip_weaken.capacity(),
                std::mem::size_of::<(Ex, Vec<Ex>)>(),
            );
        for (b, h) in &self.clauses {
            tick(1)?;
            total += (b.capacity() + h.capacity()) * 4;
        }
        for (_, es) in &self.ne {
            tick(1)?;
            total += es.capacity() * 4;
        }
        for (_, _, _, _, h) in &self.lazy {
            tick(1)?;
            total += h.capacity() * 4;
        }
        for v in self.blockers.values() {
            tick(1)?;
            total += v.capacity() * 4;
        }
        for v in self.skip_weaken.values() {
            tick(1)?;
            total += v.capacity() * 4;
        }
        Ok(total)
    }

    pub fn logical_bytes(&self) -> usize {
        self.clauses
            .iter()
            .map(|(b, h)| 48 + (b.len() + h.len()) * 4)
            .sum::<usize>()
            + super::saturate::table_bytes(self.hyp.len(), 8)
            + self.atmost.len() * 16
            + self.rdis.len() * 8
            + self.irreflexive.len() * size_of::<Role>()
            + self.ne.len() * std::mem::size_of::<(Ex, Vec<Ex>)>()
            + self.ne.iter().map(|(_, es)| es.len() * 4).sum::<usize>()
            + self.lazy.len() * std::mem::size_of::<LazyAx>()
            + self
                .lazy
                .iter()
                .map(|(_, _, _, _, h)| h.len() * 4)
                .sum::<usize>()
            + self.low.len() * 4
            + self.least.len() * std::mem::size_of::<(Ex, Option<Ex>)>()
            + self.self_counts.len() * 12
            + super::saturate::table_bytes(
                self.blockers.len(),
                std::mem::size_of::<(Ex, Vec<Ex>)>(),
            )
            + self.blockers.values().map(|v| v.len() * 4).sum::<usize>()
            + super::saturate::table_bytes(
                self.skip_weaken.len(),
                std::mem::size_of::<(Ex, Vec<Ex>)>(),
            )
            + self
                .skip_weaken
                .values()
                .map(|v| v.len() * 4)
                .sum::<usize>()
    }
}

/// Why an axiom stays left out.
type Why = &'static str;

/// Whether `dl_norm::normalize` can accept `ax` (ignoring counting/rooted flags, nesting
/// depth, and role regularity): `ax` is an axiom kind Tier D handles and every
/// subexpression that [`Norm::pos`] and [`Norm::neg`] visit avoids `Data*` restrictions.
///
/// In particular, `ObjectMinCardinality(0, ..)` short-circuits to `TOP` in both positive
/// and negative positions without inspecting its filler, and `DisjointClasses` with fewer
/// than two unique operands skips those unique operands while forcing each repeated
/// operand empty, so data restrictions in those unvisited positions do not prevent Tier D
/// from taking the axiom.
pub fn may_accept(ax: &AxiomKind) -> bool {
    use AxiomKind as K;
    use ClassExpression as C;
    fn expr_ok(c: &C) -> bool {
        match c {
            C::Class(_) | C::ObjectMinCardinality(0, ..) => true,
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().all(expr_ok),
            C::ObjectComplementOf(f)
            | C::ObjectSomeValuesFrom(_, f)
            | C::ObjectAllValuesFrom(_, f) => expr_ok(f),
            C::ObjectMinCardinality(_, _, f)
            | C::ObjectMaxCardinality(_, _, f)
            | C::ObjectExactCardinality(_, _, f) => f.as_deref().is_none_or(expr_ok),
            C::ObjectOneOf(_) | C::ObjectHasValue(..) | C::ObjectHasSelf(_) => true,
            C::DataSomeValuesFrom(..)
            | C::DataAllValuesFrom(..)
            | C::DataHasValue(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..) => false,
        }
    }
    match ax {
        K::SubClassOf(a, b) => expr_ok(a) && expr_ok(b),
        K::EquivalentClasses(cs) => cs.len() <= 1 || cs.iter().all(expr_ok),
        K::DisjointClasses(cs) => {
            let (unique, repeated) = super::dl::split_multiset(cs);
            repeated.iter().all(|c| expr_ok(c))
                && (unique.len() < 2 || unique.iter().all(|c| expr_ok(c)))
        }
        K::DisjointUnion(_, cs) => cs.iter().all(expr_ok),
        K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) | K::ClassAssertion(c, _) => {
            expr_ok(c)
        }
        K::ObjectPropertyAssertion(..) | K::NegativeObjectPropertyAssertion(..) => true,
        _ => false,
    }
}

/// [`may_accept`] for a run whose data properties are all the datatype checker's (roadmap
/// item 768): data restrictions over one property are atoms too, and so are the domains,
/// ranges and functionality of data properties. A universal, maximum or exact data
/// restriction in a negative position is accepted too, since [`Norm::neg`] takes it
/// through its dual in an unrooted run, and so are a disjointness of data properties and
/// a datatype definition, which an unrooted attempt takes as the Horn rules do when its
/// components hold them (roadmap item 1388). The answer only selects the axioms whose
/// tier the run reports.
pub fn may_accept_data(ax: &AxiomKind, rooted: bool) -> bool {
    use AxiomKind as K;
    use ClassExpression as C;
    fn expr_ok(c: &C, rooted: bool) -> bool {
        match c {
            C::Class(_) | C::ObjectMinCardinality(0, ..) => true,
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                cs.iter().all(|c| expr_ok(c, rooted))
            }
            C::ObjectComplementOf(f)
            | C::ObjectSomeValuesFrom(_, f)
            | C::ObjectAllValuesFrom(_, f) => expr_ok(f, rooted),
            C::ObjectMinCardinality(_, _, f)
            | C::ObjectMaxCardinality(_, _, f)
            | C::ObjectExactCardinality(_, _, f) => f.as_deref().is_none_or(|f| expr_ok(f, rooted)),
            C::ObjectOneOf(_) | C::ObjectHasValue(..) => true,
            C::ObjectHasSelf(_) => rooted,
            C::DataSomeValuesFrom(ps, _) | C::DataAllValuesFrom(ps, _) => ps.len() == 1,
            C::DataHasValue(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..) => true,
        }
    }
    let expr_ok = |c| expr_ok(c, rooted);
    match ax {
        K::SubClassOf(a, b) => expr_ok(a) && expr_ok(b),
        K::EquivalentClasses(cs) => cs.len() <= 1 || cs.iter().all(expr_ok),
        K::DisjointClasses(cs) => {
            let (unique, repeated) = super::dl::split_multiset(cs);
            repeated.iter().all(|c| expr_ok(c))
                && (unique.len() < 2 || unique.iter().all(|c| expr_ok(c)))
        }
        K::DisjointUnion(_, cs) => cs.iter().all(expr_ok),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::ClassAssertion(c, _)
        | K::DataPropertyDomain(_, c) => expr_ok(c),
        K::ObjectPropertyAssertion(..)
        | K::NegativeObjectPropertyAssertion(..)
        | K::DataPropertyRange(..)
        | K::FunctionalDataProperty(..)
        | K::DisjointDataProperties(..)
        | K::DatatypeDefinition(..) => true,
        K::DataPropertyAssertion(..) | K::NegativeDataPropertyAssertion(..) => rooted,
        _ => false,
    }
}

/// [`eligible`] for a run, rooted or not and with counting or without it, whose data
/// properties are all the datatype checker's (roadmap items 768, 1385 and 1386). The data
/// properties, their functionality and the checker atoms are allowed, and the top and
/// bottom data properties are not. With `probe`, the run's data properties may still be
/// the EL lattice's, as in the run that asks whether to start again with every component
/// on the checker, so the lattice's data restrictions, ranges and values are allowed too.
pub fn eligible_data(it: &Interner, ax: &Axioms, rooted: bool, probe: bool) -> bool {
    let checker = |d: &DataProperty| probe || it.dt_checker(d);
    (rooted || it.individuals.is_empty())
        && (!rooted || ax.keys.is_empty())
        && ax
            .functional
            .iter()
            .all(|&r| matches!(&it.roles[r as usize], RoleName::Data(d) if checker(d)))
        && (rooted || ax.reflexive.is_empty())
        && (probe || (ax.data_ranges.is_empty() && it.vals.is_empty()))
        && !it.roles.iter().any(|r| match r {
            RoleName::Data(d) => {
                matches!(
                    d.as_str(),
                    vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
                ) || !checker(d)
            }
            RoleName::Object(p) => matches!(
                p.as_str(),
                vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
            ),
            _ => false,
        })
        && !it.nodes.iter().any(|n| match n {
            Node::Nominal(_) | Node::SelfLoop(_) => !rooted,
            Node::DtFire(_) | Node::AtMost1(..) => true,
            Node::DataSome(..) => !probe,
            _ => false,
        })
}

/// Whether the EL part of a run lets Tier D take the axioms outside OWL 2 EL: no top or
/// bottom properties or data properties, whose rules
/// this phase does not have, and no individuals or nominals unless `rooted` lets the run
/// take them through its root.
pub fn eligible(it: &Interner, ax: &Axioms, rooted: bool) -> bool {
    (rooted || it.individuals.is_empty())
        && ax.functional.is_empty()
        && ax.data_ranges.is_empty()
        && it.vals.is_empty()
        && !it.roles.iter().any(|r| match r {
            RoleName::Data(_) => true,
            RoleName::Object(p) => matches!(
                p.as_str(),
                vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
            ),
            _ => false,
        })
        && !it.nodes.iter().any(|n| match n {
            Node::Nominal(_) => !rooted,
            Node::DataSome(..) | Node::DtAtom(_) | Node::DtFire(_) | Node::AtMost1(..) => true,
            _ => false,
        })
}

/// What one axiom adds, kept apart until the whole axiom is normalized.
#[derive(Default)]
struct Out {
    subs: Vec<(Ex, Ex)>,
    disjoint: Vec<Vec<Ex>>,
    ranges: Vec<(Role, Ex)>,
    role_subs: Vec<(Role, Role)>,
    chains: Vec<(Vec<Role>, Role)>,
    clauses: Vec<(Vec<Ex>, Vec<Ex>)>,
    atmost: Vec<(Ex, u32, Role, Ex)>,
    rdis: Vec<(Role, Role)>,
    /// the irreflexive roles, which must be simple
    irreflexive: Vec<Role>,
    reflexive: Vec<Role>,
    /// the minimum restrictions of a rooted run with counting, as [`DlAx::ne`]
    ne: Vec<(Ex, Vec<Ex>)>,
    /// item 728 / item 896 (R4) clauses of a cardinality in a negative position, as [`DlAx::lazy`]
    lazy: Vec<LazyAx>,
    /// the at-least conjunctions ranked lowest, as [`DlAx::low`]
    low: Vec<Ex>,
    /// the minimums of a run that orders its number restrictions: the name, the
    /// conjunction of the witnesses, the minimum, the role and the filler
    least: Vec<(Ex, Ex, u32, Role, Ex)>,
    /// whether an inverse property occurs, which a symmetric or inverse functional
    /// property also makes
    inverse: bool,
    /// whether a run without the root gave a minimum of two or more its globally disjoint
    /// witness classes, which a counted loop can make unsound (item 1450)
    witnesses: bool,
    /// the checker ranges and functional data properties of a run that takes its data
    /// restrictions as checker atoms (roadmap item 768)
    dt_ranges: Vec<(Role, super::dtcheck::range::Rid)>,
    functional: Vec<Role>,
    /// the disjoint pairs of checker properties of such a run (roadmap item 1388)
    dt_disjoint: Vec<(Role, Role)>,
}

#[derive(Clone, Copy)]
struct OutMark {
    subs: usize,
    disjoint: usize,
    ranges: usize,
    role_subs: usize,
    chains: usize,
    clauses: usize,
    atmost: usize,
    rdis: usize,
    irreflexive: usize,
    reflexive: usize,
    ne: usize,
    lazy: usize,
    low: usize,
    least: usize,
    inverse: bool,
    witnesses: bool,
    dt_ranges: usize,
    functional: usize,
    dt_disjoint: usize,
}

impl Out {
    fn mark(&self) -> OutMark {
        OutMark {
            subs: self.subs.len(),
            disjoint: self.disjoint.len(),
            ranges: self.ranges.len(),
            role_subs: self.role_subs.len(),
            chains: self.chains.len(),
            clauses: self.clauses.len(),
            atmost: self.atmost.len(),
            rdis: self.rdis.len(),
            irreflexive: self.irreflexive.len(),
            reflexive: self.reflexive.len(),
            ne: self.ne.len(),
            lazy: self.lazy.len(),
            low: self.low.len(),
            least: self.least.len(),
            inverse: self.inverse,
            witnesses: self.witnesses,
            dt_ranges: self.dt_ranges.len(),
            functional: self.functional.len(),
            dt_disjoint: self.dt_disjoint.len(),
        }
    }

    fn truncate(&mut self, m: OutMark) {
        self.subs.truncate(m.subs);
        self.disjoint.truncate(m.disjoint);
        self.ranges.truncate(m.ranges);
        self.role_subs.truncate(m.role_subs);
        self.chains.truncate(m.chains);
        self.clauses.truncate(m.clauses);
        self.atmost.truncate(m.atmost);
        self.rdis.truncate(m.rdis);
        self.irreflexive.truncate(m.irreflexive);
        self.reflexive.truncate(m.reflexive);
        self.ne.truncate(m.ne);
        self.lazy.truncate(m.lazy);
        self.low.truncate(m.low);
        self.least.truncate(m.least);
        self.inverse = m.inverse;
        self.witnesses = m.witnesses;
        self.dt_ranges.truncate(m.dt_ranges);
        self.functional.truncate(m.functional);
        self.dt_disjoint.truncate(m.dt_disjoint);
    }

    fn bytes(&self) -> usize {
        self.bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// The bytes of the lists themselves, without the lists their entries hold.
    fn shallow(&self) -> usize {
        self.subs.capacity() * 8
            + self.disjoint.capacity() * 24
            + self.ranges.capacity() * 8
            + self.role_subs.capacity() * 8
            + self.chains.capacity() * 32
            + self.clauses.capacity() * 48
            + self.atmost.capacity() * 16
            + self.rdis.capacity() * 8
            + self.irreflexive.capacity() * 4
            + self.reflexive.capacity() * 4
            + self.ne.capacity() * 32
            + self.lazy.capacity() * std::mem::size_of::<LazyAx>()
            + self.low.capacity() * 4
            + self.least.capacity() * 20
            + self.dt_ranges.capacity() * 8
            + self.functional.capacity() * 4
            + self.dt_disjoint.capacity() * 8
    }

    fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = self.shallow();
        for es in &self.disjoint {
            tick(1)?;
            total += 24 + es.capacity() * 4;
        }
        for (rs, _) in &self.chains {
            tick(1)?;
            total += 32 + rs.capacity() * 4;
        }
        for (body, head) in &self.clauses {
            tick(1)?;
            total += 48 + (body.capacity() + head.capacity()) * 4;
        }
        for (_, es) in &self.ne {
            tick(1)?;
            total += 32 + es.capacity() * 4;
        }
        for (_, _, _, _, head) in &self.lazy {
            tick(1)?;
            total += head.capacity() * 4;
        }
        Ok(total)
    }

    fn extend(&mut self, o: Out) {
        self.subs.extend(o.subs);
        self.disjoint.extend(o.disjoint);
        self.ranges.extend(o.ranges);
        self.role_subs.extend(o.role_subs);
        self.chains.extend(o.chains);
        self.clauses.extend(o.clauses);
        self.atmost.extend(o.atmost);
        if self.rdis.is_empty() && self.rdis.capacity() == 0 {
            self.rdis = o.rdis;
        } else {
            self.rdis.extend(o.rdis);
        }
        self.irreflexive.extend(o.irreflexive);
        self.reflexive.extend(o.reflexive);
        self.ne.extend(o.ne);
        self.lazy.extend(o.lazy);
        self.low.extend(o.low);
        self.least.extend(o.least);
        self.inverse |= o.inverse;
        self.witnesses |= o.witnesses;
        self.dt_ranges.extend(o.dt_ranges);
        self.functional.extend(o.functional);
        if self.dt_disjoint.is_empty() && self.dt_disjoint.capacity() == 0 {
            self.dt_disjoint = o.dt_disjoint;
        } else {
            self.dt_disjoint.extend(o.dt_disjoint);
        }
    }
}

struct Norm<'a, 'b> {
    it: &'a mut Interner,
    out: Out,
    /// whether the run takes number restrictions; without them a minimum is read as the
    /// existential restriction, which keeps the models of ALCHI
    counting: bool,
    /// whether the run has individuals, so that it is rooted: nominals become the
    /// singleton classes `N_u`, and what their rules leave out is refused
    rooted: bool,
    diagonals_allowed: bool,
    /// whether a minimum gets a name of its own, for [`number_order`]: a run that counts
    /// without the root and was asked for the order
    order: bool,
    /// whether the run's data properties are all the checker's, whose restrictions are
    /// atoms of the clauses (roadmap item 768)
    data: bool,
    budget: Option<&'a mut super::horn::PairBudget<'b>>,
    stop: &'a dyn Fn() -> bool,
    halt: Option<Halt>,
}

/// The largest minimum that becomes that many existential restrictions.
pub(super) const MAX_MIN: u32 = 64;

/// A clause head of two disjuncts, sorted and without a repeat.
fn sorted2(a: Ex, b: Ex) -> Vec<Ex> {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => vec![a, b],
        std::cmp::Ordering::Equal => vec![a],
        std::cmp::Ordering::Greater => vec![b, a],
    }
}

/// The nodes that [`axiom_counts`] visits between two calls of its stop check.
const COUNTING_POLL_STEP: usize = 1024;

/// The stop check of [`axiom_counts`], called every [`COUNTING_POLL_STEP`] visited nodes,
/// so a wide axiom or a long comparison of two operands answers a stop within a bounded
/// number of nodes.
struct Ticks<'a> {
    visited: usize,
    stop: &'a dyn Fn() -> bool,
}

impl Ticks<'_> {
    #[inline]
    fn tick(&mut self) -> Result<(), Halt> {
        self.visited += 1;
        if self.visited.is_multiple_of(COUNTING_POLL_STEP) && (self.stop)() {
            return Err(Halt::Stopped);
        }
        Ok(())
    }
}

/// Whether a class expression in a positive (`pos`) or negative position needs counting: a
/// maximum above zero in a positive position or a minimum above one in a negative one, and
/// in a `rooted` run also a minimum above one in a positive position and a maximum above
/// zero in a negative one, whose dual is such a minimum, since a nominal can make the
/// successors meet and the existential restriction would lose that. It reads the fillers
/// that the normalization reads, at their positions. A minimum of zero is `⊤` and its
/// filler is never read, and a cardinality of zero reads its filler at the opposite
/// position, as the universal restriction `∀r.¬F` or the existential restriction `∃r.F`.
fn needs_counting(
    c: &ClassExpression,
    pos: bool,
    rooted: bool,
    t: &mut Ticks<'_>,
) -> Result<bool, Halt> {
    use ClassExpression as C;
    t.tick()?;
    let sub = |f: &Option<Box<ClassExpression>>, p: bool, t: &mut Ticks<'_>| match f {
        Some(f) => needs_counting(f, p, rooted, t),
        None => Ok(false),
    };
    Ok(match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                if needs_counting(c, pos, rooted, t)? {
                    return Ok(true);
                }
            }
            false
        }
        C::ObjectComplementOf(f) => needs_counting(f, !pos, rooted, t)?,
        C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
            needs_counting(f, pos, rooted, t)?
        }
        C::ObjectMinCardinality(0, ..) => false,
        C::ObjectMinCardinality(n, _, f) => ((!pos || rooted) && *n >= 2) || sub(f, pos, t)?,
        C::ObjectMaxCardinality(n, _, f) => ((pos || rooted) && *n >= 1) || sub(f, !pos, t)?,
        C::ObjectExactCardinality(0, _, f) => sub(f, !pos, t)?,
        C::ObjectExactCardinality(n, _, f) => *n >= 1 || sub(f, pos, t)? || sub(f, !pos, t)?,
        _ => false,
    })
}

/// Whether a class needs counting in either position.
fn either(c: &ClassExpression, rooted: bool, t: &mut Ticks<'_>) -> Result<bool, Halt> {
    Ok(needs_counting(c, false, rooted, t)? || needs_counting(c, true, rooted, t)?)
}

/// Whether the operands of a disjointness, or of a disjoint union when `union` holds, need
/// counting as the normalization reads them. The multiset is sorted, so the occurrences of
/// one class are adjacent, and the groups are read in one pass with the polled structural
/// equality and no scratch. A repeated class is read as `C ⊑ ⊥`, in a negative position. A
/// class that occurs once is read in both positions in a disjoint union, and in a negative
/// position in a disjointness once a second such class shows that the pairwise
/// disjointness is read, so the first one's answer waits for the second.
fn disjoint_operands_count(
    cs: &Multiset<ClassExpression>,
    union: bool,
    rooted: bool,
    t: &mut Ticks<'_>,
) -> Result<bool, Halt> {
    let mut parts = cs.iter().peekable();
    let mut singles = 0usize;
    let mut first = false;
    while let Some(part) = parts.next() {
        let mut repeated = false;
        while let Some(&other) = parts.peek() {
            if !super::dl_reduce::class_eq_polled(part, other, &mut || t.tick())? {
                break;
            }
            parts.next();
            repeated = true;
        }
        if repeated {
            if needs_counting(part, false, rooted, t)? {
                return Ok(true);
            }
        } else if union {
            if either(part, rooted, t)? {
                return Ok(true);
            }
        } else {
            let counts = needs_counting(part, false, rooted, t)?;
            singles += 1;
            if singles == 1 {
                first = counts;
            } else if first || counts {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether an axiom needs counting, in a `rooted` or `data` run or not. It reads the operands that
/// the normalization reads, at their positions. An equivalence of one class reads nothing.
/// A class that occurs more than once in a disjointness is read as `C ⊑ ⊥`, in a
/// negative position, and the classes that occur once are read in negative positions only
/// when at least two of them remain. A disjoint union reads its repeated classes as `C ⊑ ⊥`
/// and the others in both positions. It allocates nothing and calls `stop` every
/// [`COUNTING_POLL_STEP`] visited nodes, giving [`Halt::Stopped`] when `stop` holds.
pub(super) fn axiom_counts(
    ax: &AxiomKind,
    rooted: bool,
    data: bool,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    axiom_counts_in(ax, rooted, data, &mut Ticks { visited: 0, stop })
}

fn axiom_counts_in(
    ax: &AxiomKind,
    rooted: bool,
    data: bool,
    t: &mut Ticks<'_>,
) -> Result<bool, Halt> {
    use AxiomKind as K;
    t.tick()?;
    Ok(match ax {
        K::SubClassOf(c, d) => {
            needs_counting(c, false, rooted, t)? || needs_counting(d, true, rooted, t)?
        }
        K::EquivalentClasses(cs) if cs.len() >= 2 => {
            for c in cs {
                if either(c, rooted, t)? {
                    return Ok(true);
                }
            }
            false
        }
        K::EquivalentClasses(_) => false,
        K::DisjointUnion(_, cs) => disjoint_operands_count(cs, true, rooted, t)?,
        K::DisjointClasses(cs) => disjoint_operands_count(cs, false, rooted, t)?,
        K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => {
            needs_counting(c, true, rooted, t)?
        }
        K::DataPropertyDomain(_, c) => data && needs_counting(c, true, rooted, t)?,
        K::ClassAssertion(c, _) => rooted && needs_counting(c, true, rooted, t)?,
        // disjoint and asymmetric roles read the role literals of successor terms (DL9)
        K::FunctionalObjectProperty(_)
        | K::InverseFunctionalObjectProperty(_)
        | K::DisjointObjectProperties(_)
        | K::AsymmetricObjectProperty(_) => true,
        _ => false,
    })
}

/// Whether any of `axioms` needs counting, by [`axiom_counts`], with one count of visited
/// nodes across the axioms, so `stop` is called every [`COUNTING_POLL_STEP`] nodes and
/// axioms.
pub(super) fn any_counts<'a>(
    axioms: impl IntoIterator<Item = &'a AxiomKind>,
    rooted: bool,
    data: bool,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    let mut t = Ticks { visited: 0, stop };
    for k in axioms {
        if axiom_counts_in(k, rooted, data, &mut t)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn role_in(
    it: &mut Interner,
    inverse: &mut bool,
    p: &ObjectPropertyExpression,
) -> Result<Role, Why> {
    let named = p.named();
    if matches!(
        named.as_str(),
        vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
    ) {
        return Err("the top and bottom object properties");
    }
    let r = it.role(RoleName::Object(named.clone()));
    let i = it.role(RoleName::Inverse(named.clone()));
    Ok(match p {
        ObjectPropertyExpression::Property(_) => r,
        ObjectPropertyExpression::InverseOf(_) => {
            *inverse = true;
            i
        }
    })
}

impl Norm<'_, '_> {
    /// The role of an object property expression, with its inverse interned beside it.
    fn role(&mut self, p: &ObjectPropertyExpression) -> Result<Role, Why> {
        role_in(self.it, &mut self.out.inverse, p)
    }

    fn self_loop(&mut self, p: &ObjectPropertyExpression) -> Result<Ex, Why> {
        // A role and its inverse have the same diagonal. This use of an inverse
        // cannot introduce the nominal/counting interaction guarded by `out.inverse`.
        role_in(self.it, &mut false, p)?;
        let r = self.it.object_role(p.named());
        Ok(self.it.node(Node::SelfLoop(r)))
    }

    fn conj(&mut self, mut es: Vec<Ex>) -> Ex {
        es.sort_unstable();
        es.dedup();
        es.retain(|&e| e != TOP);
        if es.contains(&BOTTOM) {
            return BOTTOM;
        }
        match es.len() {
            0 => TOP,
            1 => es[0],
            _ => {
                let mut acc = es[0];
                for &e in &es[1..] {
                    acc = self.it.conj(acc, e);
                }
                acc
            }
        }
    }

    /// The qualifier of a maximum or of item 728's clauses, ⊤ when unqualified: an atom
    /// `y` with `f ⊑ y`, which a neighbour derives when it is in `f` and which the
    /// at-most rule then counts. The negative form of an intersection or of an existential
    /// restriction is an expression that the rules build only where the left side of an
    /// inclusion or the body of a clause names it. A qualifier is neither, so a compound
    /// one gets a name of its own, with the inclusions that derive the name (roadmap
    /// item 897). Without the name no neighbour derived such a qualifier unless another
    /// axiom named the same expression, the maximum counted no neighbour, and the run
    /// reported an answer that missed the maximum's consequences as complete.
    fn qualifier(&mut self, f: Option<&ClassExpression>, d: usize) -> Result<Ex, Why> {
        let Some(f) = f else {
            return Ok(TOP);
        };
        let b = self.neg(f, d)?;
        if self.order {
            // Committed R2 shadow canonicalization replaces negative existentials and
            // bridges compound conjunction qualifiers in one pass after all axioms
            // commit, avoiding any tentative-Out rollback cache hazard.
            return Ok(b);
        }
        Ok(match self.it.nodes[b as usize] {
            Node::Conj(..) => {
                let e = self.named(b);
                let n = self.it.fresh_class();
                self.out.subs.push((e, n));
                n
            }
            Node::Exist(..) => self.named(b),
            _ => b,
        })
    }

    /// The negative form `e` of a qualifier with a name in place of each existential
    /// restriction: `N` with `F ⊑ ∀r⁻.N` for `∃r.F`, which is `∃r.F ⊑ N` as the calculus's
    /// normal form writes an existential restriction in a negative position. The
    /// expression `∃r.F` itself is also the positive restriction, whose successor term a
    /// context makes wherever it derives the expression, so a neighbour that derived it
    /// from a neighbour of its own would make a copy of that neighbour, which the at-most
    /// rule would count. A rooted run has no rule for a universal restriction over an
    /// inverse role beside a nominal and a maximum, so there the name is told above the
    /// expression, `∃r.F ⊑ N`, as an axiom of the ontology would state it.
    fn named(&mut self, e: Ex) -> Ex {
        match self.it.nodes[e as usize] {
            Node::Conj(..) => {
                let mut parts = Vec::new();
                let mut todo = vec![e];
                while let Some(x) = todo.pop() {
                    match self.it.nodes[x as usize] {
                        Node::Conj(a, b) => todo.extend([a, b]),
                        _ => parts.push(x),
                    }
                }
                let parts = parts.into_iter().map(|x| self.named(x)).collect();
                self.conj(parts)
            }
            Node::Exist(r, f) => {
                let g = self.named(f);
                let n = self.it.fresh_class();
                let inverse = match self.it.roles[r as usize].clone() {
                    RoleName::Object(p) if !self.rooted => Some(self.it.role(RoleName::Inverse(p))),
                    RoleName::Inverse(p) if !self.rooted => Some(self.it.role(RoleName::Object(p))),
                    _ => None,
                };
                match inverse {
                    Some(i) => {
                        let all = self.it.node(Node::Forall(i, n));
                        self.out.subs.push((g, all));
                    }
                    None => {
                        let some = self.it.node(Node::Exist(r, g));
                        self.out.subs.push((some, n));
                    }
                }
                n
            }
            _ => e,
        }
    }

    /// `x` with `x ⊑ c`.
    fn pos(&mut self, c: &ClassExpression, depth: usize) -> Result<Ex, Why> {
        use ClassExpression as C;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        let d = depth + 1;
        Ok(match c {
            C::Class(c) => self.it.class(c),
            C::ObjectIntersectionOf(cs) => {
                let es = cs
                    .iter()
                    .map(|c| self.pos(c, d))
                    .collect::<Result<_, _>>()?;
                self.conj(es)
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = cs
                    .iter()
                    .map(|c| self.pos(c, d))
                    .collect::<Result<_, _>>()?;
                if es.contains(&TOP) {
                    return Ok(TOP);
                }
                es.retain(|&e| e != BOTTOM);
                es.sort_unstable();
                es.dedup();
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => {
                        let x = self.it.fresh_class();
                        self.out.clauses.push((vec![x], es));
                        x
                    }
                }
            }
            C::ObjectComplementOf(f) => self.not(f, d)?,
            C::ObjectSomeValuesFrom(p, f) => self.some(p, f, d)?,
            C::ObjectAllValuesFrom(p, f) => {
                let r = self.role(p)?;
                let f = self.pos(f, d)?;
                if f == TOP {
                    TOP
                } else {
                    self.it.node(Node::Forall(r, f))
                }
            }
            C::ObjectMinCardinality(0, ..) => TOP,
            C::ObjectMinCardinality(n, p, f) if self.counting && *n >= 2 => {
                self.at_least(*n, p, f.as_deref(), d)?
            }
            // `A ⊑ ≥2 r.{o}` makes A empty, which the existential restriction would lose
            C::ObjectMinCardinality(n, ..) if self.rooted && *n >= 2 => {
                return Err("a minimum cardinality above one with individuals and no counting");
            }
            C::ObjectMinCardinality(_, p, f) => match f {
                Some(f) => self.some(p, f, d)?,
                None => self.some(p, &C::Class(Class::thing()), d)?,
            },
            C::ObjectMaxCardinality(0, p, f) | C::ObjectExactCardinality(0, p, f) => {
                // ≤0 r.F is ∀r.¬F
                let r = self.role(p)?;
                let nf = match f {
                    Some(f) => self.not(f, d)?,
                    None => BOTTOM,
                };
                if nf == TOP {
                    TOP
                } else {
                    self.it.node(Node::Forall(r, nf))
                }
            }
            C::ObjectMaxCardinality(n, p, f) if self.counting => {
                // M ⊑ ≤n r.B with F ⊑ B, B the negative form of F or its name
                let r = self.role(p)?;
                let b = self.qualifier(f.as_deref(), d)?;
                if b == BOTTOM {
                    TOP
                } else {
                    let m = self.it.fresh_class();
                    self.out.atmost.push((m, *n, r, b));
                    m
                }
            }
            C::ObjectExactCardinality(n, p, f) if self.counting => {
                let lo = self.pos(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), d)?;
                let hi = self.pos(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), d)?;
                self.conj(vec![lo, hi])
            }
            C::ObjectMaxCardinality(..) | C::ObjectExactCardinality(..) => {
                return Err("a maximum cardinality above zero in a positive position");
            }
            C::ObjectOneOf(is) if self.rooted => {
                let mut es = self.singletons(is)?;
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => {
                        let x = self.it.fresh_class();
                        es.sort_unstable();
                        self.out.clauses.push((vec![x], es));
                        x
                    }
                }
            }
            C::ObjectHasValue(p, i) if self.rooted => {
                let r = self.role(p)?;
                let n = self.singletons(&std::iter::once(i.clone()).collect())?[0];
                self.it.node(Node::Exist(r, n))
            }
            C::ObjectOneOf(_) | C::ObjectHasValue(..) => return Err("individuals"),
            C::ObjectHasSelf(p) if self.diagonals_allowed => self.self_loop(p)?,
            C::ObjectHasSelf(_) => return Err("self restrictions"),
            C::DataSomeValuesFrom(..) | C::DataHasValue(..) if self.data => self.el(c)?,
            C::DataAllValuesFrom(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..)
                if self.data =>
            {
                self.dt(c, true)?
            }
            _ => return Err("data restrictions"),
        })
    }

    /// The checker atom of a data existential or value restriction, as the EL
    /// normalization makes it (roadmap item 768).
    fn el(&mut self, c: &ClassExpression) -> Result<Ex, Why> {
        match super::index::class_expression(c, self.it, 0)? {
            (e, None) => Ok(e),
            (_, Some(why)) => Err(why),
        }
    }

    /// The checker atom of a universal or cardinality data restriction over one property,
    /// in a positive position or, for a minimum, in a negative one, as the Horn
    /// normalization makes it. A universal, a maximum or an exact cardinality in a
    /// negative position is left out with its axiom.
    fn dt(&mut self, c: &ClassExpression, positive: bool) -> Result<Ex, Why> {
        use super::dtcheck::range::Ranges;
        use ClassExpression as C;
        let checker = match c {
            C::DataAllValuesFrom(ps, _) => ps.len() == 1 && self.it.dt_checker(&ps[0]),
            C::DataMinCardinality(_, d, _)
            | C::DataMaxCardinality(_, d, _)
            | C::DataExactCardinality(_, d, _) => self.it.dt_checker(d),
            _ => false,
        };
        if !checker {
            return Err("a data restriction outside the datatype checker");
        }
        let range = |it: &mut Interner, r: &Option<DataRange>| match r {
            Some(r) => it.dt_range(r),
            None => Ok(Ranges::FULL),
        };
        Ok(match c {
            C::DataAllValuesFrom(ps, r) if positive => self.it.dt_universal(&ps[0], r)?,
            C::DataMinCardinality(n, d, r) => {
                let x = range(self.it, r)?;
                self.it.dt_node(d, true, u64::from(*n), x)
            }
            C::DataMaxCardinality(n, d, r) if positive => {
                let x = range(self.it, r)?;
                self.it.dt_node(d, false, u64::from(*n), x)
            }
            C::DataExactCardinality(n, d, r) if positive => {
                let x = range(self.it, r)?;
                let a = self.it.dt_node(d, true, u64::from(*n), x);
                let b = self.it.dt_node(d, false, u64::from(*n), x);
                self.conj(vec![a, b])
            }
            _ => return Err("a universal or maximum data restriction in a negative position"),
        })
    }

    /// The checker's atom `≥n d.R` for a count that may pass the syntax's 32 bits, as the
    /// dual of a maximum or of an exact restriction in a negative position (roadmap item
    /// 1388).
    fn dt_at_least(&mut self, n: u64, d: &DataProperty, r: &Option<DataRange>) -> Result<Ex, Why> {
        if !self.it.dt_checker(d) {
            return Err("a data restriction outside the datatype checker");
        }
        let x = match r {
            Some(r) => self.it.dt_range(r)?,
            None => super::dtcheck::range::Ranges::FULL,
        };
        Ok(self.it.dt_node(d, true, n, x))
    }

    /// The singleton classes `N_u` of the individuals of an enumeration, sorted and
    /// without repeats.
    fn singletons(&mut self, is: &std::collections::BTreeSet<Individual>) -> Result<Vec<Ex>, Why> {
        let mut es = Vec::with_capacity(is.len());
        for i in is {
            es.push(self.it.individual(i));
        }
        es.sort_unstable();
        es.dedup();
        Ok(es)
    }

    /// `∃p.f` in a positive position.
    fn some(
        &mut self,
        p: &ObjectPropertyExpression,
        f: &ClassExpression,
        d: usize,
    ) -> Result<Ex, Why> {
        let r = self.role(p)?;
        let f = self.pos(f, d)?;
        Ok(if f == BOTTOM {
            BOTTOM
        } else {
            self.it.node(Node::Exist(r, f))
        })
    }

    /// `≥n p.f` in a positive position, n ≥ 2: n existential restrictions with fresh,
    /// pairwise disjoint fillers below f (Kazakov's Lemma 2, the paper's DL2 with the
    /// inequalities of the witnesses read as the disjointness of their classes).
    fn at_least(
        &mut self,
        n: u32,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        if n > MAX_MIN {
            return Err("a minimum cardinality above 64");
        }
        let r = self.role(p)?;
        let fill = match f {
            Some(f) => self.pos(f, d)?,
            None => TOP,
        };
        if fill == BOTTOM {
            return Ok(BOTTOM);
        }
        let mut bs = Vec::with_capacity(n as usize);
        let mut es = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let b = self.it.fresh_class();
            if fill != TOP {
                self.out.subs.push((b, fill));
            }
            bs.push(b);
            es.push(self.it.node(Node::Exist(r, b)));
        }
        if self.rooted {
            // fillers disjoint everywhere are unsound once a nominal can merge them, so
            // the successor terms differ instead, under a holder of their own
            let m = self.it.fresh_class();
            let all = self.conj(es.clone());
            self.out.subs.push((m, all));
            self.out.ne.push((m, es));
            return Ok(m);
        }
        self.out.witnesses |= n >= 2;
        self.out.disjoint.push(bs);
        let h = self.conj(es);
        if !self.order {
            return Ok(h);
        }
        // a name of the minimum's own, which no rule builds from the witnesses, so that
        // it holds only where an axiom states the minimum
        let g = self.it.fresh_class();
        self.out.subs.push((g, h));
        self.out.least.push((g, h, n, r, fill));
        Ok(g)
    }

    /// `¬f` in a positive position: `x` with `x ⊓ y ⊑ ⊥` for f's negative form y, and
    /// `g`'s positive form for `f = ¬g`.
    fn not(&mut self, f: &ClassExpression, d: usize) -> Result<Ex, Why> {
        if let ClassExpression::ObjectComplementOf(g) = f {
            return self.pos(g, d);
        }
        let g = self.neg(f, d)?;
        Ok(match g {
            TOP => BOTTOM,
            BOTTOM => TOP,
            _ => {
                let x = self.it.fresh_class();
                let both = self.it.conj(x, g);
                self.out.subs.push((both, BOTTOM));
                x
            }
        })
    }

    /// `y` with `c ⊑ y`.
    fn neg(&mut self, c: &ClassExpression, depth: usize) -> Result<Ex, Why> {
        use ClassExpression as C;
        if depth > 256 {
            return Err("class expressions nested too deeply");
        }
        let d = depth + 1;
        Ok(match c {
            C::Class(c) => self.it.class(c),
            C::ObjectIntersectionOf(cs) => {
                if self.order
                    && has_guarded_card(cs)
                    && let Some(res) = self.neg_inter_order(cs, d)
                {
                    return res;
                }
                // `D ⊓ ¬F ⊑ y` is the clause `D → y ⊔ F`, with a body, where the complement
                // alone would give a clause of every context; so are `∀r.F` and `≤n r.F`,
                // whose duals are `∃r.¬F` and `≥(n+1) r.F`
                let (moved, plain): (Vec<&ClassExpression>, Vec<&ClassExpression>) =
                    cs.iter().partition(|c| self.dual(c).is_some());
                if moved.is_empty() || plain.is_empty() {
                    let es = cs
                        .iter()
                        .map(|c| self.neg(c, d))
                        .collect::<Result<_, _>>()?;
                    return Ok(self.conj(es));
                }
                let mut body = plain
                    .iter()
                    .map(|c| self.neg(c, d))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut head = Vec::new();
                for c in moved {
                    let dual = self.dual(c).expect("a conjunct with a dual");
                    let h = self.pos(&dual, d)?;
                    // with counting the at-least conjunction of a moved maximum ranks
                    // lowest, item 728
                    if self.counting
                        && matches!(c, C::ObjectMaxCardinality(n, ..) if *n >= 1)
                        && h != TOP
                        && h != BOTTOM
                    {
                        self.out.low.push(h);
                    }
                    head.push(h);
                }
                if head.contains(&TOP) || body.contains(&BOTTOM) {
                    return Ok(BOTTOM);
                }
                body.retain(|&e| e != TOP);
                head.retain(|&e| e != BOTTOM);
                let y = self.it.fresh_class();
                if head.is_empty() {
                    let b = self.conj(body);
                    self.out.subs.push((b, y));
                } else {
                    head.push(y);
                    head.sort_unstable();
                    head.dedup();
                    body.sort_unstable();
                    body.dedup();
                    self.out.clauses.push((body, head));
                }
                y
            }
            C::ObjectUnionOf(cs) => {
                let mut es: Vec<Ex> = cs
                    .iter()
                    .map(|c| self.neg(c, d))
                    .collect::<Result<_, _>>()?;
                if es.contains(&TOP) {
                    return Ok(TOP);
                }
                es.retain(|&e| e != BOTTOM);
                es.sort_unstable();
                es.dedup();
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => {
                        let y = self.it.fresh_class();
                        for e in es {
                            self.out.subs.push((e, y));
                        }
                        y
                    }
                }
            }
            C::ObjectComplementOf(f) => {
                // ¬f ⊑ y is ⊤ ⊑ f ⊔ y
                let x = self.pos(f, d)?;
                match x {
                    TOP => BOTTOM,
                    BOTTOM => TOP,
                    _ => {
                        let y = self.it.fresh_class();
                        self.out.clauses.push((Vec::new(), vec![x, y]));
                        y
                    }
                }
            }
            C::ObjectSomeValuesFrom(p, f) => self.neg_some(p, Some(f), d)?,
            C::ObjectMinCardinality(0, ..) => TOP,
            C::ObjectMinCardinality(1, p, f) => self.neg_some(p, f.as_deref(), d)?,
            C::ObjectMinCardinality(n, p, f) if self.counting && self.rooted => {
                // ≥n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f, with a holder for the maximum: a rooted
                // run keeps its rules (F24, item 728)
                let m = self.pos(&C::ObjectMaxCardinality(n - 1, p.clone(), f.clone()), d)?;
                self.global_or(m)?
            }
            C::ObjectMinCardinality(n, p, f) if self.counting => {
                // ≥n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f, written as the paper's at-most clause
                // itself, `p_B(x, z_1) ∧ … ∧ p_B(x, z_n) → y ⊔ ⋁ z_i ≈ z_j`, item 728
                let r = self.role(p)?;
                let b = self.qualifier(f.as_deref(), d)?;
                if b == BOTTOM {
                    return Ok(BOTTOM);
                }
                let y = self.it.fresh_class();
                self.out.lazy.push((None, n - 1, r, b, vec![y]));
                y
            }
            C::ObjectMinCardinality(..) => {
                return Err("a minimum cardinality above one in a negative position");
            }
            C::ObjectAllValuesFrom(p, f) => {
                // ∀p.f ⊑ y is ⊤ ⊑ y ⊔ ∃p.¬f
                let r = self.role(p)?;
                let nf = self.not(f, d)?;
                if nf == BOTTOM {
                    return Ok(TOP);
                }
                let e = self.it.node(Node::Exist(r, nf));
                let y = self.it.fresh_class();
                self.out.clauses.push((Vec::new(), vec![e, y]));
                y
            }
            C::ObjectMaxCardinality(n, p, f) => {
                // ≤n p.f ⊑ y is ⊤ ⊑ y ⊔ ≥(n+1) p.f, which without counting is ∃p.f
                // without counting any minimum above zero reads as an existential restriction
                let n1 = match n.checked_add(1) {
                    Some(k) => k,
                    None if self.counting => return Err("a cardinality too large"),
                    None => *n,
                };
                let m = self.pos(&C::ObjectMinCardinality(n1, p.clone(), f.clone()), d)?;
                // with counting the at-least conjunction of ≥(n+1) ranks lowest, item 728
                if self.counting && *n >= 1 && m != TOP && m != BOTTOM {
                    self.out.low.push(m);
                }
                self.global_or(m)?
            }
            C::ObjectExactCardinality(0, p, f) => {
                let m = self.pos(&C::ObjectMinCardinality(1, p.clone(), f.clone()), d)?;
                self.global_or(m)?
            }
            C::ObjectExactCardinality(n, p, f) if self.counting && self.rooted => {
                // =n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f ⊔ ≥(n+1) p.f, with a holder for the
                // maximum: a rooted run keeps its rules (F24, item 728)
                let lo = self.pos(&C::ObjectMaxCardinality(n - 1, p.clone(), f.clone()), d)?;
                let n1 = n.checked_add(1).ok_or("a cardinality too large")?;
                let hi = self.pos(&C::ObjectMinCardinality(n1, p.clone(), f.clone()), d)?;
                if lo == TOP || hi == TOP {
                    return Ok(BOTTOM);
                }
                let mut head: Vec<Ex> = [lo, hi].into_iter().filter(|&e| e != BOTTOM).collect();
                let y = self.it.fresh_class();
                head.push(y);
                head.sort_unstable();
                head.dedup();
                if head.len() == 1 {
                    return Ok(TOP);
                }
                self.out.clauses.push((Vec::new(), head));
                y
            }
            C::ObjectExactCardinality(n, p, f) if self.counting => {
                // =n p.f ⊑ y is ⊤ ⊑ y ⊔ ≤(n-1) p.f ⊔ ≥(n+1) p.f, with H the at-least
                // conjunction, which the order ranks lowest, item 728. For n = 1 the maximum
                // is ∀p.¬f, and the axiom is ∃p.f ⊑ y ⊔ H, an existential restriction in a
                // negative position as any other, so that a context derives y ⊔ H only once
                // it knows a neighbour in f, a successor through its context or the
                // predecessor through its own, and never from a hypothesis about the
                // predecessor. For n ≥ 2 it is the paper's at-most clause itself,
                // `p_B(x, z_1) ∧ … ∧ p_B(x, z_n) → y ⊔ H ⊔ ⋁ z_i ≈ z_j`, whose qualifier
                // has a name when it is compound.
                let r = self.role(p)?;
                let b = match f {
                    Some(f) if *n == 1 => self.neg(f, d)?,
                    _ => self.qualifier(f.as_deref(), d)?,
                };
                if b == BOTTOM {
                    return Ok(BOTTOM);
                }
                let n1 = n.checked_add(1).ok_or("a cardinality too large")?;
                let hi = self.pos(&C::ObjectMinCardinality(n1, p.clone(), f.clone()), d)?;
                if hi == TOP {
                    return Ok(BOTTOM);
                }
                let y = self.it.fresh_class();
                if hi != BOTTOM {
                    self.out.low.push(hi);
                }
                if *n == 1 {
                    let e = self.it.node(Node::Exist(r, b));
                    if hi == BOTTOM {
                        self.out.subs.push((e, y));
                    } else {
                        self.out.clauses.push((vec![e], vec![y, hi]));
                    }
                } else {
                    let mut head = vec![y];
                    if hi != BOTTOM {
                        head.push(hi);
                    }
                    self.out.lazy.push((None, n - 1, r, b, head));
                }
                y
            }
            C::ObjectExactCardinality(..) => {
                return Err("an exact cardinality in a negative position");
            }
            // `{a, b} ⊑ y` is `N_a ⊑ y` and `N_b ⊑ y`
            C::ObjectOneOf(is) if self.rooted => {
                let es = self.singletons(is)?;
                match es.len() {
                    0 => BOTTOM,
                    1 => es[0],
                    _ => {
                        let y = self.it.fresh_class();
                        for e in es {
                            self.out.subs.push((e, y));
                        }
                        y
                    }
                }
            }
            C::ObjectHasValue(p, i) if self.rooted => {
                let one = C::ObjectOneOf(std::iter::once(i.clone()).collect());
                self.neg(&C::ObjectSomeValuesFrom(p.clone(), Box::new(one)), d)?
            }
            C::ObjectOneOf(_) | C::ObjectHasValue(..) => return Err("individuals"),
            C::ObjectHasSelf(p) if self.diagonals_allowed => self.self_loop(p)?,
            C::ObjectHasSelf(_) => return Err("self restrictions"),
            C::DataSomeValuesFrom(..) | C::DataHasValue(..) if self.data => self.el(c)?,
            C::DataMinCardinality(..) if self.data => self.dt(c, false)?,
            // ∀d.R ⊑ y is ⊤ ⊑ y ⊔ ∃d.¬R, and ≤n d.R ⊑ y is ⊤ ⊑ y ⊔ ≥(n+1) d.R, so the
            // body keeps only atoms of the at-least kind (roadmap item 1388)
            C::DataAllValuesFrom(..) if self.data && !self.rooted && self.dual(c).is_some() => {
                let dual = self.dual(c).expect("a data restriction with a dual");
                let m = self.pos(&dual, d)?;
                self.global_or(m)?
            }
            // the checker counts in 64 bits, so n + 1 has an atom for every n the syntax
            // allows
            C::DataMaxCardinality(n, p, r) if self.data && !self.rooted => {
                let m = self.dt_at_least(u64::from(*n) + 1, p, r)?;
                self.global_or(m)?
            }
            // =n d.R ⊑ y is ≥n d.R ⊑ y ⊔ ≥(n+1) d.R
            C::DataExactCardinality(n, p, r) if self.data && !self.rooted => {
                let lo = self.dt_at_least(u64::from(*n), p, r)?;
                let hi = self.dt_at_least(u64::from(*n) + 1, p, r)?;
                if lo == BOTTOM || hi == TOP {
                    return Ok(BOTTOM);
                }
                if lo == TOP && hi == BOTTOM {
                    return Ok(TOP);
                }
                let y = self.it.fresh_class();
                match (lo, hi) {
                    (_, BOTTOM) => self.out.subs.push((lo, y)),
                    (TOP, _) => self.out.clauses.push((Vec::new(), sorted2(hi, y))),
                    _ => self.out.clauses.push((vec![lo], sorted2(hi, y))),
                }
                y
            }
            _ => return Err("data restrictions"),
        })
    }

    /// The dual that a conjunct in a negative position moves to the head as: `F` for `¬F`,
    /// `∃r.¬F` for `∀r.F` and `≥(n+1) r.F` for `≤n r.F`.
    fn dual(&self, c: &ClassExpression) -> Option<ClassExpression> {
        use ClassExpression as C;
        match c {
            C::ObjectMinCardinality(n, p, f) if self.counting && *n >= 2 => {
                Some(C::ObjectMaxCardinality(n - 1, p.clone(), f.clone()))
            }
            C::ObjectComplementOf(f) => Some((**f).clone()),
            C::ObjectAllValuesFrom(p, f) => Some(C::ObjectSomeValuesFrom(
                p.clone(),
                Box::new(C::ObjectComplementOf(f.clone())),
            )),
            C::ObjectMaxCardinality(n, p, f) => Some(C::ObjectMinCardinality(
                n.checked_add(1)?,
                p.clone(),
                f.clone(),
            )),
            // the data restrictions of a run whose data are the checker's: `∃d.¬R` for
            // `∀d.R` and `≥(n+1) d.R` for `≤n d.R`, which keep every body atom of the
            // at-least kind (roadmap item 1388)
            C::DataAllValuesFrom(ps, r) if self.data && !self.rooted && ps.len() == 1 => Some(
                C::DataSomeValuesFrom(ps.clone(), DataRange::ComplementOf(Box::new(r.clone()))),
            ),
            C::DataMaxCardinality(n, d, r) if self.data && !self.rooted => Some(
                C::DataMinCardinality(n.checked_add(1)?, d.clone(), r.clone()),
            ),
            _ => None,
        }
    }

    /// `y` for an expression in a negative position whose dual, `m`, holds in every context
    /// where it does not: `⊤ → y ⊔ m`.
    fn global_or(&mut self, m: Ex) -> Result<Ex, Why> {
        Ok(match m {
            TOP => BOTTOM,
            BOTTOM => TOP,
            _ => {
                let y = self.it.fresh_class();
                self.out.clauses.push((Vec::new(), vec![m, y]));
                y
            }
        })
    }

    fn neg_some(
        &mut self,
        p: &ObjectPropertyExpression,
        f: Option<&ClassExpression>,
        d: usize,
    ) -> Result<Ex, Why> {
        let r = self.role(p)?;
        let g = match f {
            Some(f) => self.neg(f, d)?,
            None => TOP,
        };
        Ok(if g == BOTTOM {
            BOTTOM
        } else {
            self.it.node(Node::Exist(r, g))
        })
    }

    /// `⊓lhs ⊑ ⊔rhs`.
    fn sub(&mut self, lhs: Vec<ClassExpression>, rhs: Vec<ClassExpression>) -> Result<(), Why> {
        if self.order {
            let _ = self
                .sub_order(lhs, rhs, 0, false)
                .expect("non-neg sub_order always returns Some")?;
            return Ok(());
        }
        use ClassExpression as C;
        let mut left: Vec<ClassExpression> = Vec::new();
        let mut right: Vec<ClassExpression> = Vec::new();
        let mut todo_l = lhs;
        let mut todo_r = rhs;
        let mut steps = 0usize;
        while !todo_l.is_empty() || !todo_r.is_empty() {
            steps += 1;
            if steps > 4096 {
                return Err("class expressions nested too deeply");
            }
            if let Some(c) = todo_l.pop() {
                match c {
                    C::ObjectIntersectionOf(cs) => todo_l.extend(cs),
                    // a complement, a universal or a maximum on the left is its dual on the
                    // right, which keeps the clause's body
                    c if self.dual(&c).is_some() => {
                        let dual = self.dual(&c).expect("a dual");
                        todo_r.push(dual)
                    }
                    C::Class(ref k) if k.as_str() == vocab::OWL_THING => {}
                    c => left.push(c),
                }
                continue;
            }
            if let Some(c) = todo_r.pop() {
                match c {
                    C::ObjectUnionOf(cs) => todo_r.extend(cs),
                    C::ObjectComplementOf(f) => todo_l.push(*f),
                    C::Class(ref k) if k.as_str() == vocab::OWL_NOTHING => {}
                    c => right.push(c),
                }
            }
        }
        let mut body = left
            .iter()
            .map(|c| self.neg(c, 0))
            .collect::<Result<Vec<_>, _>>()?;
        let mut head = right
            .iter()
            .map(|c| self.pos(c, 0))
            .collect::<Result<Vec<_>, _>>()?;
        if head.contains(&TOP) || body.contains(&BOTTOM) {
            return Ok(());
        }
        head.retain(|&x| x != BOTTOM);
        head.sort_unstable();
        head.dedup();
        body.retain(|&x| x != TOP);
        body.sort_unstable();
        body.dedup();
        if head.iter().any(|h| body.contains(h)) {
            return Ok(());
        }
        if head.len() <= 1 {
            let y = self.conj(body);
            let x = head.first().copied().unwrap_or(BOTTOM);
            if x != y {
                self.out.subs.push((y, x));
            }
        } else {
            self.out.clauses.push((body, head));
        }
        Ok(())
    }

    /// Negative intersection under `order` when any conjunct is an exact cardinality or a
    /// minimum cardinality `>= 2` (item 896, R4). Returns `None` when guarded flattening
    /// exceeds its work cap without violating the nesting limit, so `neg()` can fall back
    /// to its wide, shallow negative-intersection path without mutating state.
    fn neg_inter_order(
        &mut self,
        cs: &std::collections::BTreeSet<ClassExpression>,
        depth: usize,
    ) -> Option<Result<Ex, Why>> {
        self.sub_order(cs.iter().cloned().collect(), Vec::new(), depth, true)
    }

    /// Guarded normalization for `⊓lhs ⊑ ⊔rhs` (and `neg(⊓lhs)` when `as_neg` is true)
    /// under `order` (item 896, R4).
    ///
    /// Splits `=n r.F` (`n >= 1`) into `≥n r.F` on the LHS (shadowed for `n = 1`, guarded
    /// lazy DL-clause for `n >= 2`) and `≥(n+1) r.F` in the guarded head, after validating
    /// the premise role and qualifier and preserving the bottom-filler vacuity shortcut.
    /// Keeps `≥n r.F` (`n >= 2`) as a guarded lazy DL-clause instead of creating an at-most
    /// holder `M_{≤n-1}`. Tracks per-node nesting depth during flattening.
    fn sub_order(
        &mut self,
        lhs: Vec<ClassExpression>,
        rhs: Vec<ClassExpression>,
        depth: usize,
        as_neg: bool,
    ) -> Option<Result<Ex, Why>> {
        use ClassExpression as C;
        if depth > 256 {
            return Some(Err("class expressions nested too deeply"));
        }
        let mut left: Vec<(ClassExpression, usize)> = Vec::new();
        let mut mins_l: Vec<(
            u32,
            ObjectPropertyExpression,
            Option<Box<ClassExpression>>,
            usize,
        )> = Vec::new();
        let mut exacts_l: Vec<(
            u32,
            ObjectPropertyExpression,
            Option<Box<ClassExpression>>,
            usize,
        )> = Vec::new();
        let mut right: Vec<(ClassExpression, bool, usize)> = Vec::new();
        let mut todo_l: Vec<(ClassExpression, usize)> =
            lhs.into_iter().map(|c| (c, depth)).collect();
        let mut todo_r: Vec<(ClassExpression, bool, usize)> =
            rhs.into_iter().map(|c| (c, false, depth)).collect();
        let mut steps = 0usize;
        while !todo_l.is_empty() || !todo_r.is_empty() {
            steps += 1;
            if steps > 4096 {
                return if as_neg {
                    None
                } else {
                    Some(Err("class expressions nested too deeply"))
                };
            }
            if let Some((c, cd)) = todo_l.pop() {
                if cd > 256 {
                    return Some(Err("class expressions nested too deeply"));
                }
                let nd = cd + 1;
                match c {
                    C::ObjectIntersectionOf(cs) => {
                        todo_l.extend(cs.into_iter().map(|x| (x, nd)));
                    }
                    C::ObjectExactCardinality(0, p, f) => {
                        todo_r.push((C::ObjectMinCardinality(1, p, f), false, nd));
                    }
                    C::ObjectExactCardinality(n, p, f) => {
                        exacts_l.push((n, p, f, nd));
                    }
                    C::ObjectMinCardinality(0, ..) => {}
                    C::ObjectMinCardinality(n, p, f) if n >= 2 => {
                        mins_l.push((n, p, f, nd));
                    }
                    C::ObjectMaxCardinality(n, p, f) => {
                        let Some(n1) = n.checked_add(1) else {
                            return Some(Err("a cardinality too large"));
                        };
                        todo_r.push((C::ObjectMinCardinality(n1, p, f), n >= 1, cd));
                    }
                    C::ObjectComplementOf(f) => {
                        todo_r.push((*f, false, nd));
                    }
                    c if self.dual(&c).is_some() => {
                        let dual = self.dual(&c).expect("a dual");
                        todo_r.push((dual, false, cd));
                    }
                    C::Class(ref k) if k.as_str() == vocab::OWL_THING => {}
                    c => left.push((c, cd)),
                }
                continue;
            }
            if let Some((c, is_low, cd)) = todo_r.pop() {
                if cd > 256 {
                    return Some(Err("class expressions nested too deeply"));
                }
                let nd = cd + 1;
                match c {
                    C::ObjectUnionOf(cs) => {
                        todo_r.extend(cs.into_iter().map(|x| (x, false, nd)));
                    }
                    C::ObjectComplementOf(f) => todo_l.push((*f, nd)),
                    C::Class(ref k) if k.as_str() == vocab::OWL_NOTHING => {}
                    c => right.push((c, is_low, cd)),
                }
            }
        }
        Some(self.finish_sub_order(left, mins_l, exacts_l, right, as_neg))
    }

    #[allow(clippy::type_complexity)]
    fn finish_sub_order(
        &mut self,
        left: Vec<(ClassExpression, usize)>,
        mins_l: Vec<(
            u32,
            ObjectPropertyExpression,
            Option<Box<ClassExpression>>,
            usize,
        )>,
        exacts_l: Vec<(
            u32,
            ObjectPropertyExpression,
            Option<Box<ClassExpression>>,
            usize,
        )>,
        right: Vec<(ClassExpression, bool, usize)>,
        as_neg: bool,
    ) -> Result<Ex, Why> {
        use ClassExpression as C;
        // Normalize every subexpression before tautology short-circuits so unsupported
        // roles, fillers, cardinalities, or depth limits reject the axiom consistently.
        let mut body = left
            .iter()
            .map(|(c, cd)| self.neg(c, *cd))
            .collect::<Result<Vec<_>, _>>()?;
        let mut norm_mins: Vec<(u32, Role, Ex)> = Vec::with_capacity(mins_l.len() + exacts_l.len());
        for (n, p, f, cd) in &mins_l {
            let r = self.role(p)?;
            let b = self.qualifier(f.as_deref(), *cd)?;
            norm_mins.push((*n, r, b));
        }
        let mut head = Vec::with_capacity(right.len() + exacts_l.len());
        for (c, is_low, cd) in &right {
            let h = self.pos(c, *cd)?;
            if *is_low && self.counting && h != TOP && h != BOTTOM {
                self.out.low.push(h);
            }
            head.push(h);
        }
        for (n, p, f, cd) in &exacts_l {
            let r = self.role(p)?;
            let b = match f.as_deref() {
                Some(f) if *n == 1 => self.neg(f, *cd)?,
                _ => self.qualifier(f.as_deref(), *cd)?,
            };
            if b == BOTTOM {
                body.push(BOTTOM);
                continue;
            }
            let n1 = n.checked_add(1).ok_or("a cardinality too large")?;
            let h = self.pos(&C::ObjectMinCardinality(n1, p.clone(), f.clone()), *cd)?;
            if self.counting && h != TOP && h != BOTTOM {
                self.out.low.push(h);
            }
            head.push(h);
            if *n == 1 {
                body.push(self.it.node(Node::Exist(r, b)));
            } else {
                norm_mins.push((*n, r, b));
            }
        }
        if head.contains(&TOP)
            || body.contains(&BOTTOM)
            || norm_mins.iter().any(|&(_, _, b)| b == BOTTOM)
        {
            return Ok(if as_neg { BOTTOM } else { TOP });
        }
        head.retain(|&x| x != BOTTOM);
        head.sort_unstable();
        head.dedup();
        body.retain(|&x| x != TOP);
        body.sort_unstable();
        body.dedup();
        if head.iter().any(|h| body.contains(h)) {
            return Ok(if as_neg { BOTTOM } else { TOP });
        }
        let ret = if as_neg {
            if norm_mins.is_empty() && head.is_empty() {
                return Ok(self.conj(body));
            }
            let y = self.it.fresh_class();
            head.push(y);
            head.sort_unstable();
            head.dedup();
            y
        } else {
            TOP
        };
        if norm_mins.is_empty() {
            if head.len() <= 1 {
                let y = self.conj(body);
                let x = head.first().copied().unwrap_or(BOTTOM);
                if x != y {
                    self.out.subs.push((y, x));
                }
            } else {
                self.out.clauses.push((body, head));
            }
            return Ok(ret);
        }
        norm_mins.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));
        norm_mins.dedup();
        let base_guard = if body.is_empty() {
            None
        } else {
            Some(self.conj(body.clone()))
        };
        for &(n_i, r_i, b_i) in &norm_mins[1..] {
            let y_i = self.it.fresh_class();
            self.out
                .lazy
                .push((base_guard, n_i - 1, r_i, b_i, vec![y_i]));
            body.push(y_i);
        }
        let primary_guard = if body.is_empty() {
            None
        } else {
            Some(self.conj(body))
        };
        let (n_0, r_0, b_0) = norm_mins[0];
        self.out.lazy.push((primary_guard, n_0 - 1, r_0, b_0, head));
        Ok(ret)
    }

    /// Whether an axiom is a role axiom the run takes before the class axioms.
    fn is_role_axiom(ax: &AxiomKind) -> bool {
        use AxiomKind as K;
        matches!(
            ax,
            K::SubObjectPropertyOf(..)
                | K::EquivalentObjectProperties(_)
                | K::InverseObjectProperties(..)
                | K::SymmetricObjectProperty(_)
                | K::TransitiveObjectProperty(_)
                | K::FunctionalObjectProperty(_)
                | K::InverseFunctionalObjectProperty(_)
                | K::DisjointObjectProperties(_)
                | K::AsymmetricObjectProperty(_)
                | K::IrreflexiveObjectProperty(_)
                | K::ReflexiveObjectProperty(_)
        )
    }

    /// Normalize a role axiom, returning the role itself for an irreflexivity declaration.
    fn role_axiom(&mut self, ax: &AxiomKind) -> Result<Option<Role>, Why> {
        use AxiomKind as K;
        match ax {
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), s) => {
                let (r, s) = (self.role(p)?, self.role(s)?);
                self.out.role_subs.push((r, s));
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), s) => {
                let s = self.role(s)?;
                let rs = ps
                    .iter()
                    .map(|p| self.role(p))
                    .collect::<Result<Vec<_>, _>>()?;
                match rs.len() {
                    0 => {}
                    1 => self.out.role_subs.push((rs[0], s)),
                    _ => self.out.chains.push((rs, s)),
                }
            }
            K::EquivalentObjectProperties(ps) => {
                let rs = ps
                    .iter()
                    .map(|p| self.role(p))
                    .collect::<Result<Vec<_>, _>>()?;
                for w in 0..rs.len() {
                    self.out.role_subs.push((rs[w], rs[(w + 1) % rs.len()]));
                }
            }
            K::InverseObjectProperties(p, q) => {
                let (p, q) = (self.role(p)?, self.role(&q.inverse())?);
                self.out.role_subs.push((p, q));
                self.out.role_subs.push((q, p));
            }
            K::SymmetricObjectProperty(p) => {
                let (r, i) = (self.role(p)?, self.role(&p.inverse())?);
                self.out.role_subs.push((r, i));
            }
            K::TransitiveObjectProperty(p) => {
                let r = self.role(p)?;
                self.out.chains.push((vec![r, r], r));
            }
            K::ReflexiveObjectProperty(p) if self.diagonals_allowed => {
                let r = role_in(self.it, &mut false, p)?;
                self.out.reflexive.push(r);
            }
            // these four read the counting rules, so a run that does not count leaves them out
            K::FunctionalObjectProperty(_)
            | K::InverseFunctionalObjectProperty(_)
            | K::DisjointObjectProperties(_)
            | K::AsymmetricObjectProperty(_)
                if !self.counting =>
            {
                return Err("a role axiom that needs counting");
            }
            K::FunctionalObjectProperty(p) | K::InverseFunctionalObjectProperty(p) => {
                let r = match ax {
                    K::FunctionalObjectProperty(_) => self.role(p)?,
                    _ => self.role(&p.inverse())?,
                };
                let m = self.it.fresh_class();
                self.out.atmost.push((m, 1, r, TOP));
                self.out.subs.push((TOP, m));
            }
            K::DisjointObjectProperties(ps) => {
                let other_bytes = self
                    .out
                    .bytes()
                    .saturating_sub(self.out.rdis.capacity() * 8);
                let inverse = &mut self.out.inverse;
                super::horn::emit_role_pairs(
                    ps.as_slice(),
                    false,
                    self.it,
                    |it, p| role_in(it, inverse, p),
                    &mut self.out.rdis,
                    other_bytes,
                    self.budget.as_deref_mut(),
                    self.stop,
                    &mut self.halt,
                )?;
            }
            K::AsymmetricObjectProperty(p) => {
                let (r, i) = (self.role(p)?, self.role(&p.inverse())?);
                self.out.rdis.push((r, i));
            }
            K::IrreflexiveObjectProperty(p) if self.rooted => {
                // A role and its inverse have the same loops. This declaration
                // introduces no inverse edge that could require the Nom rule.
                return role_in(self.it, &mut false, p).map(Some);
            }
            K::IrreflexiveObjectProperty(p) => {
                let r = role_in(self.it, &mut false, p)?;
                self.out.irreflexive.push(r);
            }
            _ => return Err("not a role axiom"),
        }
        Ok(None)
    }

    fn axiom(&mut self, ax: &AxiomKind) -> Result<(), Why> {
        use AxiomKind as K;
        use ClassExpression as C;
        match ax {
            K::SubClassOf(c, d) => self.sub(vec![c.clone()], vec![d.clone()]),
            K::EquivalentClasses(cs) => {
                let cs: Vec<&ClassExpression> = cs.iter().collect();
                for w in 0..cs.len() {
                    let next = cs[(w + 1) % cs.len()];
                    if cs[w] != next {
                        self.sub(vec![cs[w].clone()], vec![next.clone()])?;
                    }
                }
                Ok(())
            }
            K::DisjointClasses(cs) => {
                let (unique, repeated) = super::dl::split_multiset(cs);
                for &r in &repeated {
                    self.empty(r)?;
                }
                if unique.len() >= 2 {
                    let mut es = unique
                        .iter()
                        .map(|c| self.neg(c, 0))
                        .collect::<Result<Vec<_>, _>>()?;
                    es.sort_unstable();
                    let mut last_empty = None;
                    for w in es.windows(2) {
                        if w[0] == w[1] && w[0] != BOTTOM && last_empty != Some(w[0]) {
                            self.out.subs.push((w[0], BOTTOM));
                            last_empty = Some(w[0]);
                        }
                    }
                    es.dedup();
                    es.retain(|&e| e != BOTTOM);
                    if es.len() >= 2 {
                        self.out.disjoint.push(es);
                    }
                }
                Ok(())
            }
            K::DisjointUnion(c, ds) => {
                let (unique, repeated) = super::dl::split_multiset(ds);
                let c = C::Class(c.clone());
                self.sub(
                    vec![c.clone()],
                    unique.iter().map(|d| (*d).clone()).collect(),
                )?;
                for &d in &unique {
                    self.sub(vec![d.clone()], vec![c.clone()])?;
                }
                for &r in &repeated {
                    self.empty(r)?;
                }
                if unique.len() >= 2 {
                    let surviving: Multiset<ClassExpression> =
                        unique.into_iter().cloned().collect();
                    self.axiom(&K::DisjointClasses(surviving))?;
                }
                Ok(())
            }
            K::ObjectPropertyDomain(p, c) => self.sub(
                vec![C::ObjectSomeValuesFrom(
                    p.clone(),
                    Box::new(C::Class(Class::thing())),
                )],
                vec![c.clone()],
            ),
            K::ObjectPropertyRange(p, c) => {
                let r = self.role(p)?;
                let c = self.pos(c, 0)?;
                if c != TOP {
                    self.out.ranges.push((r, c));
                }
                Ok(())
            }
            // the assertions outside OWL 2 EL, read as singleton inclusions
            K::ClassAssertion(c, i) if self.rooted => {
                self.sub(vec![C::ObjectOneOf([i.clone()].into())], vec![c.clone()])
            }
            K::ObjectPropertyAssertion(p, a, b) if self.rooted => self.sub(
                vec![C::ObjectOneOf([a.clone()].into())],
                vec![C::ObjectHasValue(p.clone(), b.clone())],
            ),
            K::NegativeObjectPropertyAssertion(p, a, b) if self.rooted => self.sub(
                vec![
                    C::ObjectOneOf([a.clone()].into()),
                    C::ObjectHasValue(p.clone(), b.clone()),
                ],
                vec![C::Class(Class::nothing())],
            ),
            // the data axioms of a run whose data properties are all the checker's, as the
            // Horn normalization takes them (roadmap item 768)
            K::DataPropertyAssertion(d, a, v) | K::NegativeDataPropertyAssertion(d, a, v)
                if self.rooted && self.data && self.it.dt_checker(d) =>
            {
                let positive = matches!(ax, K::DataPropertyAssertion(..));
                let value = self.it.dt_literal(v)?;
                let atom = self.it.dt_node(d, positive, u64::from(positive), value);
                let nominal = self.it.individual(a);
                self.out.subs.push((nominal, atom));
                Ok(())
            }
            K::DataPropertyDomain(d, c) if self.data => self.sub(
                vec![C::DataSomeValuesFrom(
                    vec![d.clone()],
                    DataRange::Datatype(Datatype::new(vocab::RDFS_LITERAL)),
                )],
                vec![c.clone()],
            ),
            K::DataPropertyRange(d, r) if self.data && self.it.dt_checker(d) => {
                let x = self.it.dt_range(r)?;
                let r = self.it.role(RoleName::Data(d.clone()));
                self.out.dt_ranges.push((r, x));
                Ok(())
            }
            K::FunctionalDataProperty(d) if self.data && self.it.dt_checker(d) => {
                let r = self.it.role(RoleName::Data(d.clone()));
                self.out.functional.push(r);
                Ok(())
            }
            // the pairs of a disjointness of checker properties, which the components put
            // in one component and the checker reads as disjoint pairs, as the Horn rules
            // take them; one with a property outside the checker, such as the top or
            // bottom data property, is left out (roadmap item 1388)
            K::DisjointDataProperties(ps) if self.data && !self.rooted => {
                let slice = ps.as_slice();
                let mut work = 0usize;
                for d in slice {
                    work += 1;
                    if work.is_multiple_of(super::index::POLL_WORK) && (self.stop)() {
                        self.halt = Some(Halt::Stopped);
                        return Err("cancelled");
                    }
                    if !self.it.dt_checker(d) {
                        return Err("a data property outside the datatype checker");
                    }
                }
                let other_bytes = self
                    .out
                    .bytes()
                    .saturating_sub(self.out.dt_disjoint.capacity() * 8);
                super::horn::emit_role_pairs(
                    slice,
                    false,
                    self.it,
                    |it, d| Ok(it.role(RoleName::Data(d.clone()))),
                    &mut self.out.dt_disjoint,
                    other_bytes,
                    self.budget.as_deref_mut(),
                    self.stop,
                    &mut self.halt,
                )
            }
            // a definition outside OWL 2 EL, which the checker's atoms read in place of its
            // datatype, as the Horn rules take it; another definition of the same
            // datatype and one of a reserved name stay out
            K::DatatypeDefinition(d, r)
                if self.data
                    && !self.rooted
                    && !vocab::is_reserved(d.as_str())
                    && self.it.dt_run.as_ref().is_some_and(|run| {
                        run.defs.map().get(d).map(std::sync::Arc::as_ref) == Some(r)
                    }) =>
            {
                self.it.dt_range(&DataRange::Datatype(d.clone()))?;
                Ok(())
            }
            _ => Err("an axiom Tier D does not take"),
        }
    }

    /// `c ⊑ ⊥`, using `neg` directly when it succeeds so wide shallow conjunctions do not
    /// hit `sub`'s flattening step cap, and falling back to `sub` otherwise.
    fn empty(&mut self, c: &ClassExpression) -> Result<(), Why> {
        let mark = self.out.mark();
        match self.neg(c, 0) {
            Ok(e) => {
                if e != BOTTOM {
                    self.out.subs.push((e, BOTTOM));
                }
                Ok(())
            }
            Err(_) => {
                self.out.truncate(mark);
                self.sub(vec![c.clone()], vec![])
            }
        }
    }
}

/// What the caller lets the normalization of a Tier D run take.
#[derive(Clone, Copy)]
pub struct Allowed {
    /// number restrictions and the other axioms that need counting
    pub counting: bool,
    /// individuals and nominals, through the root of a rooted run
    pub rooted: bool,
    /// the order between the number restrictions of a run that counts without the root
    pub order: bool,
    /// how far the automata that unfold the universals are reduced, as
    /// [`super::horn::dl_reduction`] reads the levels
    pub automata: u8,
    /// the data restrictions and data axioms of a run whose data properties are all the
    /// datatype checker's, as atoms that [`super::dl_data`] relates (roadmap item 768)
    pub data: bool,
}

impl Default for Allowed {
    fn default() -> Self {
        Allowed {
            counting: false,
            rooted: false,
            order: false,
            automata: 2,
            data: false,
        }
    }
}

/// The normalization of a Tier D run: the axioms outside OWL 2 EL that it takes, with the
/// clauses of case analysis, after the EL axioms are in `ax`. `None` when it takes no axiom
/// that needs case analysis, or when the role inclusions are not regular or their automata
/// pass the limit, and then `ax` is as it was, the interner aside. The answer's flags say
/// which axioms were taken. A run that does not allow counting leaves the axioms that need
/// it out, as the normalization did before it counted.
pub fn normalize(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    allowed: Allowed,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    normalize_within(axioms, it, ax, limit, stop, allowed, ORDER_RELATIONS, true)
}

/// [`normalize`] with the most relations that [`number_order`] adds.
#[allow(clippy::too_many_arguments)]
fn normalize_within(
    axioms: &[&AxiomKind],
    it: &mut Interner,
    ax: &mut Axioms,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
    allowed: Allowed,
    relations: usize,
    diagonals_allowed: bool,
) -> Result<Option<(Vec<bool>, DlAx)>, Halt> {
    let mut taken = vec![false; axioms.len()];
    // individuals make the run rooted: those the EL part interned before the
    // normalization, and those the axioms outside it hold, anonymous ones among them
    let rooted = allowed.rooted
        && (!it.individuals.is_empty() || axioms.iter().any(|k| super::index::holds_individual(k)));
    let counting =
        allowed.counting && any_counts(axioms.iter().copied(), rooted, allowed.data, stop)?;
    let order = allowed.order && counting && !rooted;
    // every object property has its inverse
    let named: Vec<ObjectProperty> = it
        .roles
        .iter()
        .filter_map(|n| match n {
            RoleName::Object(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    for p in named {
        it.role(RoleName::Inverse(p));
    }
    let mut all = Out::default();
    let mut all_chain_inner_bytes = 0usize;
    let mut irreflexive = Vec::new();
    let mut budget = super::horn::PairBudget::new(limit, ax).pooled(it);
    for (i, k) in axioms.iter().enumerate() {
        if !Norm::is_role_axiom(k) {
            continue;
        }
        // the fresh classes of an axiom are those of its last run over this interner
        // that normalized it, so that the contexts kept from that run name the same
        // classes (roadmap item 753)
        let scope = Scope::Dl(it.scope_axiom(k));
        it.begin_scope(scope);
        let mut n = Norm {
            it,
            out: Out::default(),
            counting,
            rooted,
            diagonals_allowed,
            order,
            data: allowed.data,
            budget: Some(&mut budget),
            stop,
            halt: None,
        };
        let result = n.role_axiom(k);
        let halted = n.halt;
        n.it.end_scope();
        let out = n.out;
        if let Some(h) = halted {
            return Err(h);
        }
        if let Ok(irreflexive_role) = result {
            if let Some(r) = irreflexive_role {
                if stop() {
                    return Err(Halt::Stopped);
                }
                let needed = if irreflexive.len() == irreflexive.capacity() {
                    let capacity = irreflexive.capacity().saturating_mul(2).max(4);
                    capacity.saturating_mul(size_of::<Role>())
                } else {
                    0
                };
                budget.check(it, needed)?;
                if needed != 0 {
                    irreflexive.reserve_exact(needed / size_of::<Role>() - irreflexive.len());
                }
                irreflexive.push(r);
            }
            if budget.is_bounded() {
                if !out.rdis.is_empty() && (!all.rdis.is_empty() || all.rdis.capacity() > 0) {
                    let old_cap = all.rdis.capacity();
                    let needed = all.rdis.len().saturating_add(out.rdis.len());
                    if needed > old_cap {
                        let next_cap = old_cap.saturating_mul(2).max(needed).max(4);
                        let growth_bytes = next_cap
                            .saturating_sub(old_cap)
                            .saturating_mul(std::mem::size_of::<(Role, Role)>());
                        budget.check(it, out.bytes().saturating_add(growth_bytes))?;
                    }
                }
                if !out.chains.is_empty() {
                    all_chain_inner_bytes = all_chain_inner_bytes.saturating_add(
                        out.chains
                            .iter()
                            .map(|(c, _)| 32 + c.capacity() * 4)
                            .sum::<usize>(),
                    );
                }
            }
            all.extend(out);
            if budget.is_bounded() {
                let retained = all.role_subs.capacity() * 8
                    + all.chains.capacity() * 32
                    + all_chain_inner_bytes
                    + all.atmost.capacity() * 16
                    + all.subs.capacity() * 8
                    + all.rdis.capacity() * 8
                    + all.irreflexive.capacity() * 4
                    + all.reflexive.capacity() * 4
                    + irreflexive.capacity() * size_of::<Role>();
                budget.set_accum(retained);
            }
            taken[i] = true;
        }
    }
    let mut disjunctive = 0;
    // The budget holds what the role axioms kept, so that the pairs of a
    // `DisjointDataProperties` are admitted with it before they are reserved. The
    // lists the entries hold are summed once here and then per axiom, and the lists
    // themselves are read from their capacities.
    let mut all_inner_bytes = 0usize;
    if budget.is_bounded() {
        all_inner_bytes = all
            .bytes_poll(&mut |work| {
                if work != 0 && stop() {
                    Err(Halt::Stopped)
                } else {
                    Ok(())
                }
            })?
            .saturating_sub(all.shallow());
        budget.set_accum(all.shallow().saturating_add(all_inner_bytes));
    }
    for (i, k) in axioms.iter().enumerate() {
        if taken[i] || Norm::is_role_axiom(k) {
            continue;
        }
        let scope = Scope::Dl(it.scope_axiom(k));
        it.begin_scope(scope);
        let mut n = Norm {
            it,
            out: Out::default(),
            counting,
            rooted,
            diagonals_allowed,
            order,
            data: allowed.data,
            budget: Some(&mut budget),
            stop,
            halt: None,
        };
        let ok = n.axiom(k).is_ok();
        let halted = n.halt;
        n.it.end_scope();
        if let Some(h) = halted {
            return Err(h);
        }
        if ok {
            if !super::dl::shape(k).horn {
                disjunctive += 1;
            }
            let out = n.out;
            if budget.is_bounded() {
                let out_bytes = out.bytes();
                // the pairs move into an empty list and otherwise grow it, which
                // is admitted before the copy
                if !out.dt_disjoint.is_empty()
                    && (!all.dt_disjoint.is_empty() || all.dt_disjoint.capacity() > 0)
                {
                    let old_cap = all.dt_disjoint.capacity();
                    let needed = all.dt_disjoint.len().saturating_add(out.dt_disjoint.len());
                    if needed > old_cap {
                        // the old list, counted with the budget, the new one and the
                        // incoming pairs are live together while the list moves
                        let next_cap = old_cap.saturating_mul(2).max(needed).max(4);
                        let new_bytes =
                            next_cap.saturating_mul(std::mem::size_of::<(Role, Role)>());
                        budget.check(it, out_bytes.saturating_add(new_bytes))?;
                    }
                }
                all_inner_bytes =
                    all_inner_bytes.saturating_add(out_bytes.saturating_sub(out.shallow()));
            }
            all.extend(out);
            if budget.is_bounded() {
                budget.set_accum(all.shallow().saturating_add(all_inner_bytes));
            }
            taken[i] = true;
        }
    }
    if disjunctive == 0 {
        return Ok(None);
    }
    // The Nom rule is needed when nominals, inverses and upper bounds meet. A rooted run
    // with counting has it for its at-most restrictions (roadmap item 1283), which cover
    // negative cardinalities too since rooted normalization translates them to at-most
    // restrictions; keep the defensive check on `all.lazy`.
    let nom_built = counting && super::dl_root::count::enabled();
    let needs_nom =
        rooted && all.inverse && ((!nom_built && !all.atmost.is_empty()) || !all.lazy.is_empty());
    let self_roles = if diagonals_allowed {
        active_self_roles(it, ax, &all, limit, stop)?
    } else {
        Vec::new()
    };
    let diagonals = diagonals_allowed
        && (!ax.reflexive.is_empty() || !all.reflexive.is_empty() || !self_roles.is_empty());
    if needs_nom && !diagonals {
        return Ok(None);
    }
    if rooted && diagonals {
        // With diagonal rules, the rooted run checks irreflexivity through them.
        // Other rooted runs check it through `DlAx::irreflexive`.
        all.irreflexive = std::mem::take(&mut irreflexive);
    }
    // the role box: the inclusions closed under inverses, with the chains
    let inv = super::horn::inverses(it);
    let mut role_subs: Vec<(Role, Role)> = ax.role_subs.clone();
    role_subs.extend(all.role_subs.iter().copied());
    let n = role_subs.len();
    for k in 0..n {
        let (r, s) = role_subs[k];
        if let (Some(&a), Some(&b)) = (inv.get(r as usize), inv.get(s as usize))
            && a != NO_ROLE
            && b != NO_ROLE
        {
            role_subs.push((a, b));
        }
    }
    role_subs.sort_unstable();
    role_subs.dedup();
    let mut chains = ax.chains.clone();
    chains.extend(all.chains.iter().cloned());
    let mut rb = RoleBox::new(it, &role_subs, &chains, limit, stop)?;
    drop(chains);
    // Number restrictions and role clashes require simple roles.
    let non_simple = all.atmost.iter().any(|&(_, _, r, _)| !rb.simple(r))
        || all.lazy.iter().any(|&(_, _, r, _, _)| !rb.simple(r))
        || all
            .rdis
            .iter()
            .any(|&(a, b)| !rb.simple(a) || !rb.simple(b))
        || all.irreflexive.iter().any(|&r| !rb.simple(r));
    if non_simple && !diagonals {
        return Ok(None);
    }
    // Without diagonal rules, a rooted run checks irreflexive loops through its
    // equality rules and loop simplification, which need simple roles.
    if !diagonals {
        for &r in &irreflexive {
            if stop() {
                return Err(Halt::Stopped);
            }
            if !rb.simple(r) {
                return Ok(None);
            }
        }
    }
    // Item 1450: the at-most rule counts the current element as its own neighbour
    // through a unary atom for each counted role and filler. In an unrooted run a loop
    // on a simple counted role needs a self restriction or reflexive subrole of that
    // role. A rooted equality can also make a loop, and with the diagonal rules a
    // collapsed edge becomes a diagonal atom, so a rooted run counts every role.
    let self_count = counting
        && diagonals_allowed
        && (diagonals || !all.irreflexive.is_empty())
        && (rooted || count_reaches_diagonal(&self_roles, ax, &all, &inv, &rb, stop)?);
    // Opening the ordinary uncounted tier for a diagonal must not trade away
    // counting axioms the Horn rules previously took.
    let preserve_horn = diagonals
        && !rooted
        && !counting
        && super::horn_share::unrooted_refuses(axioms, it, ax, stop)?;
    // The disjoint witness classes of an unrooted minimum assume that no holder is its
    // own neighbour, so such a run keeps the earlier fallback (item 1555).
    let colours = self_count && !rooted && all.witnesses;
    if needs_nom
        || non_simple
        || colours
        || preserve_horn
        || self_roles.iter().any(|&r| !rb.simple(r))
    {
        drop(all);
        drop(irreflexive);
        drop(rb);
        drop(taken);
        drop(self_roles);
        drop(role_subs);
        drop(inv);
        // An EL diagonal already blocked the old disjunctive route. Otherwise
        // retry that route and report exactly which extra axioms it leaves out.
        if !ax.reflexive.is_empty()
            || !active_self_roles(it, ax, &Out::default(), limit, stop)?.is_empty()
        {
            return Ok(None);
        }
        // the retry starts from nothing, and this pass's lists are gone
        budget.set_accum(0);
        return normalize_within(axioms, it, ax, limit, stop, allowed, relations, false);
    }
    let roles = it.roles.len() as Role;
    for r in 0..roles {
        if !rb.simple(r) && rb.auto(r, &mut Vec::new()).is_none() {
            return Ok(None);
        }
    }
    drop(self_roles);
    let diagonal_rules = diagonals_allowed && (diagonals || !all.irreflexive.is_empty());
    // the kept pairs of the data properties grow by the new ones, which is admitted
    // before the commit copies them
    if !ax.dt_disjoint.is_empty() && !all.dt_disjoint.is_empty() {
        let needed = ax.dt_disjoint.len().saturating_add(all.dt_disjoint.len());
        let old_cap = ax.dt_disjoint.capacity();
        if needed > old_cap {
            // `append` reserves as `reserve` does, at least twice the old capacity, and
            // the old list, counted with the axioms, stays live beside the new one
            let next_cap = old_cap.saturating_mul(2).max(needed);
            budget.check(
                it,
                next_cap.saturating_mul(std::mem::size_of::<(Role, Role)>()),
            )?;
        }
    }
    // the clauses read their atoms in place, so the axioms commit now
    ax.role_subs = role_subs;
    drop(std::mem::take(&mut all.role_subs));
    ax.chains.append(&mut all.chains);
    ax.subs.append(&mut all.subs);
    ax.reflexive.append(&mut all.reflexive);
    ax.disjoint.append(&mut all.disjoint);
    ax.ranges.append(&mut all.ranges);
    ax.dt_ranges.append(&mut all.dt_ranges);
    ax.functional.append(&mut all.functional);
    if ax.dt_disjoint.is_empty() {
        ax.dt_disjoint = std::mem::take(&mut all.dt_disjoint);
    } else {
        ax.dt_disjoint.append(&mut all.dt_disjoint);
    }
    // a domain of r is a range of r⁻, which the successors of r⁻ take at once
    let domains: Vec<(Role, Ex)> = ax
        .subs
        .iter()
        .filter_map(|&(a, c)| match it.nodes[a as usize] {
            Node::Exist(r, TOP) => Some((inv[r as usize], c)).filter(|&(i, _)| i != NO_ROLE),
            _ => None,
        })
        .collect();
    // a range of r holds of the predecessors of the links that run against r: ∃r⁻.⊤ ⊑ c.
    // With `order`, emit `⊤ ⊑ ∀r.c` directly so no negative `Node::Exist(r⁻, ⊤)` is
    // created while preserving the unit range/core path and non-simple unfolding
    // (item 896, R2).
    let mut back: Vec<(Ex, Ex)> = Vec::new();
    for &(r, c) in &ax.ranges {
        if order {
            if c != TOP {
                back.push((TOP, it.node(Node::Forall(r, c))));
            }
        } else if let Some(&i) = inv.get(r as usize)
            && i != NO_ROLE
        {
            back.push((it.node(Node::Exist(i, TOP)), c));
        }
    }
    let orig_ranges_len = ax.ranges.len();
    ax.ranges.extend(domains);
    ax.subs.extend(back);
    // a range of a role that a chain reaches holds along the chain's paths too
    let nonsimple_start = if order { orig_ranges_len } else { 0 };
    let nonsimple_ranges: Vec<(Role, Ex)> = ax.ranges[nonsimple_start..]
        .iter()
        .copied()
        .filter(|&(r, c)| c != TOP && !rb.simple(r))
        .collect();
    for (r, c) in nonsimple_ranges {
        let e = it.node(Node::Forall(r, c));
        ax.subs.push((TOP, e));
    }
    if order {
        shadow_negative(
            it,
            ax,
            &mut all.clauses,
            &mut all.atmost,
            &mut all.lazy,
            &inv,
            &rb,
            stop,
        )?;
    }
    let (blockers, spared, skip_weaken) = if order {
        number_order(it, ax, &all.least, &all.atmost, relations, stop)?
    } else {
        Default::default()
    };
    let seen = unfold(it, ax, &all.clauses, &all.lazy, &mut rb, allowed.automata);
    drop(rb);
    let self_counts = if diagonal_rules {
        DiagonalRules::add(it, ax, &all, &seen, &inv, self_count, limit, stop)?
    } else {
        Vec::new()
    };
    drop(seen);
    let mut dl = DlAx {
        clauses: all.clauses,
        atmost: all.atmost,
        rdis: all.rdis,
        // Without nominals, self restrictions or reflexive properties, tree
        // unravelling prevents loops on the simple roles. A rooted run with
        // diagonal rules checks irreflexivity through those rules instead.
        irreflexive: if rooted && !diagonals {
            irreflexive
        } else {
            Vec::new()
        },
        counting,
        ne: all.ne,
        lazy: all.lazy,
        low: all.low,
        order,
        blockers,
        skip_weaken,
        least: all
            .least
            .iter()
            .map(|l| (l.0, (!spared.contains(&l.0)).then_some(l.1)))
            .collect(),
        self_counts,
        ..DlAx::default()
    };
    // the hypothetical successor of each existential restriction
    let exists: Vec<Ex> = it
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| matches!(n, Node::Exist(..)))
        .map(|(e, _)| e as Ex)
        .collect();
    for e in exists {
        it.begin_scope(Scope::Hyp(e));
        let h = it.fresh_class();
        it.end_scope();
        dl.hyp.insert(e, h);
    }
    if rooted {
        dl.root = Some(it.fresh_class());
    }
    Ok(Some((taken, dl)))
}

/// Whether a conjunction contains an exact cardinality or a minimum cardinality `>= 2`
/// (including inside nested intersections, bounded to 4096 visited nodes).
fn has_guarded_card(cs: &std::collections::BTreeSet<ClassExpression>) -> bool {
    let mut stack: Vec<&ClassExpression> = cs.iter().collect();
    let mut steps = 0usize;
    while let Some(c) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            return false;
        }
        match c {
            ClassExpression::ObjectIntersectionOf(inner) => stack.extend(inner.iter()),
            ClassExpression::ObjectExactCardinality(..) => return true,
            ClassExpression::ObjectMinCardinality(n, ..) if *n >= 2 => return true,
            _ => {}
        }
    }
    false
}

/// Canonical conjunction over `it`, sorting and deduplicating conjuncts and folding `⊤`/`⊥`.
pub(super) fn conj_in(it: &mut Interner, mut es: Vec<Ex>) -> Ex {
    es.sort_unstable();
    es.dedup();
    es.retain(|&e| e != TOP);
    if es.contains(&BOTTOM) {
        return BOTTOM;
    }
    match es.len() {
        0 => TOP,
        1 => es[0],
        _ => {
            let mut acc = es[0];
            for &e in &es[1..] {
                acc = it.conj(acc, e);
            }
            acc
        }
    }
}

/// Committed one-way negative structural transformation for `order` runs (item 896, R2).
///
/// Replaces every negative existential restriction over a simple role (and every
/// existential inside an `atmost`/`lazy` qualifier, simple or non-simple, unifying item
/// 897's qualifier naming) by a canonical shadow name `N` with `g ⊑ ∀r⁻.N` (or `∃r.g ⊑ N`
/// if `r` lacks an inverse). Non-simple outer negative existentials still recurse into
/// their fillers and rebuild so inner simple existentials never reach `ix.exist_of`.
/// Compound conjunction qualifiers keep item 897's canonical bridge `(e, n)`.
#[allow(clippy::too_many_arguments)]
fn shadow_negative(
    it: &mut Interner,
    ax: &mut Axioms,
    clauses: &mut Vec<(Vec<Ex>, Vec<Ex>)>,
    atmost: &mut [(Ex, u32, Role, Ex)],
    lazy: &mut Vec<LazyAx>,
    inv: &[Role],
    rb: &RoleBox,
    stop: &dyn Fn() -> bool,
) -> Result<(), Halt> {
    struct Ctx<'a> {
        it: &'a mut Interner,
        inv: &'a [Role],
        rb: &'a RoleBox,
        stop: &'a dyn Fn() -> bool,
        steps: usize,
        shadow: FxHashMap<(Role, Ex), Ex>,
        conj_qual: FxHashMap<Ex, Ex>,
        memo_general: FxHashMap<Ex, Ex>,
        memo_qual: FxHashMap<Ex, Ex>,
        new_subs: Vec<(Ex, Ex)>,
    }

    impl Ctx<'_> {
        fn poll(&mut self, n: usize) -> Result<(), Halt> {
            self.steps += n;
            if self.steps >= 1 << 16 {
                self.steps = 0;
                if (self.stop)() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        }

        fn rewrite(&mut self, e: Ex, in_qual: bool) -> Result<Ex, Halt> {
            self.poll(1)?;
            let cached = if in_qual {
                self.memo_qual.get(&e).copied()
            } else {
                self.memo_general.get(&e).copied()
            };
            if let Some(res) = cached {
                return Ok(res);
            }
            let res = match self.it.nodes[e as usize] {
                Node::Conj(..) => {
                    let mut parts = Vec::new();
                    let mut todo = vec![e];
                    while let Some(x) = todo.pop() {
                        self.poll(1)?;
                        match self.it.nodes[x as usize] {
                            Node::Conj(a, b) => todo.extend([a, b]),
                            _ => parts.push(x),
                        }
                    }
                    let mut mapped = Vec::with_capacity(parts.len());
                    for p in parts {
                        mapped.push(self.rewrite(p, in_qual)?);
                    }
                    conj_in(self.it, mapped)
                }
                Node::Exist(r, f) => {
                    let g = self.rewrite(f, in_qual)?;
                    if g == BOTTOM {
                        BOTTOM
                    } else if in_qual || self.rb.simple(r) {
                        if let Some(&n) = self.shadow.get(&(r, g)) {
                            n
                        } else {
                            let n = self.it.fresh_class();
                            let i = self.inv.get(r as usize).copied().unwrap_or(NO_ROLE);
                            if i != NO_ROLE {
                                let all = self.it.node(Node::Forall(i, n));
                                self.new_subs.push((g, all));
                            } else {
                                let some = self.it.node(Node::Exist(r, g));
                                self.new_subs.push((some, n));
                            }
                            self.shadow.insert((r, g), n);
                            n
                        }
                    } else if g == f {
                        e
                    } else {
                        self.it.node(Node::Exist(r, g))
                    }
                }
                _ => e,
            };
            if in_qual {
                self.memo_qual.insert(e, res);
            } else {
                self.memo_general.insert(e, res);
            }
            Ok(res)
        }

        fn rewrite_qual(&mut self, b: Ex) -> Result<Ex, Halt> {
            let e = self.rewrite(b, true)?;
            if matches!(self.it.nodes[e as usize], Node::Conj(..)) {
                if let Some(&n) = self.conj_qual.get(&e) {
                    Ok(n)
                } else {
                    let n = self.it.fresh_class();
                    self.new_subs.push((e, n));
                    self.conj_qual.insert(e, n);
                    Ok(n)
                }
            } else {
                Ok(e)
            }
        }
    }

    // Drop any trivial identities before one-way LHS rewriting so `E ⊑ E` can never become
    // `N ⊑ E` (which would be unsound because `N` only satisfies `E ⊑ N`).
    ax.subs.retain(|&(a, c)| a != c);
    clauses.retain(|(b, h)| !h.iter().any(|x| b.contains(x)));

    let mut ctx = Ctx {
        it,
        inv,
        rb,
        stop,
        steps: 0,
        shadow: FxHashMap::default(),
        conj_qual: FxHashMap::default(),
        memo_general: FxHashMap::default(),
        memo_qual: FxHashMap::default(),
        new_subs: Vec::new(),
    };

    for (a, _) in &mut ax.subs {
        *a = ctx.rewrite(*a, false)?;
    }
    let mut keep_disj = Vec::with_capacity(ax.disjoint.len());
    for mut set in std::mem::take(&mut ax.disjoint) {
        let mut changed = false;
        for e in &mut set {
            let r = ctx.rewrite(*e, false)?;
            if r != *e {
                *e = r;
                changed = true;
            }
        }
        if changed {
            set.sort_unstable();
            let mut last_empty = None;
            for w in set.windows(2) {
                if w[0] == w[1] && w[0] != BOTTOM && last_empty != Some(w[0]) {
                    ctx.new_subs.push((w[0], BOTTOM));
                    last_empty = Some(w[0]);
                }
            }
            set.dedup();
            set.retain(|&e| e != BOTTOM);
        }
        if set.len() >= 2 {
            keep_disj.push(set);
        }
    }
    ax.disjoint = keep_disj;

    let mut keep_clauses = Vec::with_capacity(clauses.len());
    for (mut body, head) in std::mem::take(clauses) {
        let mut changed = false;
        for e in &mut body {
            let r = ctx.rewrite(*e, false)?;
            if r != *e {
                *e = r;
                changed = true;
            }
        }
        if changed {
            if body.contains(&BOTTOM) {
                continue;
            }
            body.retain(|&e| e != TOP);
            body.sort_unstable();
            body.dedup();
        }
        keep_clauses.push((body, head));
    }
    *clauses = keep_clauses;

    for (_, _, _, b) in atmost.iter_mut() {
        *b = ctx.rewrite_qual(*b)?;
    }
    let mut keep_lazy = Vec::with_capacity(lazy.len());
    for (mut guard, k, r, mut b, head) in std::mem::take(lazy) {
        if let Some(g) = guard {
            let rg = ctx.rewrite(g, false)?;
            if rg == BOTTOM {
                continue;
            }
            guard = (rg != TOP).then_some(rg);
        }
        b = ctx.rewrite_qual(b)?;
        if b == BOTTOM {
            continue;
        }
        keep_lazy.push((guard, k, r, b, head));
    }
    *lazy = keep_lazy;
    ax.subs.extend(ctx.new_subs);
    Ok(())
}

/// The most told inclusions, disjointness sets and blockers that [`number_order`] adds.
/// Each is a consequence of the ontology that the run can do without, so past the bound
/// the rest are left out. The sorts and the cycle check that follow are linear in the
/// minimums and in this bound, up to a logarithm, and do not poll the stop.
const ORDER_RELATIONS: usize = 1 << 20;

/// The order of entailment between the number restrictions of a run that counts without
/// the root (F24, "The order between number restrictions"). `≥m r.F` entails `≥n s.G`
/// when `m ≥ n`, `r ⊑ s` and `F ⊑ G`, and it contradicts `≤k s.G` when `m > k`. The
/// inclusions are the told ones, closed under reflexivity and transitivity, with the
/// operands of an intersection and `owl:Thing` above every filler, so each relation is a
/// consequence of the ontology and entailment is a preorder.
///
/// The minimums with one bound, role and filler are equivalent, and the one with the
/// least name stands for them: each of the others is told equivalent to it and has it as
/// its only blocker. Between the representatives, the stronger minimum gets the weaker one
/// as a told subsumer, and the answer lists for each name those that entail it, with two
/// that entail each other ordered by name, so that the blockers lie within a strict order
/// and have no cycle. A minimum and a maximum that it contradicts are a disjointness set.
///
/// The told inclusions, blockers and disjointness sets together number at most `bound`.
/// Each is a consequence of the ontology that the run can do without, and a minimum
/// without a blocker makes its witnesses, so the rest are left out. A minimum that is told
/// equivalent to its representative gets both inclusions and the blocker together or
/// none of them.
///
/// A name that is told below one of its blockers, as a name is below its representative
/// and the larger of two equivalent representatives below the smaller, loses its
/// inclusion into its own witnesses: wherever it holds, under a clause or as a unit, the
/// blocker holds and has witnesses, or a blocker of its own. The second answer lists
/// these names.
#[allow(clippy::type_complexity)]
fn number_order(
    it: &Interner,
    ax: &mut Axioms,
    least: &[(Ex, Ex, u32, Role, Ex)],
    atmost: &[(Ex, u32, Role, Ex)],
    bound: usize,
    stop: &dyn Fn() -> bool,
) -> Result<
    (
        FxHashMap<Ex, Vec<Ex>>,
        FxHashSet<Ex>,
        FxHashMap<Ex, Vec<Ex>>,
    ),
    Halt,
> {
    let mut out: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    if least.is_empty() {
        return Ok((out, FxHashSet::default(), FxHashMap::default()));
    }
    let mut steps = 0usize;
    let mut poll = |n: usize| -> Result<(), Halt> {
        steps += n;
        if steps >= 1 << 16 {
            steps = 0;
            if stop() {
                return Err(Halt::Stopped);
            }
        }
        Ok(())
    };
    // the told superroles of the minimums' roles and the told subsumers of their fillers,
    // certified strictly from the explicitly retained base theory (excluding outgoing
    // edges of minimum names, such as optional witness inclusions `G ⊑ W`), sorted
    let least_names: FxHashSet<Ex> = least.iter().map(|l| l.0).collect();
    let own_witness: FxHashSet<(Ex, Ex)> = least.iter().map(|l| (l.0, l.1)).collect();
    let mut role_edges: FxHashMap<Role, Vec<Role>> = FxHashMap::default();
    for &(x, y) in &ax.role_subs {
        role_edges.entry(x).or_default().push(y);
    }
    let mut told: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    let mut orig_least_subs: FxHashSet<(Ex, Ex)> = FxHashSet::default();
    let mut neg_least: FxHashSet<Ex> = FxHashSet::default();
    for &(a, b) in &ax.subs {
        if least_names.contains(&a) {
            if least_names.contains(&b) {
                orig_least_subs.insert((a, b));
            }
            if !own_witness.contains(&(a, b)) {
                neg_least.insert(a);
            }
            continue;
        }
        told.entry(a).or_default().push(b);
    }
    for set in &ax.disjoint {
        for &e in set {
            if least_names.contains(&e) {
                neg_least.insert(e);
            }
        }
    }
    let mut role_up: FxHashMap<Role, Vec<Role>> = FxHashMap::default();
    let mut up: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    for &(_, _, _, r, f) in least {
        if let std::collections::hash_map::Entry::Vacant(slot) = role_up.entry(r) {
            let mut seen: FxHashSet<Role> = std::iter::once(r).collect();
            let mut todo = vec![r];
            while let Some(a) = todo.pop() {
                for &y in role_edges.get(&a).map_or(&[][..], |v| v.as_slice()) {
                    if seen.insert(y) {
                        todo.push(y);
                    }
                }
                poll(1)?;
            }
            let mut v: Vec<Role> = seen.into_iter().collect();
            v.sort_unstable();
            slot.insert(v);
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = up.entry(f) {
            // `owl:Thing` is above every filler, and so is what the ontology tells of it
            let mut seen: FxHashSet<Ex> = [f, TOP].into_iter().collect();
            let mut todo: Vec<Ex> = seen.iter().copied().collect();
            while let Some(a) = todo.pop() {
                if let Node::Conj(x, y) = it.nodes[a as usize] {
                    for z in [x, y] {
                        if seen.insert(z) {
                            todo.push(z);
                        }
                    }
                }
                for &b in told.get(&a).map_or(&[][..], |v| v.as_slice()) {
                    if seen.insert(b) {
                        todo.push(b);
                    }
                }
                poll(1)?;
            }
            let mut v: Vec<Ex> = seen.into_iter().collect();
            v.sort_unstable();
            slot.insert(v);
        }
    }
    // the representatives by role and filler, with their bounds, and the names each
    // stands for; the maximums by role and filler
    let mut hs: Vec<(Role, Ex, u32, Ex)> = least.iter().map(|l| (l.3, l.4, l.2, l.0)).collect();
    hs.sort_unstable();
    hs.dedup();
    let mut mins: FxHashMap<(Role, Ex), Vec<(u32, Ex)>> = FxHashMap::default();
    let mut stands: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    let mut reps: Vec<(Role, Ex, u32, Ex)> = Vec::new();
    let mut subs: Vec<(Ex, Ex)> = Vec::new();
    let mut mandatory: FxHashSet<(Ex, Ex)> = FxHashSet::default();
    let mut optional: Vec<(Ex, Ex)> = Vec::new();
    let mut relations = 0usize;
    let mut truncated = false;
    for &(r, f, n, g) in &hs {
        poll(1)?;
        match reps.last() {
            Some(&(r0, f0, n0, g0)) if (r0, f0, n0) == (r, f, n) => {
                if relations + 3 <= bound {
                    relations += 3;
                    subs.push((g, g0));
                    mandatory.insert((g, g0));
                    subs.push((g0, g));
                    optional.push((g0, g));
                    out.insert(g, vec![g0]);
                    stands.entry(g0).or_default().push(g);
                } else {
                    truncated = true;
                }
            }
            _ => {
                reps.push((r, f, n, g));
                mins.entry((r, f)).or_default().push((n, g));
            }
        }
    }
    let mut maxs: FxHashMap<(Role, Ex), Vec<(u32, Ex)>> = FxHashMap::default();
    for &(m, k, s, b) in atmost {
        maxs.entry((s, b)).or_default().push((k, m));
    }
    let entails = |a: &(Role, Ex, u32, Ex), b: &(Role, Ex, u32, Ex)| {
        a.2 >= b.2
            && role_up[&a.0].binary_search(&b.0).is_ok()
            && up[&a.1].binary_search(&b.1).is_ok()
    };
    let mut clash: Vec<Vec<Ex>> = Vec::new();
    'reps: for a in &reps {
        for &s in &role_up[&a.0] {
            for &g in &up[&a.1] {
                poll(1)?;
                for &(n, b) in mins.get(&(s, g)).map_or(&[][..], |v| v.as_slice()) {
                    poll(1)?;
                    if b == a.3 || a.2 < n {
                        continue;
                    }
                    let blocks = !entails(&(s, g, n, b), a) || a.3 < b;
                    if relations + 1 + usize::from(blocks) > bound {
                        truncated = true;
                        break 'reps;
                    }
                    relations += 1;
                    subs.push((a.3, b));
                    if blocks {
                        relations += 1;
                        out.entry(b).or_default().push(a.3);
                        optional.push((a.3, b));
                    } else {
                        mandatory.insert((a.3, b));
                    }
                }
                for &(k, m) in maxs.get(&(s, g)).map_or(&[][..], |v| v.as_slice()) {
                    poll(1)?;
                    if a.2 <= k {
                        continue;
                    }
                    for &h in std::iter::once(&a.3)
                        .chain(stands.get(&a.3).map_or(&[][..], |v| v.as_slice()))
                    {
                        if relations >= bound {
                            truncated = true;
                            break 'reps;
                        }
                        relations += 1;
                        let mut set = vec![m, h];
                        set.sort_unstable();
                        clash.push(set);
                    }
                }
            }
        }
    }
    for v in out.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    // entailment is a preorder, so the blockers, which follow strict entailment and
    // otherwise the names, have no cycle; a cycle would leave a minimum without
    // witnesses, so the run blocks nothing if one shows
    if !acyclic(&out) {
        debug_assert!(
            false,
            "the blockers of the number restrictions have a cycle"
        );
        out.clear();
        truncated = true;
    }
    // the names told below a blocker, and their inclusions into their own witnesses
    let told_gen: FxHashSet<(Ex, Ex)> = subs.iter().copied().collect();
    let spared: FxHashSet<Ex> = out
        .iter()
        .filter(|(g, hs)| hs.iter().any(|&h| told_gen.contains(&(**g, h))))
        .map(|(&g, _)| g)
        .collect();
    if !spared.is_empty() {
        let own: FxHashSet<(Ex, Ex)> = least
            .iter()
            .filter(|l| spared.contains(&l.0))
            .map(|l| (l.0, l.1))
            .collect();
        ax.subs.retain(|p| !own.contains(p));
    }
    // R1b: when no eligible bundle was omitted and every spared name keeps a mandatory
    // witness route to a blocker, optional generated weakening pairs need not fire on
    // non-unit premises (units still fire every pair in `ax.subs`).
    let mut skip_weaken: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
    if !truncated
        && spared.iter().all(|g| {
            out.get(g)
                .is_some_and(|hs| hs.iter().any(|&h| mandatory.contains(&(*g, h))))
        })
    {
        for &(x, y) in &optional {
            if !orig_least_subs.contains(&(x, y))
                && !mandatory.contains(&(x, y))
                && !neg_least.contains(&y)
            {
                skip_weaken.entry(x).or_default().push(y);
            }
        }
        for v in skip_weaken.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
    }
    ax.subs.extend(subs);
    clash.sort_unstable();
    clash.dedup();
    ax.disjoint.extend(clash);
    Ok((out, spared, skip_weaken))
}

/// Whether the relation from each key to its values has no cycle.
fn acyclic(edges: &FxHashMap<Ex, Vec<Ex>>) -> bool {
    // 1 while a node is on the path, 2 once its descendants are done
    let mut state: FxHashMap<Ex, u8> = FxHashMap::default();
    for &start in edges.keys() {
        if state.contains_key(&start) {
            continue;
        }
        state.insert(start, 1);
        let mut path: Vec<(Ex, usize)> = vec![(start, 0)];
        while let Some(&mut (e, ref mut at)) = path.last_mut() {
            let next = edges.get(&e).and_then(|v| v.get(*at)).copied();
            *at += 1;
            match next {
                None => {
                    state.insert(e, 2);
                    path.pop();
                }
                Some(b) => match state.get(&b) {
                    Some(1) => return false,
                    Some(_) => {}
                    None => {
                        state.insert(b, 1);
                        path.push((b, 0));
                    }
                },
            }
        }
    }
    true
}

/// The universals on roles that are not simple, unfolded by the roles' automata: those that
/// occur positively, and those that the negative existential restrictions over such a role
/// stand for, `∃s.F ⊑ e` being `F ⊑ ∀s⁻.e`. Each state of an automaton without
/// ε-transitions is a fresh class: `B ⊑ X_start`, `X_p ⊑ ∀l.X_q` for each transition and
/// `X_final ⊑ C`. The universal itself stays, which is sound on the direct links.
///
/// At `level` 1 and above the automaton first merges the states that accept the same words
/// by the same transitions, and at 2 it also drops a transition by `l` beside one by a
/// superrole of `l` from the same state into the same state (roadmap item 712). The rules
/// apply a universal on a role to every link and backward link under it, so a state stands
/// for the same universal after either reduction (F24, "The disjunctive rules").
fn unfold(
    it: &mut Interner,
    ax: &mut Axioms,
    clauses: &[(Vec<Ex>, Vec<Ex>)],
    lazy: &[LazyAx],
    rb: &mut RoleBox,
    level: u8,
) -> FxHashSet<(Ex, bool)> {
    let inv = super::horn::inverses(it);
    // the expressions in positive and in negative positions
    let mut pos: Vec<Ex> = ax.subs.iter().map(|&(_, c)| c).collect();
    let mut neg: Vec<Ex> = ax.subs.iter().map(|&(a, _)| a).collect();
    neg.extend(ax.disjoint.iter().flatten().copied());
    for (b, h) in clauses {
        neg.extend(b.iter().copied());
        pos.extend(h.iter().copied());
    }
    for (guard, _, _, _, head) in lazy {
        if let Some(g) = *guard {
            neg.push(g);
        }
        pos.extend(head.iter().copied());
    }
    let mut seen: FxHashSet<(Ex, bool)> = FxHashSet::default();
    let mut todo: Vec<(Ex, bool)> = pos.into_iter().map(|e| (e, true)).collect();
    todo.extend(neg.into_iter().map(|e| (e, false)));
    // (holder, role, filler) of each universal to unfold
    let mut unfolds: Vec<(Ex, Role, Ex)> = Vec::new();
    while let Some((e, p)) = todo.pop() {
        if !seen.insert((e, p)) {
            continue;
        }
        match it.nodes[e as usize] {
            Node::Conj(a, b) => {
                todo.push((a, p));
                todo.push((b, p));
            }
            Node::Exist(r, f) => {
                todo.push((f, p));
                if !p
                    && let Some(&i) = inv.get(r as usize)
                    && i != NO_ROLE
                    && !rb.simple(i)
                {
                    unfolds.push((f, i, e));
                }
            }
            Node::Forall(r, f) => {
                todo.push((f, p));
                if p && !rb.simple(r) {
                    unfolds.push((e, r, f));
                }
            }
            _ => {}
        }
    }
    unfolds.sort_unstable();
    unfolds.dedup();
    let mut autos: FxHashMap<Role, super::horn::EpsFree> = FxHashMap::default();
    // one bound for every automaton, since it reads the whole role hierarchy
    let cost = if level > 0 && !unfolds.is_empty() {
        rb.sub_cost()
    } else {
        0
    };
    for (holder, r, f) in unfolds {
        let Some(nfa) = rb.auto(r, &mut Vec::new()) else {
            continue;
        };
        let a = autos.entry(r).or_insert_with(|| {
            let mut a = nfa.eps_free();
            if level > 0 {
                a.reduce(level > 1, &|x, y| rb.sub(x, y), cost);
            }
            a
        });
        // a universal's holder is the universal, and a negative existential
        // restriction's is its filler, so the restriction names the scope
        let key = match it.nodes[holder as usize] {
            Node::Forall(t, c) if t == r && c == f => holder,
            _ => f,
        };
        it.begin_scope(Scope::DlUnfold(key));
        let states: Vec<Ex> = (0..a.states).map(|_| it.fresh_class()).collect();
        it.end_scope();
        ax.subs.push((holder, states[a.start as usize]));
        for (s, &x) in states.iter().enumerate() {
            if a.finals[s] {
                ax.subs.push((x, f));
            }
        }
        for &(p, l, q) in &a.trans {
            let x = it.node(Node::Forall(l, states[q as usize]));
            ax.subs.push((states[p as usize], x));
        }
    }
    seen
}

/// Consider only occurrences in the axioms taken in this run. The kept interner also
/// holds diagonal atoms introduced by previous runs for use in their lowered rules.
fn active_self_roles(
    it: &Interner,
    ax: &Axioms,
    out: &Out,
    limit: Option<usize>,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Role>, Halt> {
    let mut count = 0usize;
    for (i, node) in it.nodes.iter().enumerate() {
        if i.is_multiple_of(256) && stop() {
            return Err(Halt::Stopped);
        }
        count += usize::from(matches!(node, Node::SelfLoop(_)));
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    if let Some(limit) = limit {
        let mut reads = 0usize;
        let mut tick = |n: usize| {
            reads += n;
            if reads.is_multiple_of(256) && stop() {
                Err(Halt::Stopped)
            } else {
                Ok(())
            }
        };
        let used = it
            .core_bytes()
            .saturating_add(it.dt_run_static_bytes())
            .saturating_add(it.dt_run_memo_bytes())
            .saturating_add(ax.bytes_poll(&mut tick)?)
            .saturating_add(out.bytes_poll(&mut tick)?)
            .saturating_add(it.nodes.len())
            .saturating_add(count.saturating_mul(std::mem::size_of::<Role>()));
        if used > limit {
            return Err(Halt::Memory(used));
        }
    }
    let mut seen = vec![false; it.nodes.len()];
    // Conjunction children have earlier IDs. Walking marked nodes in reverse order
    // visits each active node once and requires no stack even for wide conjunctions.
    let roots = ax
        .subs
        .iter()
        .chain(&out.subs)
        .flat_map(|&(a, b)| [a, b])
        .chain(ax.disjoint.iter().chain(&out.disjoint).flatten().copied())
        .chain(ax.ranges.iter().chain(&out.ranges).map(|&(_, e)| e))
        .chain(
            out.clauses
                .iter()
                .flat_map(|(b, h)| b.iter().chain(h).copied()),
        )
        .chain(out.atmost.iter().map(|&(_, _, _, e)| e))
        .chain(out.lazy.iter().flat_map(|(guard, _, _, qualifier, head)| {
            guard
                .iter()
                .chain(std::iter::once(qualifier))
                .chain(head)
                .copied()
        }));
    for (i, root) in roots.enumerate() {
        if i.is_multiple_of(256) && stop() {
            return Err(Halt::Stopped);
        }
        seen[root as usize] = true;
    }
    let mut roles = Vec::with_capacity(count);
    for (e, node) in it.nodes.iter().enumerate().rev() {
        if e.is_multiple_of(256) && stop() {
            return Err(Halt::Stopped);
        }
        if !seen[e] {
            continue;
        }
        match *node {
            Node::SelfLoop(r) => roles.push(r),
            Node::Conj(a, b) => {
                seen[a as usize] = true;
                seen[b as usize] = true;
            }
            Node::Exist(_, f) | Node::Forall(_, f) => seen[f as usize] = true,
            _ => {}
        }
    }
    Ok(roles)
}

/// Whether a counted simple role can have a diagonal in the unrooted unravelling.
fn count_reaches_diagonal(
    self_roles: &[Role],
    ax: &Axioms,
    out: &Out,
    inv: &[Role],
    rb: &RoleBox,
    stop: &dyn Fn() -> bool,
) -> Result<bool, Halt> {
    if out.atmost.is_empty() && out.lazy.is_empty() {
        return Ok(false);
    }
    let mut reads = 0usize;
    let mut tick = || {
        reads += 1;
        if reads.is_multiple_of(256) && stop() {
            Err(Halt::Stopped)
        } else {
            Ok(())
        }
    };
    let mut reached = |r: Role| {
        let i = inv[r as usize];
        for s in out
            .atmost
            .iter()
            .map(|&(_, _, r, _)| r)
            .chain(out.lazy.iter().map(|&(_, _, r, _, _)| r))
        {
            tick()?;
            if rb.sub(r, s) || (i != NO_ROLE && rb.sub(i, s)) {
                return Ok(true);
            }
        }
        Ok(false)
    };
    for &r in ax.reflexive.iter().chain(&out.reflexive).chain(self_roles) {
        if reached(r)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Lower the instances of the role rules in which both endpoints are the same.
/// These are ordinary unary Horn clauses, used at a context's x and at its constants.
struct DiagonalRules<'a> {
    it: &'a mut Interner,
    subs: &'a mut Vec<(Ex, Ex)>,
    inv: &'a [Role],
    limit: Option<usize>,
    baseline: usize,
    /// the bytes of the working buffers that are live beside the growth a check admits
    held: usize,
}

impl DiagonalRules<'_> {
    /// Adds the diagonal rules, and with `self_count` returns the atoms of
    /// [`DlAx::self_counts`] for the counted roles and fillers of `out`.
    #[allow(clippy::too_many_arguments)]
    fn add(
        it: &mut Interner,
        ax: &mut Axioms,
        out: &Out,
        seen: &FxHashSet<(Ex, bool)>,
        inv: &[Role],
        self_count: bool,
        limit: Option<usize>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<(Role, Ex, Ex)>, Halt> {
        let mut reads = 0usize;
        let mut tick = |n: usize| {
            reads += n;
            if reads >= 256 {
                reads = 0;
                if stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        let baseline = if limit.is_some() {
            ax.bytes_poll(&mut tick)?
                .saturating_sub(ax.subs.capacity() * 8)
                .saturating_add(out.bytes_poll(&mut tick)?)
                .saturating_add(super::dl_clause::hash_table_bytes(
                    seen.capacity(),
                    std::mem::size_of::<(Ex, bool)>(),
                ))
                .saturating_add(it.dt_run_static_bytes())
        } else {
            0
        };
        let mut rules = DiagonalRules {
            it,
            subs: &mut ax.subs,
            inv,
            limit,
            baseline,
            held: 0,
        };
        let nodes = rules.it.nodes.len();
        let subs = rules.subs.len();
        for r in 0..rules.it.roles.len() as Role {
            tick(1)?;
            if matches!(rules.it.roles[r as usize], RoleName::Object(_)) {
                let d = rules.diagonal(r)?;
                // Register the atom even when the role occurs only in a binary premise.
                // Index::build discards this tautology after recording the occurrence.
                rules.include(d, d)?;
            }
        }
        for &(a, b) in &ax.role_subs {
            tick(1)?;
            let a = rules.diagonal(a)?;
            let b = rules.diagonal(b)?;
            if a != b {
                rules.include(a, b)?;
            }
        }
        for &r in &ax.reflexive {
            tick(1)?;
            let d = rules.diagonal(r)?;
            rules.include(TOP, d)?;
        }
        for &r in &out.irreflexive {
            tick(1)?;
            let d = rules.diagonal(r)?;
            rules.include(d, BOTTOM)?;
        }
        for &(a, b) in &out.rdis {
            tick(1)?;
            let a = rules.diagonal(a)?;
            let b = rules.diagonal(b)?;
            let both = rules.both(a, b)?;
            rules.include(both, BOTTOM)?;
        }
        for e in 0..nodes as Ex {
            tick(1)?;
            let (r, holder, head) = match rules.it.nodes[e as usize] {
                Node::Exist(r, f) if seen.contains(&(e, false)) => (r, f, e),
                Node::Forall(r, f) if seen.contains(&(e, true)) => (r, e, f),
                _ => continue,
            };
            rules.at_same_element(r, holder, head)?;
        }
        // Unfolding adds transition universals after its position scan.
        for i in 0..subs {
            tick(1)?;
            let (_, e) = rules.subs[i];
            if let Node::Forall(r, filler) = rules.it.nodes[e as usize]
                && !seen.contains(&(e, true))
            {
                rules.at_same_element(r, e, filler)?;
            }
        }
        // The current element is its own S_B-neighbour when S(x, x) and B(x) hold. The
        // conjunction is registered as a negative occurrence, so the rules derive it.
        let mut counts: Vec<(Role, Ex, Ex)> = Vec::new();
        if self_count {
            // The pairs are deduplicated in their order of appearance by a table, so that
            // every row read is polled, and the table and the result live through every
            // later check.
            let n = out.atmost.len().saturating_add(out.lazy.len());
            let entry = std::mem::size_of::<(Role, Ex)>();
            let table = super::dl_clause::hash_table_grow_bound(0, 0, n, entry);
            let result = n.checked_mul(std::mem::size_of::<(Role, Ex, Ex)>());
            rules.check(table.zip(result).and_then(|(t, r)| t.checked_add(r)))?;
            let mut seen_pairs: FxHashSet<(Role, Ex)> =
                FxHashSet::with_capacity_and_hasher(n, Default::default());
            counts.reserve_exact(n);
            rules.held = super::dl_clause::hash_table_bytes(seen_pairs.capacity(), entry)
                .saturating_add(counts.capacity() * std::mem::size_of::<(Role, Ex, Ex)>());
            rules.check(Some(0))?;
            let rows = out
                .atmost
                .iter()
                .map(|&(_, _, s, b)| (s, b))
                .chain(out.lazy.iter().map(|&(_, _, s, b, _)| (s, b)));
            for (s, b) in rows {
                tick(1)?;
                if !seen_pairs.insert((s, b)) {
                    continue;
                }
                let d = rules.diagonal(s)?;
                let atom = rules.both(d, b)?;
                if atom != d {
                    rules.include(atom, atom)?;
                }
                debug_assert!(counts.len() < counts.capacity());
                counts.push((s, b, atom));
            }
        }
        Ok(counts)
    }

    fn at_same_element(&mut self, r: Role, holder: Ex, head: Ex) -> Result<(), Halt> {
        let d = self.diagonal(r)?;
        let both = self.both(d, holder)?;
        self.include(both, head)
    }

    fn check(&self, extra: Option<usize>) -> Result<(), Halt> {
        let Some(limit) = self.limit else {
            return Ok(());
        };
        let used = self
            .baseline
            .saturating_add(self.it.core_bytes())
            .saturating_add(self.it.dt_run_memo_bytes())
            .saturating_add(self.subs.capacity() * 8)
            .saturating_add(self.held)
            .saturating_add(extra.unwrap_or(usize::MAX));
        if used > limit {
            return Err(Halt::Memory(used));
        }
        Ok(())
    }

    fn node(&mut self, node: Node) -> Result<Ex, Halt> {
        if self.limit.is_some() {
            self.check(self.it.generic_node_growth(&node))?;
        }
        Ok(self.it.node(node))
    }

    fn diagonal(&mut self, r: Role) -> Result<Ex, Halt> {
        let r = if matches!(self.it.roles[r as usize], RoleName::Inverse(_)) {
            self.inv[r as usize]
        } else {
            r
        };
        self.node(Node::SelfLoop(r))
    }

    fn both(&mut self, a: Ex, b: Ex) -> Result<Ex, Halt> {
        if b == TOP || a == b {
            return Ok(a);
        }
        self.node(Node::Conj(a.min(b), a.max(b)))
    }

    fn include(&mut self, a: Ex, b: Ex) -> Result<(), Halt> {
        self.check(super::dl_clause::vec_grow_bound(self.subs))?;
        self.subs.push((a, b));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> ClassExpression {
        ClassExpression::Class(Class::new(format!("http://ex.org/{s}")))
    }

    fn run(axioms: &[AxiomKind]) -> Option<(Vec<bool>, DlAx, Axioms, Interner)> {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let allowed = Allowed {
            counting: true,
            ..Allowed::default()
        };
        normalize(&refs, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .map(|(t, d)| (t, d, ax, it))
    }

    fn run_rooted(axioms: &[AxiomKind]) -> Option<(Vec<bool>, DlAx, Axioms, Interner)> {
        run_rooted_counting(axioms, true)
    }

    fn run_rooted_counting(
        axioms: &[AxiomKind],
        counting: bool,
    ) -> Option<(Vec<bool>, DlAx, Axioms, Interner)> {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let refs: Vec<&AxiomKind> = axioms.iter().collect();
        let allowed = Allowed {
            counting,
            rooted: true,
            order: false,
            ..Allowed::default()
        };
        normalize(&refs, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .map(|(t, d)| (t, d, ax, it))
    }

    fn ind(s: &str) -> Individual {
        Individual::Named(NamedIndividual::new(format!("http://ex.org/{s}")))
    }

    fn one_of(is: &[&str]) -> ClassExpression {
        ClassExpression::ObjectOneOf(is.iter().map(|i| ind(i)).collect())
    }

    fn role(s: &str) -> ObjectPropertyExpression {
        ObjectPropertyExpression::Property(ObjectProperty::new(format!("http://ex.org/{s}")))
    }

    /// `A ⊑ B ⊔ C`, so that the normalization has a disjunctive axiom to take.
    fn union() -> AxiomKind {
        AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([c("B"), c("C")])),
        )
    }

    fn nominal(it: &Interner, e: Ex) -> bool {
        matches!(it.nodes[e as usize], Node::Nominal(_))
    }

    /// The normalization of a run that counts without the root, with the order between
    /// its number restrictions or without it, from functional-style axioms over the prefix
    /// `http://ex.org/`. A maximum over a role of its own makes the run count, which
    /// minimums in positive positions alone do not, and a union makes it disjunctive.
    fn run_order(body: &str, order: bool) -> (DlAx, Axioms, Interner) {
        let (taken, d, ax, it) = run_order_within(body, order, ORDER_RELATIONS);
        assert!(taken.iter().all(|&t| t));
        (d, ax, it)
    }

    /// As [`run_order`], with the most relations that the order adds and the axioms taken.
    fn run_order_within(
        body: &str,
        order: bool,
        relations: usize,
    ) -> (Vec<bool>, DlAx, Axioms, Interner) {
        let doc = crate::ofn_read::parse(&format!(
            "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\n\
             Ontology(\n{body}\nSubClassOf(:Z ObjectUnionOf(:Z1 :Z2))\n\
             SubClassOf(:Z ObjectMaxCardinality(5 :zq))\n)"
        ))
        .unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let allowed = Allowed {
            counting: true,
            rooted: false,
            order,
            ..Allowed::default()
        };
        let (taken, d) = normalize_within(
            &kinds,
            &mut it,
            &mut ax,
            None,
            &|| false,
            allowed,
            relations,
            true,
        )
        .unwrap()
        .unwrap();
        (taken, d, ax, it)
    }

    /// The name of the minimum that `class` is told to be below.
    fn least_of(d: &DlAx, ax: &Axioms, it: &mut Interner, class: &str) -> Ex {
        let x = it.class(&Class::new(format!("http://ex.org/{class}")));
        ax.subs
            .iter()
            .find(|&&(a, b)| a == x && d.least.iter().any(|&(g, _)| g == b))
            .map(|&(_, b)| b)
            .unwrap()
    }

    #[test]
    fn without_the_order_a_minimum_has_no_name() {
        let body = "SubClassOf(:A ObjectMinCardinality(3 :r :F))
                    SubClassOf(:B ObjectMinCardinality(2 :r :F))
                    SubClassOf(:C ObjectMaxCardinality(1 :r :F))";
        let (d, _, _) = run_order(body, false);
        assert!(!d.order && d.least.is_empty() && d.blockers.is_empty());
        let (d, _, _) = run_order(body, true);
        assert!(d.order);
        assert_eq!(d.least.len(), 2);
    }

    #[test]
    fn a_larger_minimum_blocks_a_smaller_one_and_contradicts_a_maximum_below_it() {
        let (d, ax, mut it) = run_order(
            "SubClassOf(:F :G) SubObjectPropertyOf(:r :s)
             SubClassOf(:A ObjectMinCardinality(3 :r :F))
             SubClassOf(:B ObjectMinCardinality(2 :s :G))
             SubClassOf(:C ObjectMaxCardinality(2 :s :G))
             SubClassOf(:D ObjectMaxCardinality(3 :s :G))",
            true,
        );
        let (a, b) = (
            least_of(&d, &ax, &mut it, "A"),
            least_of(&d, &ax, &mut it, "B"),
        );
        assert_eq!(d.blockers.get(&b), Some(&vec![a]));
        assert!(!d.blockers.contains_key(&a));
        assert!(ax.subs.contains(&(a, b)) && !ax.subs.contains(&(b, a)));
        // the maximum of two contradicts the minimum of three, and the maximum of three
        // contradicts neither
        let holders: Vec<Ex> = d.atmost.iter().map(|m| m.0).collect();
        let clashes: Vec<&Vec<Ex>> = ax
            .disjoint
            .iter()
            .filter(|set| set.len() == 2 && set.iter().any(|e| holders.contains(e)))
            .collect();
        assert_eq!(clashes.len(), 1);
        assert!(clashes[0].contains(&a) && clashes[0].contains(&d.atmost[0].0));
    }

    #[test]
    fn minimums_of_one_strength_have_one_representative() {
        let (d, ax, mut it) = run_order(
            "SubClassOf(:A ObjectMinCardinality(3 :r :F))
             SubClassOf(:B ObjectMinCardinality(3 :r :F))
             SubClassOf(:C ObjectMinCardinality(3 :r :F))
             SubClassOf(:D ObjectMinCardinality(2 :r :F))",
            true,
        );
        let names: Vec<Ex> = ["A", "B", "C"]
            .iter()
            .map(|n| least_of(&d, &ax, &mut it, n))
            .collect();
        let weaker = least_of(&d, &ax, &mut it, "D");
        let first = *names.iter().min().unwrap();
        let witnesses = |g: Ex| d.least.iter().find(|l| l.0 == g).unwrap().1;
        let told = |g: Ex| -> Vec<Ex> {
            let mut v: Vec<Ex> = ax.subs.iter().filter(|p| p.0 == g).map(|p| p.1).collect();
            v.sort_unstable();
            v
        };
        for &g in &names {
            if g == first {
                assert!(!d.blockers.contains_key(&g));
                // the representative keeps its witnesses beside the names it is told
                // to be below
                let w = witnesses(g).unwrap();
                assert!(ax.subs.contains(&(g, w)));
            } else {
                assert_eq!(d.blockers.get(&g), Some(&vec![first]));
                assert!(ax.subs.contains(&(g, first)) && ax.subs.contains(&(first, g)));
                // the representative's witnesses are its own, under a clause as well
                assert_eq!(witnesses(g), None);
                assert_eq!(told(g), vec![first]);
            }
        }
        // the weaker minimum is blocked by the representative alone
        assert_eq!(d.blockers.get(&weaker), Some(&vec![first]));
        assert!(acyclic(&d.blockers));
    }

    /// What the ontology tells of `owl:Thing` is above every filler. A closure that
    /// followed it only from `owl:Thing` itself gave a relation that is not transitive,
    /// and the three minimums below blocked each other in a cycle.
    #[test]
    fn fillers_equivalent_through_owl_thing_are_ordered_by_name() {
        let (d, ax, mut it) = run_order(
            "SubClassOf(owl:Thing :B) SubClassOf(:B :A)
             SubClassOf(:X0 ObjectMinCardinality(2 :r :A))
             SubClassOf(:X1 ObjectMinCardinality(2 :r owl:Thing))
             SubClassOf(:X2 ObjectMinCardinality(2 :r :B))",
            true,
        );
        let mut names: Vec<Ex> = ["X0", "X1", "X2"]
            .iter()
            .map(|n| least_of(&d, &ax, &mut it, n))
            .collect();
        names.sort_unstable();
        assert!(acyclic(&d.blockers));
        assert!(!d.blockers.contains_key(&names[0]));
        assert_eq!(d.blockers.get(&names[1]), Some(&vec![names[0]]));
        assert_eq!(d.blockers.get(&names[2]), Some(&vec![names[0], names[1]]));
    }

    /// An axiom that the normalization refuses leaves no minimum in the order: the name
    /// that its first conjunct made goes with the axiom's other outputs, and the same
    /// minimum in a later axiom is ordered alone.
    #[test]
    fn a_refused_axiom_leaves_no_minimum_in_the_order() {
        let (taken, d, ax, mut it) = run_order_within(
            "SubClassOf(:A ObjectIntersectionOf(ObjectMinCardinality(2 :r :F)
               ObjectMinCardinality(65 :r :F)))
             SubClassOf(:B ObjectMinCardinality(2 :r :F))
             SubClassOf(:C ObjectMinCardinality(3 :r :F))",
            true,
            ORDER_RELATIONS,
        );
        assert_eq!(taken, vec![false, true, true, true, true]);
        assert_eq!(d.least.len(), 2);
        let (b, c) = (
            least_of(&d, &ax, &mut it, "B"),
            least_of(&d, &ax, &mut it, "C"),
        );
        assert_eq!(d.blockers.len(), 1);
        assert_eq!(d.blockers.get(&b), Some(&vec![c]));
        // the told inclusions into a minimum's name are those of the two classes and of
        // the larger minimum
        let names: Vec<Ex> = d.least.iter().map(|l| l.0).collect();
        let into: Vec<(Ex, Ex)> = ax
            .subs
            .iter()
            .copied()
            .filter(|(_, y)| names.contains(y))
            .collect();
        assert_eq!(into.len(), 3);
        assert!(into.contains(&(c, b)));
        assert!(d.least.iter().all(|l| l.1.is_some()));
    }

    /// Under any bound on its relations the order is a part of the whole one, with no
    /// cycle, and a minimum that is told equivalent to its representative has both
    /// inclusions and the representative as its blocker, or none of the three.
    #[test]
    fn a_bound_on_the_relations_keeps_a_part_of_the_order() {
        use std::collections::BTreeSet;
        let body = "SubClassOf(:F :G) SubObjectPropertyOf(:r :s)
             SubClassOf(:A1 ObjectMinCardinality(3 :r :F))
             SubClassOf(:A2 ObjectMinCardinality(3 :r :F))
             SubClassOf(:A3 ObjectMinCardinality(3 :r :F))
             SubClassOf(:B1 ObjectMinCardinality(2 :r :F))
             SubClassOf(:B2 ObjectMinCardinality(2 :r :F))
             SubClassOf(:C ObjectMinCardinality(2 :s :G))
             SubClassOf(:D ObjectMaxCardinality(1 :s :G))
             SubClassOf(:E ObjectMaxCardinality(2 :r :F))";
        // the inclusions, disjointness sets and blockers that a bound admits, beside those
        // of a run that admits none
        let (_, _, none, _) = run_order_within(body, true, 0);
        let base_subs: BTreeSet<(Ex, Ex)> = none.subs.iter().copied().collect();
        let base_sets: BTreeSet<Vec<Ex>> = none.disjoint.iter().cloned().collect();
        type Part = (
            BTreeSet<(Ex, Ex)>,
            BTreeSet<Vec<Ex>>,
            FxHashMap<Ex, Vec<Ex>>,
        );
        let part = |bound: usize| -> Part {
            let (taken, d, ax, _) = run_order_within(body, true, bound);
            assert!(taken.iter().all(|&t| t));
            assert_eq!(d.least.len(), 6);
            let subs: BTreeSet<(Ex, Ex)> = ax
                .subs
                .iter()
                .copied()
                .filter(|p| !base_subs.contains(p))
                .collect();
            // a name has witnesses of its own unless it is told below one of its blockers
            for &(g, w) in &d.least {
                let below = d
                    .blockers
                    .get(&g)
                    .is_some_and(|hs| hs.iter().any(|&h| subs.contains(&(g, h))));
                assert_eq!(w.is_none(), below, "bound {bound}");
                let own = base_subs
                    .iter()
                    .filter(|p| p.0 == g)
                    .filter(|p| ax.subs.contains(p))
                    .count();
                assert_eq!(own, usize::from(!below), "bound {bound}");
            }
            let sets = ax
                .disjoint
                .iter()
                .filter(|s| !base_sets.contains(*s))
                .cloned()
                .collect();
            (subs, sets, d.blockers)
        };
        let size = |p: &Part| p.0.len() + p.1.len() + p.2.values().map(Vec::len).sum::<usize>();
        let whole = part(ORDER_RELATIONS);
        // three names told equivalent to a representative, three pairs of
        // representatives, and nine pairs of a minimum and a smaller maximum
        assert_eq!(size(&whole), 24);
        assert!(part(0).0.is_empty() && part(0).1.is_empty() && part(0).2.is_empty());
        for bound in 0..=24 {
            let cut = part(bound);
            assert!(size(&cut) <= bound, "bound {bound}");
            assert!(cut.0.is_subset(&whole.0) && cut.1.is_subset(&whole.1));
            assert!(acyclic(&cut.2));
            for (g, hs) in &cut.2 {
                assert!(hs.iter().all(|h| whole.2[g].contains(h)));
            }
            for &(a, b) in &cut.0 {
                if whole.0.contains(&(b, a)) {
                    assert!(cut.0.contains(&(b, a)), "bound {bound}");
                    assert!(
                        cut.2.get(&a) == Some(&vec![b]) || cut.2.get(&b) == Some(&vec![a]),
                        "bound {bound}"
                    );
                }
            }
        }
        let all = part(24);
        assert!(all.0 == whole.0 && all.1 == whole.1 && all.2 == whole.2);
    }

    /// Two minimums over equivalent roles entail each other. The one with the smaller
    /// name blocks the other, which is told below it and so has no witnesses of its own.
    #[test]
    fn of_two_equivalent_minimums_the_larger_name_has_no_witnesses_of_its_own() {
        let (d, ax, mut it) = run_order(
            "EquivalentObjectProperties(:r :t)
             SubClassOf(:A ObjectMinCardinality(2 :r :F))
             SubClassOf(:B ObjectMinCardinality(2 :t :F))",
            true,
        );
        let (a, b) = (
            least_of(&d, &ax, &mut it, "A"),
            least_of(&d, &ax, &mut it, "B"),
        );
        let (first, second) = (a.min(b), a.max(b));
        assert!(ax.subs.contains(&(a, b)) && ax.subs.contains(&(b, a)));
        assert_eq!(d.blockers.get(&second), Some(&vec![first]));
        assert!(!d.blockers.contains_key(&first));
        let witnesses = |g: Ex| d.least.iter().find(|l| l.0 == g).unwrap().1;
        assert_eq!(witnesses(second), None);
        let w = witnesses(first).unwrap();
        assert!(ax.subs.contains(&(first, w)));
    }

    #[test]
    fn a_cycle_of_blockers_is_found() {
        let mut edges: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        edges.insert(1, vec![2]);
        edges.insert(2, vec![3, 4]);
        assert!(acyclic(&edges));
        edges.insert(4, vec![1]);
        assert!(!acyclic(&edges));
    }

    #[test]
    fn a_run_without_the_root_leaves_nominals_out() {
        let (t, d, _, _) =
            run(&[union(), AxiomKind::SubClassOf(c("D"), one_of(&["a", "b"]))]).unwrap();
        assert_eq!(t, vec![true, false]);
        assert!(d.root.is_none());
    }

    #[test]
    fn an_enumeration_on_the_right_is_a_disjunction_of_singletons() {
        let (t, d, _, it) =
            run_rooted(&[union(), AxiomKind::SubClassOf(c("D"), one_of(&["a", "b"]))]).unwrap();
        assert_eq!(t, vec![true, true]);
        assert!(d.root.is_some());
        let (_, h) = d
            .clauses
            .iter()
            .find(|(_, h)| h.iter().all(|&e| nominal(&it, e)))
            .expect("the clause of the enumeration");
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn an_enumeration_on_the_left_is_each_singleton_below() {
        let (t, _, ax, it) =
            run_rooted(&[union(), AxiomKind::SubClassOf(one_of(&["a", "b"]), c("D"))]).unwrap();
        assert_eq!(t, vec![true, true]);
        let below: Vec<Ex> = ax
            .subs
            .iter()
            .filter(|&&(a, _)| nominal(&it, a))
            .map(|&(_, y)| y)
            .collect();
        assert_eq!(below.len(), 2);
        assert_eq!(below[0], below[1]);
    }

    #[test]
    fn a_value_restriction_is_an_existential_into_a_singleton() {
        let (t, _, ax, it) = run_rooted(&[
            union(),
            AxiomKind::SubClassOf(c("D"), ClassExpression::ObjectHasValue(role("r"), ind("a"))),
            AxiomKind::SubClassOf(ClassExpression::ObjectHasValue(role("r"), ind("b")), c("E")),
        ])
        .unwrap();
        assert_eq!(t, vec![true, true, true]);
        let into = |e: Ex| matches!(it.nodes[e as usize], Node::Exist(_, f) if nominal(&it, f));
        assert!(ax.subs.iter().any(|&(_, e)| into(e)), "D ⊑ ∃r.{{a}}");
        assert!(ax.subs.iter().any(|&(e, _)| into(e)), "∃r.{{b}} ⊑ E");
    }

    #[test]
    fn a_minimum_above_one_without_counting_is_left_out_with_individuals() {
        let min = AxiomKind::SubClassOf(
            c("D"),
            ClassExpression::ObjectMinCardinality(2, role("r"), Some(Box::new(one_of(&["o"])))),
        );
        let (t, _, _, _) = run_rooted_counting(&[union(), min.clone()], false).unwrap();
        assert_eq!(t, vec![true, false]);
        // with counting allowed it alone turns counting on
        let (t, d, ax, _) = run_rooted_counting(&[union(), min.clone()], true).unwrap();
        assert_eq!(t, vec![true, true]);
        assert!(d.counting);
        assert_eq!(d.ne.len(), 1);
        assert!(ax.disjoint.is_empty());
        // and so does a maximum in a negative position, whose dual is a minimum of two
        let max = AxiomKind::SubClassOf(
            ClassExpression::ObjectMaxCardinality(1, role("r"), Some(Box::new(one_of(&["o"])))),
            c("D"),
        );
        let (t, d, _, _) = run_rooted_counting(&[union(), max], true).unwrap();
        assert_eq!(t, vec![true, true]);
        assert!(d.counting);
        // without individuals the minimum is read as the existential restriction
        let (t, _, _, _) = run(&[
            union(),
            AxiomKind::SubClassOf(
                c("D"),
                ClassExpression::ObjectMinCardinality(2, role("r"), Some(Box::new(c("E")))),
            ),
        ])
        .unwrap();
        assert_eq!(t, vec![true, true]);
    }

    #[test]
    fn a_minimum_with_counting_and_individuals_makes_its_successors_differ() {
        let (t, d, ax, _) = run_rooted(&[
            union(),
            AxiomKind::ClassAssertion(c("D"), ind("a")),
            AxiomKind::SubClassOf(
                c("D"),
                ClassExpression::ObjectMinCardinality(3, role("r"), Some(Box::new(c("E")))),
            ),
            AxiomKind::SubClassOf(
                c("F"),
                ClassExpression::ObjectMaxCardinality(1, role("s"), None),
            ),
        ])
        .unwrap();
        assert!(t[2] && t[3]);
        assert!(d.counting);
        assert_eq!(d.ne.len(), 1);
        assert_eq!(d.ne[0].1.len(), 3);
        assert!(ax.disjoint.is_empty(), "no fillers disjoint everywhere");
    }

    #[test]
    fn diagonal_rule_growth_checks_memory_before_interning() {
        let mut it = Interner::new();
        let r = it.object_role(role("r").named());
        let inv = super::super::horn::inverses(&it);
        let mut ax = Axioms::default();
        it.nodes.shrink_to_fit();
        let cap = it.core_bytes();
        assert!(matches!(
            DiagonalRules::add(
                &mut it,
                &mut ax,
                &Out::default(),
                &FxHashSet::default(),
                &inv,
                false,
                Some(cap),
                &|| false,
            ),
            Err(Halt::Memory(used)) if used > cap
        ));
        assert!(it.get(&Node::SelfLoop(r)).is_none());
        assert!(ax.subs.is_empty());
    }

    #[test]
    fn self_counts_keep_their_buffers_in_every_memory_check() {
        // Item 1450: N rows of one qualified maximum give one self-count atom. The working
        // buffer over the N rows and the result vector are live while that atom is interned
        // and included, so the smallest cap that admits the rules is above the run's final
        // retained bytes by at least the N pairs of that buffer and one result entry.
        const N: usize = 20_000;
        let fixture = || {
            let mut it = Interner::new();
            let r = it.object_role(role("r").named());
            let h = it.class(&Class::new("http://ex.org/H"));
            let b = it.class(&Class::new("http://ex.org/B"));
            let mut out = Out::default();
            out.atmost.resize(N, (h, 1, r, b));
            let inv = super::super::horn::inverses(&it);
            (it, Axioms::default(), out, inv)
        };
        let attempt = |cap: Option<usize>| {
            let (mut it, mut ax, out, inv) = fixture();
            let seen = FxHashSet::default();
            let baseline = {
                let mut tick = |_: usize| Ok::<(), Halt>(());
                ax.bytes_poll(&mut tick)
                    .unwrap()
                    .saturating_sub(ax.subs.capacity() * 8)
                    + out.bytes_poll(&mut tick).unwrap()
                    + super::super::dl_clause::hash_table_bytes(
                        seen.capacity(),
                        std::mem::size_of::<(Ex, bool)>(),
                    )
                    + it.dt_run_static_bytes()
            };
            let res = DiagonalRules::add(&mut it, &mut ax, &out, &seen, &inv, true, cap, &|| false);
            let done = baseline + it.core_bytes() + ax.subs.capacity() * 8;
            (res.map(|c| c.len()), done)
        };
        let (all, done) = attempt(None);
        assert_eq!(all.unwrap(), 1);
        let (mut lo, mut hi) = (0usize, done * 4 + N * 64);
        assert!(attempt(Some(hi)).0.is_ok());
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if attempt(Some(mid)).0.is_ok() {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let rows = N * std::mem::size_of::<(Role, Ex)>();
        let result = std::mem::size_of::<(Role, Ex, Ex)>();
        assert!(
            hi >= done + rows + result,
            "smallest cap {hi}, final retained {done}, row buffer {rows}, result {result}"
        );
    }

    #[test]
    fn an_irreflexive_property_is_taken_with_individuals() {
        let (t, d, _, _) = run_rooted(&[
            union(),
            AxiomKind::ClassAssertion(c("D"), ind("a")),
            AxiomKind::IrreflexiveObjectProperty(role("r")),
        ])
        .unwrap();
        assert!(t[0] && t[2], "{t:?}");
        assert_eq!(d.irreflexive.len(), 1);
    }

    #[test]
    fn an_irreflexive_property_must_be_simple_in_the_rooted_run() {
        assert!(
            run_rooted(&[
                union(),
                AxiomKind::ClassAssertion(c("D"), ind("a")),
                AxiomKind::TransitiveObjectProperty(role("r")),
                AxiomKind::IrreflexiveObjectProperty(role("r")),
            ])
            .is_none()
        );
    }

    #[test]
    fn a_nominal_an_inverse_and_a_maximum_need_counting_for_the_nom_rule() {
        let with = |counting: bool, extra: AxiomKind| {
            run_rooted_counting(
                &[
                    union(),
                    AxiomKind::ClassAssertion(c("D"), ind("a")),
                    AxiomKind::SubClassOf(
                        c("F"),
                        ClassExpression::ObjectMaxCardinality(1, role("s"), None),
                    ),
                    extra,
                ],
                counting,
            )
        };
        let inv = ObjectPropertyExpression::InverseOf(ObjectProperty::new("http://ex.org/r"));
        let inverse = [
            AxiomKind::SubClassOf(
                c("G"),
                ClassExpression::ObjectSomeValuesFrom(inv, Box::new(c("H"))),
            ),
            AxiomKind::SymmetricObjectProperty(role("r")),
            AxiomKind::InverseFunctionalObjectProperty(role("r")),
        ];
        for extra in inverse {
            // with counting the Nom rule takes the interaction (item 1283)
            let (taken, ..) = with(true, extra.clone()).expect("taken with counting");
            assert!(taken[2], "{extra:?}");
            // without counting the rooted rules leave the maximum out and take the rest
            let (taken, ..) = with(false, extra.clone()).expect("taken without counting");
            assert!(!taken[2] && taken[0], "{extra:?}");
        }
        // without the inverse the maximum is taken
        assert!(with(true, AxiomKind::SubClassOf(c("G"), c("H"))).is_some());
    }

    #[test]
    fn assertions_outside_el_are_singleton_inclusions() {
        let inv = ObjectPropertyExpression::InverseOf(ObjectProperty::new("http://ex.org/r"));
        let union_bc =
            ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([c("B"), c("C")]));
        let (t, d, ax, it) = run_rooted(&[
            union(),
            AxiomKind::ClassAssertion(union_bc, ind("a")),
            AxiomKind::ObjectPropertyAssertion(inv.clone(), ind("a"), ind("b")),
            AxiomKind::NegativeObjectPropertyAssertion(inv, ind("b"), ind("c")),
        ])
        .unwrap();
        assert_eq!(t, vec![true, true, true, true]);
        // {a} ⊑ B ⊔ C
        assert!(d.clauses.iter().any(|(b, h)| {
            b.len() == 1 && nominal(&it, b[0]) && h.len() == 2 || {
                // or through a fresh class below {a}
                b.len() == 1
                    && ax.subs.iter().any(|&(n, y)| nominal(&it, n) && y == b[0])
                    && h.len() == 2
            }
        }));
        // {a} ⊑ ∃r⁻.{b}
        let inv_into = |e: Ex| matches!(it.nodes[e as usize], Node::Exist(r, f) if nominal(&it, f) && matches!(it.roles[r as usize], RoleName::Inverse(_)));
        assert!(ax.subs.iter().any(|&(n, e)| nominal(&it, n) && inv_into(e)));
        // {b} ⊓ ∃r⁻.{c} ⊑ ⊥
        assert!(
            ax.subs
                .iter()
                .any(|&(e, b)| b == BOTTOM && matches!(it.nodes[e as usize], Node::Conj(..)))
        );
    }

    #[test]
    fn a_union_on_the_right_is_a_clause() {
        let (t, d, _, it) = run(&[AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([c("B"), c("C")])),
        )])
        .unwrap();
        assert_eq!(t, vec![true]);
        assert_eq!(d.clauses.len(), 1);
        let (b, h) = &d.clauses[0];
        assert_eq!(b.len(), 1);
        assert_eq!(h.len(), 2);
        assert!(matches!(it.nodes[b[0] as usize], Node::Class(_)));
    }

    #[test]
    fn a_complement_on_the_left_is_global() {
        let (_, d, _, _) = run(&[AxiomKind::SubClassOf(
            ClassExpression::ObjectComplementOf(Box::new(c("A"))),
            c("B"),
        )])
        .unwrap();
        assert_eq!(d.clauses.len(), 1);
        assert!(d.clauses[0].0.is_empty());
        assert_eq!(d.clauses[0].1.len(), 2);
    }

    #[test]
    fn a_universal_on_the_left_is_global_with_an_existential() {
        let r = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/r"));
        let (_, d, _, it) = run(&[AxiomKind::SubClassOf(
            ClassExpression::ObjectAllValuesFrom(r, Box::new(c("A"))),
            c("B"),
        )])
        .unwrap();
        assert_eq!(d.clauses.len(), 1);
        assert!(d.clauses[0].0.is_empty());
        assert!(
            d.clauses[0]
                .1
                .iter()
                .any(|&e| matches!(it.nodes[e as usize], Node::Exist(..)))
        );
    }

    #[test]
    fn a_universal_beside_a_class_on_the_left_keeps_the_class_as_body() {
        // D ⊓ ∀r.E ⊑ C is D → C ⊔ ∃r.¬E, a clause of D's contexts only (item 712)
        let r = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/r"));
        let (_, d, _, it) = run(&[AxiomKind::EquivalentClasses(
            std::collections::BTreeSet::from([
                c("C"),
                ClassExpression::ObjectIntersectionOf(std::collections::BTreeSet::from([
                    c("D"),
                    ClassExpression::ObjectAllValuesFrom(r.clone(), Box::new(c("E"))),
                ])),
            ]),
        )])
        .unwrap();
        assert!(!d.clauses.is_empty());
        for (b, h) in &d.clauses {
            assert!(!b.is_empty(), "a clause of every context");
            assert!(
                h.iter()
                    .any(|&e| matches!(it.nodes[e as usize], Node::Exist(..)))
            );
        }
        // inside an existential restriction on the left, the same with a fresh class
        let (_, d, _, _) = run(&[AxiomKind::SubClassOf(
            ClassExpression::ObjectSomeValuesFrom(
                r.clone(),
                Box::new(ClassExpression::ObjectIntersectionOf(
                    std::collections::BTreeSet::from([
                        c("D"),
                        ClassExpression::ObjectComplementOf(Box::new(c("E"))),
                    ]),
                )),
            ),
            c("C"),
        )])
        .unwrap();
        assert_eq!(d.clauses.len(), 1);
        assert!(!d.clauses[0].0.is_empty());
    }

    #[test]
    fn a_double_complement_on_the_right_is_its_class() {
        let (t, d, _, _) = run(&[AxiomKind::SubClassOf(
            c("A"),
            ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([
                c("B"),
                ClassExpression::ObjectComplementOf(Box::new(ClassExpression::ObjectComplementOf(
                    Box::new(c("C")),
                ))),
            ])),
        )])
        .unwrap();
        assert_eq!(t, vec![true]);
        assert_eq!(d.clauses.len(), 1);
        assert_eq!(d.clauses[0].1.len(), 2);
    }

    #[test]
    fn horn_axioms_alone_take_nothing() {
        assert!(run(&[AxiomKind::SubClassOf(c("A"), c("B"))]).is_none());
    }

    /// Phase 5 takes number restrictions: a maximum above zero becomes a fresh holder with
    /// an at-most record, and the run counts. A run that counts leaves out a minimum above
    /// 64, which a run without counting reads as an existential restriction.
    #[test]
    fn counting_is_taken_up_to_a_bound() {
        let r = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/r"));
        let (t, _, _, _) = run(&[
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([c("B"), c("C")])),
            ),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r, Some(Box::new(c("B")))),
            ),
        ])
        .unwrap();
        assert_eq!(t, vec![true, true]);
        let r = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/r"));
        let (t, _, _, _) = run(&[
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([c("B"), c("C")])),
            ),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMaxCardinality(2, r.clone(), Some(Box::new(c("B")))),
            ),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectMinCardinality(65, r, Some(Box::new(c("B")))),
            ),
        ])
        .unwrap();
        assert_eq!(t, vec![true, true, false]);
    }

    #[test]
    fn a_transitive_role_unfolds_its_universals() {
        let r = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/r"));
        let (_, _, ax, it) = run(&[
            AxiomKind::TransitiveObjectProperty(r.clone()),
            AxiomKind::SubClassOf(
                c("A"),
                ClassExpression::ObjectUnionOf(std::collections::BTreeSet::from([
                    c("B"),
                    ClassExpression::ObjectAllValuesFrom(r, Box::new(c("C"))),
                ])),
            ),
        ])
        .unwrap();
        // the universal's automaton: a state class with a universal back to itself
        let foralls = ax
            .subs
            .iter()
            .filter(|&&(_, x)| matches!(it.nodes[x as usize], Node::Forall(..)))
            .count();
        assert!(foralls >= 1, "{foralls}");
    }

    /// The states and transitions of the unfoldings of a run over functional-style axioms
    /// with the prefix `http://ex.org/` and a union, with the automata reduced to `level`,
    /// or as by default when it is `None`: the fresh classes of `X ⊑ ∀l.Y` with both fresh, and those axioms.
    fn unfolding(body: &str, level: Option<u8>) -> (usize, usize) {
        let doc = crate::ofn_read::parse(&format!(
            "Prefix(:=<http://ex.org/>)\nOntology(\n{body}\n\
             SubClassOf(:Z ObjectUnionOf(:Z1 :Z2))\n)"
        ))
        .unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let mut allowed = Allowed::default();
        if let Some(level) = level {
            allowed.automata = level;
        }
        normalize(&kinds, &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        let fresh = |e: Ex| matches!(it.nodes[e as usize], Node::Fresh(_));
        let mut states = FxHashSet::default();
        let mut transitions = 0;
        for &(x, a) in &ax.subs {
            if let Node::Forall(_, y) = it.nodes[a as usize]
                && fresh(x)
                && fresh(y)
            {
                states.insert(x);
                states.insert(y);
                transitions += 1;
            }
        }
        (states.len(), transitions)
    }

    /// A transitive property under a transitive property, as BioTop's parthood has: the
    /// closure leaves the transitions of the subproperty beside those of the property and
    /// states that accept the same words, and the run unfolds by two states and two
    /// transitions after the reductions (roadmap item 712).
    #[test]
    fn tier_d_unfolds_a_universal_by_the_reduced_automaton() {
        let body = "TransitiveObjectProperty(:r)\nTransitiveObjectProperty(:s)\n\
                    SubObjectPropertyOf(:s :r)\nSubClassOf(:A ObjectAllValuesFrom(:r :B))";
        let levels: Vec<(usize, usize)> = (0..3).map(|l| unfolding(body, Some(l))).collect();
        assert_eq!(levels, [(3, 6), (2, 4), (2, 2)]);
        assert_eq!(unfolding(body, None), (2, 2));
    }

    #[test]
    fn repeated_property_pairs_do_not_expand_quadratically_in_dl_norm() {
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/p"));
        let q = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/q"));
        let disj = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("http://ex.org/A")),
            ClassExpression::ObjectUnionOf(
                [
                    ClassExpression::Class(Class::new("http://ex.org/B")),
                    ClassExpression::Class(Class::new("http://ex.org/C")),
                ]
                .into(),
            ),
        );
        let allowed = Allowed {
            counting: true,
            ..Allowed::default()
        };

        let same = AxiomKind::DisjointObjectProperties(vec![p.clone(); 500].into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let (taken, dl) = normalize(&[&disj, &same], &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(dl.rdis.len(), 1);

        let mut mix_vec = vec![p; 500];
        mix_vec.push(q);
        let mix = AxiomKind::DisjointObjectProperties(mix_vec.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let (taken, dl) = normalize(&[&disj, &mix], &mut it, &mut ax, None, &|| false, allowed)
            .unwrap()
            .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(dl.rdis.len(), 2);
    }

    #[test]
    fn role_pair_normalization_enforces_post_interning_budget_and_cancellation_in_dl_norm() {
        use std::cell::Cell;

        let disj = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("http://ex.org/A")),
            ClassExpression::ObjectUnionOf(
                [
                    ClassExpression::Class(Class::new("http://ex.org/B")),
                    ClassExpression::Class(Class::new("http://ex.org/C")),
                ]
                .into(),
            ),
        );
        let allowed = Allowed {
            counting: true,
            ..Allowed::default()
        };

        // 1. Stale pre-interning baseline gap in Tier D role pass.
        let distinct_400: Vec<ObjectPropertyExpression> = (0..400)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/dl_prop_{i:04}"
                )))
            })
            .collect();
        let disjoint_400 = AxiomKind::DisjointObjectProperties(distinct_400.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        it.scope_axiom(&disjoint_400);
        let pre_baseline = it.bytes() + ax.bytes();
        let pair_bytes = (400usize * 399 / 2) * std::mem::size_of::<(Role, Role)>();
        let tight_limit = pre_baseline + pair_bytes + 1024;
        let err = normalize(
            &[&disj, &disjoint_400],
            &mut it,
            &mut ax,
            Some(tight_limit),
            &|| false,
            allowed,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory in dl_norm when post-interning + scratch + pairs exceed limit, got {:?}",
            err.err()
        );

        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let (taken, dl) = normalize(
            &[&disj, &disjoint_400],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + pair_bytes + 512 * 1024),
            &|| false,
            allowed,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken, vec![true, true]);
        assert_eq!(dl.rdis.len(), 400 * 399 / 2);

        // 2. Cancellation before reserve in Tier D.
        let distinct_20: Vec<ObjectPropertyExpression> = (0..20)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/dl_cancel_{i}"
                )))
            })
            .collect();
        let disjoint_20 = AxiomKind::DisjointObjectProperties(distinct_20.into());
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let err = normalize(
            &[&disj, &disjoint_20],
            &mut it,
            &mut ax,
            None,
            &|| true,
            allowed,
        );
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped before reserve in dl_norm, got {:?}",
            err.err()
        );

        // 3. Cancellation during duplicate operand scan of > POLL_WORK copies of a single role.
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("http://ex.org/dl_dup_p"));
        let many_same = AxiomKind::DisjointObjectProperties(
            vec![p; super::super::index::POLL_WORK + 10].into(),
        );
        let polls = Cell::new(0usize);
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let err = normalize(
            &[&disj, &many_same],
            &mut it,
            &mut ax,
            None,
            &|| {
                polls.set(polls.get() + 1);
                true
            },
            allowed,
        );
        assert!(
            matches!(err, Err(Halt::Stopped)),
            "expected Halt::Stopped during duplicate scan in dl_norm, got {:?}",
            err.err()
        );
        assert!(polls.get() >= 1, "expected stop() to be polled during scan");
    }

    #[test]
    fn role_pair_aggregate_growth_respects_memory_budget_in_dl_norm() {
        let disj = AxiomKind::SubClassOf(
            ClassExpression::Class(Class::new("http://ex.org/A")),
            ClassExpression::ObjectUnionOf(
                [
                    ClassExpression::Class(Class::new("http://ex.org/B")),
                    ClassExpression::Class(Class::new("http://ex.org/C")),
                ]
                .into(),
            ),
        );
        let allowed = Allowed {
            counting: true,
            ..Allowed::default()
        };

        let distinct_400: Vec<ObjectPropertyExpression> = (0..400)
            .map(|i| {
                ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                    "http://ex.org/dl_agg_{i:04}"
                )))
            })
            .collect();
        let disjoint_400 = AxiomKind::DisjointObjectProperties(distinct_400.clone().into());
        let dup_first = AxiomKind::DisjointObjectProperties(
            vec![distinct_400[0].clone(), distinct_400[0].clone()].into(),
        );
        let disjoint_200 = AxiomKind::DisjointObjectProperties(distinct_400[..200].to_vec().into());

        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let pre_baseline = it.bytes() + ax.bytes();
        let pair_bytes = (400usize * 399 / 2) * std::mem::size_of::<(Role, Role)>();

        // 1. Extending `all.rdis` from 79,800 to 159,600 slots (~1.22 MiB) when adding 1 pair
        // must fail under a budget that fits the first axiom + overhead (~894 KiB) but not the
        // doubled aggregate buffer.
        let growth_limit = pre_baseline + pair_bytes + 256 * 1024;
        let err = normalize(
            &[&disj, &disjoint_400, &dup_first],
            &mut it,
            &mut ax,
            Some(growth_limit),
            &|| false,
            allowed,
        );
        assert!(
            matches!(err, Err(Halt::Memory(_))),
            "expected Halt::Memory when aggregate rdis growth exceeds limit, got {:?}",
            err.err()
        );

        // 2. When the limit allows the doubled aggregate (2 * pair_bytes) + 128 KiB headroom,
        // a third axiom emitting 19,900 pairs (159,200 bytes) must see the retained 159,600-slot
        // capacity of `all.rdis` and fail rather than charging only 79,801 slots.
        let mut it2 = Interner::new();
        let mut ax2 = Axioms::default();
        let retained_limit = pre_baseline + 2 * pair_bytes + 128 * 1024;
        let err2 = normalize(
            &[&disj, &disjoint_400, &dup_first, &disjoint_200],
            &mut it2,
            &mut ax2,
            Some(retained_limit),
            &|| false,
            allowed,
        );
        assert!(
            matches!(err2, Err(Halt::Memory(_))),
            "expected Halt::Memory when third axiom exceeds budget over retained aggregate capacity, got {:?}",
            err2.err()
        );

        // 3. With enough headroom for the retained aggregate + third axiom buffer, all succeed.
        let mut it_ok = Interner::new();
        let mut ax_ok = Axioms::default();
        let (taken, dl) = normalize(
            &[&disj, &disjoint_400, &dup_first, &disjoint_200],
            &mut it_ok,
            &mut ax_ok,
            Some(pre_baseline + 3 * pair_bytes + 512 * 1024),
            &|| false,
            allowed,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken, vec![true, true, true, true]);
        assert_eq!(dl.rdis.len(), 400 * 399 / 2 + 1 + 200 * 199 / 2);
    }

    #[test]
    fn r1b_skips_only_optional_weakenings_and_clears_on_any_truncation() {
        let body = "EquivalentObjectProperties(:r :t)
             SubClassOf(:A1 ObjectMinCardinality(3 :r :F))
             SubClassOf(:A2 ObjectMinCardinality(3 :r :F))
             SubClassOf(:B ObjectMinCardinality(3 :t :F))
             SubClassOf(:C ObjectMinCardinality(2 :r :F))
             SubClassOf(:D ObjectMaxCardinality(1 :r :F))";
        let (d, ax, mut it) = run_order(body, true);
        let a1 = least_of(&d, &ax, &mut it, "A1");
        let a2 = least_of(&d, &ax, &mut it, "A2");
        let b = least_of(&d, &ax, &mut it, "B");
        let c_min = least_of(&d, &ax, &mut it, "C");
        let (rep_a, dup_a) = (a1.min(a2), a1.max(a2));
        let (small_rep, large_rep) = (rep_a.min(b), rep_a.max(b));
        // Mandatory spared -> representative edges MUST NOT be skipped on non-unit premises.
        assert!(
            !d.skip_weaken
                .get(&dup_a)
                .is_some_and(|v| v.contains(&rep_a)),
            "duplicate -> representative edge is mandatory"
        );
        assert!(
            !d.skip_weaken
                .get(&large_rep)
                .is_some_and(|v| v.contains(&small_rep)),
            "large -> small equivalent representative return edge is mandatory"
        );
        // Optional forward weakenings ARE recorded in skip_weaken while staying in ax.subs.
        assert!(
            d.skip_weaken
                .get(&rep_a)
                .is_some_and(|v| v.contains(&dup_a))
        );
        assert!(
            d.skip_weaken
                .get(&small_rep)
                .is_some_and(|v| v.contains(&large_rep))
        );
        assert!(
            d.skip_weaken
                .get(&rep_a)
                .is_some_and(|v| v.contains(&c_min))
        );
        assert!(ax.subs.contains(&(rep_a, c_min)));

        // Any truncating bound (including omitting a 3-entry duplicate bundle!) must leave
        // skip_weaken completely empty.
        for bound in [0, 1, 2, 3, 5, 8] {
            let (_, d_cut, _, _) = run_order_within(body, true, bound);
            assert!(
                d_cut.skip_weaken.is_empty(),
                "bound {bound} omitted eligible bundles so skip_weaken must be empty"
            );
        }
    }

    #[test]
    fn r2_canonical_shadow_pass_handles_nested_nonsimple_and_refused_axioms() {
        // 1. Simple negative existentials are unified into one canonical shadow name across
        //    ax.subs, ax.disjoint, clauses, and atmost qualifiers; a refused axiom before
        //    the valid axioms leaves no dangling cache entry; and nested ∃t.(∃s.A) over
        //    transitive t and simple s rewrites the inner ∃s.A while keeping outer t.
        let body = "TransitiveObjectProperty(:t)
             SubClassOf(ObjectSomeValuesFrom(:s :A) ObjectMinCardinality(65 :s :A))
             SubClassOf(ObjectSomeValuesFrom(:s :A) :C1)
             DisjointClasses(ObjectSomeValuesFrom(:s :A) :C2)
             SubClassOf(:K ObjectMaxCardinality(1 :q ObjectSomeValuesFrom(:s :A)))
             SubClassOf(ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:s :A)) :C3)
             ObjectPropertyRange(:s :Ran)";
        let (taken, d, ax, mut it) = run_order_within(body, true, ORDER_RELATIONS);
        assert!(!taken[1], "the >64 minimum axiom must be refused");
        assert!(taken[2] && taken[3] && taken[4] && taken[5] && taken[6]);

        let s_role = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/s")));
        let s_inv = it.role(RoleName::Inverse(ObjectProperty::new("http://ex.org/s")));
        let t_role = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/t")));
        let a_ex = it.class(&Class::new("http://ex.org/A"));
        let c1_ex = it.class(&Class::new("http://ex.org/C1"));
        let c3_ex = it.class(&Class::new("http://ex.org/C3"));
        let ran_ex = it.class(&Class::new("http://ex.org/Ran"));

        // Find the canonical shadow N from `(N, C1)` in ax.subs.
        let n_shadow = ax
            .subs
            .iter()
            .find(|&&(_, rhs)| rhs == c1_ex)
            .map(|&(lhs, _)| lhs)
            .expect("C1 subsumption");
        assert!(matches!(it.nodes[n_shadow as usize], Node::Fresh(_)));
        // Its defining universal `A ⊑ ∀s⁻.N` must be committed in ax.subs.
        let forall_s_inv_n = it.node(Node::Forall(s_inv, n_shadow));
        assert!(
            ax.subs.contains(&(a_ex, forall_s_inv_n)),
            "committed shadow definition A ⊑ ∀s⁻.N must exist"
        );
        // The same canonical N is reused in DisjointClasses and in the atmost qualifier.
        assert!(ax.disjoint.iter().any(|set| set.contains(&n_shadow)));
        assert!(d.atmost.iter().any(|&(_, _, _, b)| b == n_shadow));
        // Nested ∃t.(∃s.A) ⊑ C3 must keep outer transitive t and rewrite inner ∃s.A to N.
        let nested_outer = it.node(Node::Exist(t_role, n_shadow));
        assert!(
            ax.subs.contains(&(nested_outer, c3_ex)),
            "outer non-simple existential must rebuild over inner shadow N"
        );
        // No simple-role `Node::Exist(s, _)` may remain on any LHS of ax.subs.
        assert!(
            !ax.subs
                .iter()
                .any(|&(lhs, _)| matches!(it.nodes[lhs as usize], Node::Exist(r, _) if r == s_role || r == s_inv)),
            "no simple-role existential may remain in negative positions"
        );
        // Range(s, Ran) keeps `(s, Ran)` in ax.ranges AND emits `⊤ ⊑ ∀s.Ran`.
        assert!(ax.ranges.contains(&(s_role, ran_ex)));
        let forall_s_ran = it.node(Node::Forall(s_role, ran_ex));
        assert!(ax.subs.contains(&(TOP, forall_s_ran)));
    }

    #[test]
    fn r4_guarded_exact_cardinality_and_overflow_rejection() {
        // Guarded chemical definition emits one guarded lazy clause with qualifier preserved
        // and no holder for the ≥2 part.
        let (d, _, mut it) = run_order(
            "EquivalentClasses(:Acyl ObjectIntersectionOf(:Carbon
               ObjectExactCardinality(1 :d :Oxygen)
               ObjectExactCardinality(2 :s :Organic)))",
            true,
        );
        let s_role = it.role(RoleName::Object(ObjectProperty::new("http://ex.org/s")));
        let org_ex = it.class(&Class::new("http://ex.org/Organic"));
        assert_eq!(d.lazy.len(), 1);
        let (guard, bound, role, qual, head) = &d.lazy[0];
        assert!(guard.is_some(), "guarded definition must retain guard");
        assert_eq!(*bound, 1);
        assert_eq!(*role, s_role);
        assert_eq!(*qual, org_ex, "lazy tuple must preserve qualifier B");
        assert!(head.len() >= 2);

        // Checked n+1 overflow on LHS exact/max cardinality must be refused cleanly.
        let max_u32 = u32::MAX;
        let overflow_ax = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(max_u32, self::role("r"), None),
            c("B"),
        );
        let max_count = AxiomKind::SubClassOf(
            c("Z"),
            ClassExpression::ObjectMaxCardinality(1, self::role("u"), None),
        );
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let allowed = Allowed {
            counting: true,
            rooted: false,
            order: true,
            ..Allowed::default()
        };
        let (taken, _) = normalize(
            &[&union(), &max_count, &overflow_ax],
            &mut it,
            &mut ax,
            None,
            &|| false,
            allowed,
        )
        .unwrap()
        .unwrap();
        assert_eq!(taken, vec![true, true, false]);
    }

    #[test]
    fn r4_vacuous_exact_cardinality_and_oversized_alternative_parity() {
        let nothing = Some(Box::new(ClassExpression::Class(Class::nothing())));
        let sat = Some(Box::new(c("A")));
        let count_trigger = AxiomKind::SubClassOf(
            c("Z"),
            ClassExpression::ObjectMaxCardinality(1, self::role("u"), None),
        );
        let vacuous_64 = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(64, self::role("r"), nothing.clone()),
            c("H"),
        );
        let vacuous_max = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(u32::MAX, self::role("r"), nothing.clone()),
            c("H"),
        );
        let oversized_64 = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(64, self::role("r"), sat.clone()),
            c("H"),
        );
        let oversized_max = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(u32::MAX, self::role("r"), sat.clone()),
            c("H"),
        );
        let vacuous_bad_rhs = AxiomKind::SubClassOf(
            ClassExpression::ObjectExactCardinality(64, self::role("r"), nothing.clone()),
            ClassExpression::ObjectMinCardinality(65, self::role("s"), sat.clone()),
        );
        let vacuous_neg_inter = AxiomKind::DisjointClasses(
            [
                ClassExpression::ObjectIntersectionOf(
                    [
                        c("G"),
                        ClassExpression::ObjectExactCardinality(
                            64,
                            self::role("r"),
                            nothing.clone(),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
                c("Peer"),
            ]
            .into_iter()
            .collect(),
        );
        let oversized_neg_inter = AxiomKind::DisjointClasses(
            [
                ClassExpression::ObjectIntersectionOf(
                    [
                        c("G"),
                        ClassExpression::ObjectExactCardinality(64, self::role("r"), sat),
                    ]
                    .into_iter()
                    .collect(),
                ),
                c("Peer"),
            ]
            .into_iter()
            .collect(),
        );
        let u = union();
        let all = [
            &u,
            &count_trigger,
            &vacuous_64,
            &vacuous_max,
            &oversized_64,
            &oversized_max,
            &vacuous_bad_rhs,
            &vacuous_neg_inter,
            &oversized_neg_inter,
        ];
        for order in [false, true] {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let allowed = Allowed {
                counting: true,
                rooted: false,
                order,
                ..Allowed::default()
            };
            let (taken, _) = normalize(&all, &mut it, &mut ax, None, &|| false, allowed)
                .unwrap()
                .unwrap();
            assert_eq!(
                taken,
                vec![true, true, true, true, false, false, false, true, false],
                "order={order} must match base vacuity and oversized-alternative rejection"
            );
        }
    }

    #[test]
    fn r4_negative_intersection_tracks_depth_and_preserves_wide_shallow_empty() {
        let count_trigger = AxiomKind::SubClassOf(
            c("Z"),
            ClassExpression::ObjectMaxCardinality(1, self::role("u"), None),
        );
        // 270 nested intersections with ≥2 r.F at the bottom (~540 nodes, below 4,096 steps,
        // above the 256 nesting depth cap).
        let mut deep =
            ClassExpression::ObjectMinCardinality(2, self::role("r"), Some(Box::new(c("F"))));
        for i in 0..270 {
            deep = ClassExpression::ObjectIntersectionOf(
                [c(&format!("L{i}")), deep].into_iter().collect(),
            );
        }
        let deep_disj = AxiomKind::DisjointClasses([deep, c("Peer")].into_iter().collect());

        // Wide, shallow negative intersection (> 4,096 conjuncts) containing ≥2 r.F, both
        // repeated in DisjointClasses (taking `empty()`) and paired with a peer (taking `neg()`).
        let mut wide_set = std::collections::BTreeSet::new();
        wide_set.insert(ClassExpression::ObjectMinCardinality(
            2,
            self::role("r"),
            Some(Box::new(c("F"))),
        ));
        for i in 0..4200 {
            wide_set.insert(c(&format!("W{i:04}")));
        }
        let wide = ClassExpression::ObjectIntersectionOf(wide_set);
        let wide_empty =
            AxiomKind::DisjointClasses([wide.clone(), wide.clone()].into_iter().collect());
        let wide_disj = AxiomKind::DisjointClasses([wide, c("Peer")].into_iter().collect());

        let u = union();
        let all = [&u, &count_trigger, &deep_disj, &wide_empty, &wide_disj];
        for order in [false, true] {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let allowed = Allowed {
                counting: true,
                rooted: false,
                order,
                ..Allowed::default()
            };
            let (taken, _) = normalize(&all, &mut it, &mut ax, None, &|| false, allowed)
                .unwrap()
                .unwrap();
            assert_eq!(
                taken,
                vec![true, true, false, true, true],
                "order={order} must reject >256-deep negative intersection and accept wide shallow ones"
            );
        }
    }

    #[test]
    fn r4_negative_intersection_preserves_valid_depth_256_cardinality_operands() {
        let count_trigger = AxiomKind::SubClassOf(
            c("Z"),
            ClassExpression::ObjectMaxCardinality(1, self::role("u"), None),
        );
        let wrap = |mut expr: ClassExpression, levels: usize, prefix: &str| {
            for i in 0..levels {
                expr = ClassExpression::ObjectIntersectionOf(
                    [c(&format!("{prefix}{i}")), expr].into_iter().collect(),
                );
            }
            AxiomKind::DisjointClasses([expr, c("Peer")].into_iter().collect())
        };
        let unqual_inner = ClassExpression::ObjectIntersectionOf(
            [
                c("G"),
                ClassExpression::ObjectMinCardinality(2, self::role("r"), None),
                ClassExpression::ObjectMaxCardinality(1, self::role("s"), None),
            ]
            .into_iter()
            .collect(),
        );
        // 255 outer binary intersections + 1 inner intersection place the leaves at depth 256.
        let unqual_256 = wrap(unqual_inner.clone(), 255, "U");
        let unqual_257 = wrap(unqual_inner, 256, "V");

        let qual_inner = ClassExpression::ObjectIntersectionOf(
            [
                c("G"),
                ClassExpression::ObjectMinCardinality(2, self::role("r"), None),
                ClassExpression::ObjectMaxCardinality(1, self::role("s"), Some(Box::new(c("A")))),
            ]
            .into_iter()
            .collect(),
        );
        // 254 wrappers place `≤1 s.A` at depth 255 and its filler `A` at depth 256; 255 wrappers
        // push `A` to depth 257.
        let qual_255 = wrap(qual_inner.clone(), 254, "Q");
        let qual_256 = wrap(qual_inner, 255, "R");

        let u = union();
        let all = [
            &u,
            &count_trigger,
            &unqual_256,
            &unqual_257,
            &qual_255,
            &qual_256,
        ];
        for order in [false, true] {
            let mut it = Interner::new();
            let mut ax = Axioms::default();
            let allowed = Allowed {
                counting: true,
                rooted: false,
                order,
                ..Allowed::default()
            };
            let (taken, _) = normalize(&all, &mut it, &mut ax, None, &|| false, allowed)
                .unwrap()
                .unwrap();
            assert_eq!(
                taken,
                vec![true, true, true, false, true, false],
                "order={order} must match base depth-256 cardinality boundary handling"
            );
        }
    }
}
